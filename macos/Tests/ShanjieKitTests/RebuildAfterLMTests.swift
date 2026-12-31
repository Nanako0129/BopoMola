import AppKit
import CShanjie
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// Runs builds with a `load_lm` a test can answer for, and records every `load_lm` and every engine's free. The real free waits until the log goes (every engine holds it
/// through its free function), so no address is used twice while a test compares them.
final class BuildLog: @unchecked Sendable {
    let counter: EngineCounter
    private let freesAtOnce: Bool
    private let lock = NSLock()
    private var loads: [(engine: OpaquePointer, code: Int32?, live: Int)] = []
    private var frees: [(engine: OpaquePointer, live: Int)] = []

    /// `freesAtOnce`: the engines go when they are freed, as in the app, and are not recorded. For the benchmark, whose time has to include it.
    init(counter: EngineCounter = EngineCounter(), freesAtOnce: Bool = false) {
        self.counter = counter
        self.freesAtOnce = freesAtOnce
    }

    deinit { Set(frees.map(\.engine)).forEach { shanjie_engine_free($0) } }

    /// The engines `load_lm` was called on, in order.
    var engines: [OpaquePointer] { lock.withLock { loads.map(\.engine) } }
    /// What each of those calls returned.
    var codes: [Int32?] { lock.withLock { loads.map(\.code) } }
    var freed: [OpaquePointer] { lock.withLock { frees.map(\.engine) } }
    /// The engines alive at each `load_lm`, and right after each free.
    var liveAtLoad: [Int] { lock.withLock { loads.map(\.live) } }
    var liveAfterFree: [Int] { lock.withLock { frees.map(\.live) } }

    var free: @Sendable (OpaquePointer) -> Void {
        if freesAtOnce { return { shanjie_engine_free($0) } }
        return { [self] e in lock.withLock { frees.append((e, counter.live)) } }
    }

    /// The first calls return `answers` without asking the core, every later one is the core's. `before` runs inside the first call, ahead of its answer.
    func loadLM(answers: [Int32] = [], before: @escaping @Sendable () throws -> Void = {}) -> @Sendable (OpaquePointer, String) -> Int32 {
        { [self] e, path in
            let n = lock.withLock { loads.append((e, nil, counter.live)); return loads.count - 1 }
            if n == 0 {
                do { try before() } catch { XCTFail("the change before the first load_lm failed: \(error)") }
            }
            let code = n < answers.count ? answers[n] : shanjie_engine_load_lm(e, path)
            lock.withLock { loads[n].code = code }
            return code
        }
    }

    /// One build from the files of `dir`, with the default packs' files in the settings order.
    func build(_ dir: URL, mask: UInt32, answers: [Int32] = [], before: @escaping @Sendable () throws -> Void = {}) -> PackBuildResult {
        var ops = PackBuildOps()
        ops.loadLM = loadLM(answers: answers, before: before)
        return PackBuild.run(PackBuildPlan(
            dataDir: dir.path, packsDir: dir.appendingPathComponent("packs").path, layout: 0, mask: mask,
            packs: [(UInt32(SHANJIE_PACK_ACG), "acg-add.tsv"), (UInt32(SHANJIE_PACK_IT), "it-add.tsv"), (UInt32(SHANJIE_PACK_BEAUTY), "beauty-add.tsv"),
                    (UInt32(SHANJIE_PACK_MEME), "meme-add.tsv")],
            modelPath: dir.appendingPathComponent("bigram.sjlm").path, tinyPath: dir.appendingPathComponent("tinylm.sjtl").path,
            colloquialPath: dir.appendingPathComponent("colloquial.sjlm").path,
            shared: nil, ops: ops, counter: counter, engineFree: { [counter, free] in counter.freed(); free($0) }))
    }
}

/// Files a test changes. The test data are links into the repository, so every write first makes sure that the file is a regular one the test made.
enum OwnFile {
    struct NotRegular: Error {}

    static func check(_ file: URL) throws {
        guard try FileManager.default.attributesOfItem(atPath: file.path)[.type] as? FileAttributeType == .typeRegular else { throw NotRegular() }
    }

    static func breakPack(_ file: URL) throws {
        try check(file)
        try "not a row\n".write(to: file, atomically: true, encoding: .utf8)
    }

    /// Puts a copy of packs-default.sjpk where `dir` has the link to it.
    static func layer(in dir: URL) throws -> URL {
        let file = dir.appendingPathComponent(TestData.packimgBinName)
        let source = try XCTUnwrap(TestData.packimgBin)
        try FileManager.default.removeItem(at: file)
        try FileManager.default.copyItem(at: source, to: file)
        try check(file)
        return file
    }

    /// Changes one byte in the middle of the file in place: an engine that has it open reads the new byte.
    static func changeOneByte(_ file: URL) throws {
        try check(file)
        let handle = try FileHandle(forUpdating: file)
        defer { try? handle.close() }
        let at = try handle.seekToEnd() / 2
        try handle.seek(toOffset: at)
        let byte = try XCTUnwrap(handle.read(upToCount: 1)?.first)
        try handle.seek(toOffset: at)
        try handle.write(contentsOf: Data([byte ^ 1]))
    }
}

/// docs/spec/macos-shell.md §2.1, docs/spec/pack-layer-binary.md §5: when `load_lm` fails on an engine with packs, `PackBuild.run` frees the engine and builds it once more. Real
/// Resources and the real core; the tests answer for `load_lm` where the failure itself is not what they are about.
@MainActor
final class RebuildAfterLMTests: XCTestCase {
    private static let packs = UInt32(SHANJIE_PACK_DEFAULT)
    private static let withoutIT = UInt32(SHANJIE_PACK_DEFAULT) & ~UInt32(SHANJIE_PACK_IT)

    private func resources(without: Set<String> = []) throws -> URL {
        let dir = try XCTUnwrap(TestData.resources(only: Set(TestData.files.map(\.name)).subtracting(without)))
        try TestData.addBundledPack(to: dir)
        return dir
    }

    private func itPack(_ dir: URL) -> URL { dir.appendingPathComponent("packs/it-add.tsv") }

    /// `shanjie_engine_share` returns 3 for an engine without the n-gram model and 0 for one with it.
    private func hasModel(_ e: CoreEngine) -> Bool {
        let code = e.share(free: { shanjie_shared_free($0) }).1
        XCTAssertTrue(code == 0 || code == 3, "code \(code)")
        return code == 0
    }

    /// What `PackSwitchTests.word` becomes: `PackSwitchTests.withPack` only with the ACG pack.
    private func typed(_ e: CoreEngine) -> String {
        var marked = ""
        for c in PackSwitchTests.word {
            let key = c == " " ? ShanjieKey(kind: KeyMap.space, ch: 0, modifiers: 0) : ShanjieKey(kind: KeyMap.char, ch: c.unicodeScalars.first!.value, modifiers: 0)
            guard case .ok(let out) = e.key(key) else { XCTFail("a key failed"); return "" }
            marked = out.preedit
        }
        return marked
    }

    // 1. one failure: the second engine is the result.
    func testAFailedLoadBuildsTheEngineOnceMore() throws {
        let log = BuildLog()
        let result = log.build(try resources(), mask: Self.packs, answers: [3])
        XCTAssertEqual(result.notes, [.rebuiltAfterLM(code: 3)])
        XCTAssertEqual(result.attempts, 2)
        XCTAssertEqual(log.codes, [3, 0])
        XCTAssertTrue(result.allLoaded && result.tinyLoaded)
        XCTAssertEqual(result.loadedMask, Self.packs)
        XCTAssertEqual(log.freed, Array(log.engines.prefix(1)), "the first engine, once")
        XCTAssertEqual(log.liveAfterFree, [0], "freed before the second is made")
        XCTAssertEqual(log.liveAtLoad, [1, 1])
        XCTAssertEqual(log.counter.live, 1)
        let engine = try XCTUnwrap(CoreEngine.adopt(result.takeEngine()))
        XCTAssertTrue(hasModel(engine))
        XCTAssertEqual(typed(engine), PackSwitchTests.withPack)
    }

    // 2. two failures, with another code than the changed file's (any failure counts): the second engine without a model, as after one failure of an engine that is
    // not built again. The third answer is the core's, so that a build that goes on trying ends.
    func testASecondFailureKeepsTheEngineWithoutAModel() throws {
        let log = BuildLog()
        let result = log.build(try resources(), mask: Self.packs, answers: [4, 4])
        XCTAssertEqual(result.notes, [.rebuiltAfterLM(code: 4), .loadLMFailed(code: 4)])
        XCTAssertEqual(result.attempts, 2)
        XCTAssertEqual(log.codes, [4, 4])
        XCTAssertFalse(result.allLoaded || result.tinyLoaded)
        XCTAssertEqual(result.loadedMask, Self.packs)
        XCTAssertEqual(log.freed, Array(log.engines.prefix(1)))
        XCTAssertEqual(log.counter.live, 1)
        XCTAssertFalse(hasModel(try XCTUnwrap(CoreEngine.adopt(result.takeEngine()))))
    }

    // 3a. no model file: another engine would not have one either.
    func testNoModelFileBuildsOnce() throws {
        let log = BuildLog()
        let result = log.build(try resources(without: ["bigram.sjlm"]), mask: Self.packs)
        XCTAssertEqual(result.notes, [.loadLMFailed(code: 3)])
        XCTAssertEqual(log.codes, [3])
        XCTAssertEqual(result.attempts, 1)
        XCTAssertEqual(result.loadedMask, Self.packs)
        XCTAssertEqual(log.freed, [])
        XCTAssertTrue(result.hasEngine)
    }

    // 3b. no packs asked for: there is no layer to doubt.
    func testNoPacksAskedForBuildsOnce() throws {
        let log = BuildLog()
        let result = log.build(try resources(), mask: 0, answers: [3])
        XCTAssertEqual(result.notes, [.loadLMFailed(code: 3)])
        XCTAssertEqual(log.codes, [3])
        XCTAssertEqual(result.attempts, 1)
        XCTAssertEqual(log.freed, [])
        XCTAssertTrue(result.hasEngine)
    }

    // 3c. packs asked for, but the engine that was kept has none (the only pack is broken).
    func testAnEngineLeftWithoutItsPackIsNotBuiltAgain() throws {
        let dir = try resources()
        try OwnFile.breakPack(itPack(dir))
        let log = BuildLog()
        let result = log.build(dir, mask: UInt32(SHANJIE_PACK_IT), answers: [3])
        XCTAssertEqual(result.notes, [.packsFailed(code: 3, keptMask: 0), .loadLMFailed(code: 3)])
        XCTAssertEqual(log.codes, [3])
        XCTAssertEqual(result.attempts, 2, "with the pack, then the engine without packs that was kept")
        XCTAssertEqual(result.loadedMask, 0)
        XCTAssertEqual(log.freed, [])
        XCTAssertTrue(result.hasEngine)
    }

    // 4. after a dropped pack the second engine is made with the packs of the first, not with those asked for.
    func testTheSecondBuildKeepsThePackThatWasDropped() throws {
        let dir = try resources()
        try OwnFile.breakPack(itPack(dir))
        let log = BuildLog()
        let result = log.build(dir, mask: Self.packs, answers: [3])
        XCTAssertEqual(result.notes, [.packsFailed(code: 3, keptMask: Self.withoutIT), .rebuiltAfterLM(code: 3)])
        XCTAssertEqual(result.attempts, 5, "all, no packs, without ACG (still broken), without IT (works), and that one again")
        XCTAssertEqual(result.requestedMask, Self.packs)
        XCTAssertEqual(result.loadedMask, Self.withoutIT)
        XCTAssertEqual(log.codes, [3, 0])
        XCTAssertTrue(result.allLoaded)
        XCTAssertEqual(log.counter.live, 1)
        XCTAssertEqual(typed(try XCTUnwrap(CoreEngine.adopt(result.takeEngine()))), PackSwitchTests.withPack)
    }

    // 5. a pack broken between the two builds: the engine without packs.
    func testASecondBuildThatFailsFallsBackToNoPacks() throws {
        let dir = try resources()
        let it = itPack(dir)
        try OwnFile.check(it)
        let log = BuildLog()
        let result = log.build(dir, mask: Self.packs, answers: [3], before: { try OwnFile.breakPack(it) })
        XCTAssertEqual(result.notes, [.rebuiltAfterLM(code: 3), .packsFailed(code: 3, keptMask: 0)])
        XCTAssertEqual(result.attempts, 3)
        XCTAssertEqual(result.loadedMask, 0)
        XCTAssertEqual(log.codes, [3, 0])
        XCTAssertTrue(result.allLoaded)
        XCTAssertEqual(log.counter.live, 1)
        let engine = try XCTUnwrap(CoreEngine.adopt(result.takeEngine()))
        XCTAssertTrue(hasModel(engine))
        XCTAssertNotEqual(typed(engine), PackSwitchTests.withPack)
    }

    /// A file every engine needs is gone by then: no engine, with the notes of a first build that fails with and without packs.
    func testASecondBuildThatCannotBeMadeLeavesNoEngine() throws {
        let dir = try resources()
        let demote = dir.appendingPathComponent("demote.tsv")
        let log = BuildLog()
        let result = log.build(dir, mask: Self.packs, answers: [3], before: { try FileManager.default.removeItem(at: demote) })
        XCTAssertEqual(result.notes, [.rebuiltAfterLM(code: 3), .noPackBuildFailedToo(code: 3), .newFailed(code: 3)])
        XCTAssertEqual(result.attempts, 3)
        XCTAssertFalse(result.hasEngine)
        XCTAssertEqual(result.loadedMask, 0)
        XCTAssertEqual(log.codes, [3])
        XCTAssertEqual(log.freed, log.engines)
        XCTAssertEqual(log.counter.live, 0)
    }

    /// A pack file gone by then is no failure (docs/spec/lexicon-and-packs.md §4.3), but it is not loaded either.
    func testAPackFileGoneBeforeTheSecondBuildIsNotCounted() throws {
        let dir = try resources()
        let it = itPack(dir)
        let log = BuildLog()
        let result = log.build(dir, mask: Self.packs, answers: [3], before: { try FileManager.default.removeItem(at: it) })
        XCTAssertEqual(result.notes, [.rebuiltAfterLM(code: 3)])
        XCTAssertEqual(result.attempts, 2)
        XCTAssertEqual(result.loadedMask, Self.withoutIT)
        XCTAssertTrue(result.allLoaded)
    }

    // 6. the real failure, memory first: packs-default.sjpk is changed in place between the two steps that read it.
    func testALayerFileChangedInPlaceIsNotTrustedAndTheEngineIsBuiltAgain() throws {
        let mode = shanjie_asset_mode()
        defer { _ = shanjie_set_asset_mode(mode) }
        XCTAssertEqual(shanjie_set_asset_mode(0), 0)
        let dir = try PackSwitchBenchTests.resourcesWithRealPacks()
        let layer = try OwnFile.layer(in: dir)
        defer { try? FileManager.default.removeItem(at: layer) }

        let same = BuildLog()
        let untouched = same.build(dir, mask: Self.packs)
        XCTAssertEqual(same.codes, [0], "the file as it was: the first load_lm works")
        XCTAssertEqual(untouched.notes, [])
        XCTAssertEqual(untouched.attempts, 1)

        let log = BuildLog()
        let result = log.build(dir, mask: Self.packs, before: { try OwnFile.changeOneByte(layer) })
        XCTAssertEqual(log.codes, [3, 0], "the core refuses the changed file; the second engine does without it")
        XCTAssertEqual(result.notes, [.rebuiltAfterLM(code: 3)])
        XCTAssertEqual(result.attempts, 2)
        XCTAssertEqual(result.assetMode, 0)
        XCTAssertEqual(result.loadedMask, Self.packs)
        XCTAssertTrue(result.allLoaded)
        XCTAssertEqual(log.freed, Array(log.engines.prefix(1)))
        XCTAssertEqual(log.counter.live, 1)
        let engine = try XCTUnwrap(CoreEngine.adopt(result.takeEngine()))
        XCTAssertTrue(hasModel(engine))
        XCTAssertEqual(typed(engine), PackSwitchTests.withPack)
    }

    // 7. in the background: a switch that builds from the files (the current engine has no small model to share) swaps the second engine in.
    func testASwitchThatBuildsFromTheFilesSwapsInTheSecondEngine() throws {
        let builder = HeldPackBuilder()
        let shell = Shell(resources: try resources(without: [Shell.tinyLMFile]), panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: nil,
                          dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(),
                          englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(true), quotePackStore: MemoryQuotePackStore(),
                          glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(),
                          rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(),
                          packBuilder: builder, spacingStore: MemorySpacingStore())
        let log = BuildLog(counter: shell.engineCounter)
        shell.packBuildOps.loadLM = log.loadLM(answers: [3])
        shell.engineFree = log.free
        weak var before = shell.engine
        XCTAssertNotNil(before)
        let base = shell.engineBuilds
        shell.setItPack(false)
        builder.complete()
        XCTAssertEqual(shell.packBuildShared.last, false, "from the files")
        XCTAssertEqual(log.codes, [3, 0])
        XCTAssertEqual(shell.engineBuilds - base, 2)
        XCTAssertEqual(log.liveAtLoad, [2, 2], "the current engine and the one being built")
        XCTAssertEqual(log.liveAfterFree, [1])
        XCTAssertNil(before, "swapped")
        builder.flushDisposed()
        XCTAssertEqual(shell.engineCounter.live, 1)
        // The build made two engines and only the first is freed, so the one that is left is the second.
        XCTAssertEqual(log.engines.count, 2)
        XCTAssertNotEqual(log.engines[0], log.engines[1], "the model was loaded into the second engine, not into the freed one again")
        XCTAssertEqual(log.freed, Array(log.engines.prefix(1)))
        XCTAssertEqual(shell.loadedPackMask, Self.withoutIT)
        let engine = try XCTUnwrap(shell.engine)
        XCTAssertTrue(hasModel(engine))
        XCTAssertEqual(typed(engine), PackSwitchTests.withPack)
    }
}
