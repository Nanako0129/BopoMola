import AppKit
import CShanjie
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// docs/spec/macos-shell.md §2.1: a layout change switches the engine in place. Real Resources and the real core; background builds are completed by hand
/// (`HeldPackBuilder`), and a failed switch is made with `Shell.layoutSwitch`.
@MainActor
final class LayoutSwitchTests: XCTestCase {
    static let layouts: [InputMode] = [.standard, .eten, .flypy, .pinyin]

    struct Rig {
        let shell: Shell
        let builder: HeldPackBuilder
        let reranks: HeldRerankRunner
        let layoutStore: MemoryLayoutStore
    }

    override func tearDown() {
        _ = shanjie_set_asset_mode(0)  // process-wide: every build sets it
        super.tearDown()
    }

    private func resourcesWithPacks() throws -> URL {
        let dir = try XCTUnwrap(TestData.resources())
        try TestData.addBundledPack(to: dir)
        return dir
    }

    private func rig(_ layout: InputMode = .standard, resources: URL? = nil, learning: URL? = nil, scheme: ShuangpinStore = MemoryShuangpinStore(),
                     schemeFile: ShuangpinFileStore? = nil, secure: @escaping () -> Bool = { false }) throws -> Rig {
        let builder = HeldPackBuilder(), reranks = HeldRerankRunner(), store = MemoryLayoutStore(layout.rawValue)
        let shell = Shell(resources: try resources ?? resourcesWithPacks(), panel: FakePanel(), isSecureInput: secure, layoutStore: store,
                          learningDirectory: learning, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
                          abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(true),
                          quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(),
                          rerankStore: MemoryRerankStore(), rerankRunner: reranks, profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(),
                          packBuilder: builder, spacingStore: MemorySpacingStore(), shuangpinStore: scheme,
                          shuangpinFileStore: schemeFile, assetModeStore: MemoryAssetModeStore())
        return Rig(shell: shell, builder: builder, reranks: reranks, layoutStore: store)
    }

    private func controller(_ shell: Shell) -> Controller {
        let c = Controller(shell)
        c.session.activate()
        return c
    }

    /// What `keys` compose to, then discarded.
    private func typed(_ c: Controller, _ keys: String) -> String {
        c.type(keys)
        let marked = c.client.marked
        c.press(Keys.esc)
        return marked
    }

    /// Keys that compose 你好 in each layout (Double Pinyin: the Microsoft scheme).
    private static func hello(_ layout: InputMode) -> String {
        switch layout {
        case .standard: "su3cl3"
        case .eten: "ne3hz3"
        case .flypy: "nihk"
        case .pinyin: "nihao"
        }
    }

    /// Everything the person can see after each key: a sentence of the layout, the candidate window and the grid, a commit, then keys that mean something else in
    /// every layout, modified ones included.
    private func trace(_ r: Rig, _ layout: InputMode) -> [String] {
        let c = controller(r.shell)
        var out: [String] = []
        func note() {
            r.reranks.drain()
            let p = c.panel
            out.append("\(c.client.marked)|\(p.visible)|\(p.selected)|\(p.columns)|\(p.items.joined(separator: ","))|\(p.hint ?? "")")
        }
        func type(_ keys: String, _ flags: NSEvent.ModifierFlags = []) { for k in keys { out.append("\(c.type(String(k), flags: flags))"); note() } }
        func press(_ code: UInt16) { out.append("\(c.press(code))"); note() }
        let sentence = switch layout {
        case .standard: RerankRow.standardKeys
        case .eten: RerankRow.etenKeys
        case .flypy: "nihkwomf"
        case .pinyin: "womenmingtianqu"
        }
        type(sentence)
        press(125)  // down
        press(125)
        press(Keys.esc)
        press(Keys.enter)
        type(Self.hello(layout))
        press(Keys.space)
        press(Keys.enter)
        type("ab3;/,- 9")
        type("a2,/`", .shift)
        press(51)  // backspace
        press(Keys.esc)
        press(Keys.esc)
        return out + c.client.calls.map { "\($0)" }
    }

    /// One shell goes through all twelve changes, each from the middle of a composition; after each it must do what a shell started with that layout does.
    func testEveryChangeGivesWhatAShellStartedWithThatLayoutDoes() throws {
        let dir = try resourcesWithPacks()
        let s = try rig(resources: dir, learning: TestLearning.directory())
        let engine = try XCTUnwrap(s.shell.engine)
        let builds = s.shell.engineBuilds
        // Every ordered pair of different layouts once.
        let walk: [InputMode] = [.standard, .eten, .standard, .flypy, .standard, .pinyin, .eten, .flypy, .eten, .pinyin, .flypy, .pinyin, .standard]
        XCTAssertEqual(Set(zip(walk, walk.dropFirst()).map { "\($0)\($1)" }).count, 12)
        var expected: [InputMode: (trace: [String], menu: [MenuEntry], snapshot: SettingsSnapshot)] = [:]
        for layout in Self.layouts {
            let f = try rig(layout, resources: dir, learning: TestLearning.directory())
            let t = trace(f, layout)
            XCTAssertTrue(t.contains { $0.contains("你好") }, "premise: the keys of \(layout) type words")
            expected[layout] = (t, controller(f.shell).session.menu, SettingsHost(shell: f.shell).snapshot())
        }
        for (from, to) in zip(walk, walk.dropFirst()) {
            let c = controller(s.shell)
            // A change keeps what was learned; the other shell learned nothing, so the choices of the trace before are cleared, before the change.
            XCTAssertEqual(engine.learningClear(), 0)
            c.type(Self.hello(from))
            c.session.selectLayout(to)
            // Hanyu Pinyin commits the letters when a composition is ended for it, as on a change of focus.
            XCTAssertEqual(c.client.text, from == .pinyin ? "nihao" : "你好", "\(from) to \(to): the composition was committed before the call returned")
            XCTAssertEqual(c.client.marked, "")
            XCTAssertFalse(c.panel.visible)
            XCTAssertEqual(s.layoutStore.layout, to.rawValue)
            XCTAssertTrue(s.shell.engine === engine, "\(from) to \(to): the same engine")
            let want = try XCTUnwrap(expected[to])
            let got = trace(s, to)
            XCTAssertEqual(got.count, want.trace.count, "\(from) to \(to)")
            if let i = got.indices.first(where: { $0 < want.trace.count && got[$0] != want.trace[$0] }) {
                XCTFail("\(from) to \(to), step \(i): \(got[i]) instead of \(want.trace[i]); before it \(got[max(0, i - 4)..<i])")
            }
            XCTAssertEqual(c.session.menu, want.menu, "\(from) to \(to)")
            XCTAssertEqual(SettingsHost(shell: s.shell).snapshot(), want.snapshot, "\(from) to \(to)")
        }
        XCTAssertEqual(s.shell.engineBuilds, builds, "nothing was built")
        XCTAssertEqual(s.builder.received, 0)
    }

    func testTheSameLayoutKeepsTheComposition() throws {
        let r = try rig()
        let c = controller(r.shell)
        c.type("su3")
        c.session.selectLayout(.standard)
        XCTAssertEqual(c.client.marked, "你")
        XCTAssertEqual(c.client.text, "")
    }

    /// The core reads the lexicon through to build a layout's table: the idle trim is armed although no key was typed.
    func testAChangeArmsTheIdleTrim() throws {
        let r = try rig()
        var armed = 0
        r.shell.idleTrimSchedule = { _, _ in armed += 1 }
        r.shell.selectLayout(.standard)
        XCTAssertEqual(armed, 0, "nothing changed")
        r.shell.selectLayout(.flypy)
        XCTAssertEqual(armed, 1)
    }

    // MARK: the Double Pinyin scheme

    /// GB `nihc`, Microsoft `nihk` (ShuangpinTests).
    func testTheSchemeOfNowIsSentOnTheWayBackToDoublePinyin() throws {
        let store = MemoryShuangpinStore(scheme: "gb")
        let r = try rig(.flypy, scheme: store)
        let c = controller(r.shell)
        let model = SettingsModel(shell: r.shell)
        XCTAssertEqual(typed(c, "nihc"), "你好")
        model.selectLayout(.standard)
        model.selectLayout(.flypy)
        XCTAssertEqual(typed(c, "nihc"), "你好", "GB stays GB")
        model.selectLayout(.standard)
        model.selectShuangpinScheme(.microsoft)
        model.selectLayout(.flypy)
        XCTAssertEqual(typed(c, "nihk"), "你好", "the engine had GB from before: Microsoft is sent too")
        XCTAssertNotEqual(typed(c, "nihc"), "你好")
    }

    func testAMissingCustomSchemeFallsBackToMicrosoft() throws {
        let files = MemoryShuangpinFileStore(ShuangpinSchemeData(Array(ShuangpinTests.xiaoheINI.utf8)))
        let r = try rig(.flypy, scheme: MemoryShuangpinStore(scheme: "custom", customName: "xiaohe.ini"), schemeFile: files)
        let c = controller(r.shell)
        let model = SettingsModel(shell: r.shell)
        XCTAssertEqual(typed(c, "nihc"), "你好", "premise: the custom scheme is on")
        model.selectLayout(.pinyin)
        XCTAssertTrue(files.delete())
        model.selectLayout(.flypy)
        XCTAssertEqual(model.shuangpinScheme, .microsoft)
        XCTAssertFalse(model.hasCustomShuangpin)
        XCTAssertEqual(typed(c, "nihk"), "你好")
    }

    // MARK: together with a background build

    private static let packKeys = [InputMode.standard: PackSwitchTests.word, .eten: Layouts.keys("ㄏㄨㄣˋ ㄉㄨㄣˋ ㄓ ㄓˋ", eten: true)]

    /// A build for a pack or a load mode was made with the old layout: it is not thrown away, the engine is switched when it is installed.
    func testABuildOfTheOldLayoutIsInstalledInTheNewOne() throws {
        for finishedFirst in [false, true] {
            for speed in [false, true] {
                let what = "finished before the change: \(finishedFirst), load mode: \(speed)"
                let r = try rig()
                let c = controller(r.shell)
                let builds = r.shell.engineBuilds
                XCTAssertEqual(typed(c, Self.packKeys[.standard]!), PackSwitchTests.withPack, "premise")
                weak var before = r.shell.engine
                if speed { r.shell.setSpeedFirst(true) } else { r.shell.setAcgPack(false) }
                if finishedFirst {
                    c.type("su3")
                    r.builder.complete()
                    XCTAssertTrue(r.shell.hasReady, "premise: it waits for the composition")
                }
                r.shell.selectLayout(.eten)
                XCTAssertTrue(r.shell.engine === before, "\(what): the current engine was switched")
                XCTAssertEqual(typed(c, "ne3hz3"), "你好", what)
                if finishedFirst { XCTAssertTrue(spin(timeout: 5) { !r.shell.hasReady }, what) } else { r.builder.complete() }
                XCTAssertTrue(r.shell.engine !== before, what)
                XCTAssertEqual(r.shell.layout, .eten)
                XCTAssertEqual(typed(c, "ne3hz3"), "你好", "\(what): the new engine has the new layout")
                XCTAssertEqual(typed(c, Self.packKeys[.eten]!) == PackSwitchTests.withPack, speed, "\(what): and the packs of now")
                XCTAssertEqual(r.shell.engine?.assetMode, speed ? 1 : 0, what)
                XCTAssertEqual(r.shell.engineBuilds - builds, 1, "\(what): built once")
                XCTAssertEqual(r.builder.received, 1, what)
                r.builder.flushDisposed()
                XCTAssertEqual(r.shell.engineCounter.live, 1, what)
            }
        }
    }

    /// Several choices while a build runs: the engine in use follows each, and the build is installed once, in the last.
    func testSeveralChangesDuringOneBuild() throws {
        let r = try rig()
        let c = controller(r.shell)
        let builds = r.shell.engineBuilds
        r.shell.setAcgPack(false)
        for layout in [InputMode.eten, .pinyin, .standard, .flypy] {
            r.shell.selectLayout(layout)
            c.type(Self.hello(layout))
            c.press(layout == .standard || layout == .eten ? Keys.enter : Keys.space)
        }
        XCTAssertEqual(c.client.text, "你好你好你好你好")
        r.builder.complete()
        XCTAssertEqual(r.shell.loadedPackMask & CoreEngine.packACG, 0, "the new engine is in use")
        XCTAssertEqual(typed(c, Self.hello(.flypy)), "你好")
        XCTAssertEqual(r.shell.engineBuilds - builds, 1)
        XCTAssertEqual(r.builder.received, 1)
        XCTAssertEqual(r.shell.engineCounter.live, 1)
    }

    /// Secure input does not stop the commit a change makes (docs/spec/macos-shell.md §12), nor the change.
    func testAChangeUnderSecureInputCommitsAndSwitches() throws {
        final class Gate { var secure = false }
        let gate = Gate()
        let r = try rig(secure: { gate.secure })
        let c = controller(r.shell)
        c.type("su3cl3")
        gate.secure = true
        r.shell.selectLayout(.eten)
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertEqual(c.client.marked, "")
        gate.secure = false
        XCTAssertEqual(typed(c, "ne3hz3"), "你好")
    }

    // MARK: a switch that fails

    func testAFailedSwitchBuildsAnEngine() throws {
        let r = try rig()
        let c = controller(r.shell)
        let builds = r.shell.engineBuilds
        weak var before = r.shell.engine
        r.shell.layoutSwitch = { _, _ in .failed(4) }
        c.type("su3")
        r.shell.selectLayout(.eten)
        XCTAssertEqual(c.client.text, "你")
        XCTAssertFalse(c.panel.visible)
        XCTAssertNil(before, "the engine of unknown layout is gone")
        XCTAssertEqual(r.shell.engineBuilds - builds, 1)
        XCTAssertEqual(r.shell.engineCounter.live, 1)
        XCTAssertEqual(typed(c, "ne3hz3"), "你好")
    }

    /// The switch fails while a build runs: an engine is built here, and the running build, still wanted, replaces it when it is done.
    func testAFailedSwitchDuringABackgroundBuild() throws {
        let r = try rig()
        let c = controller(r.shell)
        let frees = HandleFrees()
        r.shell.setAcgPack(false)
        r.shell.engineFree = frees.free  // of the engine built here; the running build's was fixed when it started
        let real = r.shell.layoutSwitch
        r.shell.layoutSwitch = { _, _ in .failed(4) }
        r.shell.selectLayout(.eten)
        r.shell.layoutSwitch = real
        XCTAssertEqual(r.shell.loadedPackMask & CoreEngine.packACG, 0, "built with the packs of now")
        XCTAssertEqual(typed(c, "ne3hz3"), "你好")
        weak var here = r.shell.engine
        r.builder.complete()
        XCTAssertNil(here)
        XCTAssertEqual(frees.freed, 1)
        XCTAssertEqual(frees.doubleFrees, 0)
        XCTAssertEqual(r.shell.engineCounter.live, 1)
        XCTAssertEqual(typed(c, "ne3hz3"), "你好", "the build was made with the old layout and switched")
        XCTAssertNotEqual(typed(c, Self.packKeys[.eten]!), PackSwitchTests.withPack)
        frees.release { shanjie_engine_free($0) }
    }

    func testWithoutAnEngineAChangeBuildsOne() throws {
        let empty = FileManager.default.temporaryDirectory.appendingPathComponent("shanjie-empty-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: empty, withIntermediateDirectories: true)
        let r = try rig(resources: empty)
        XCTAssertNil(r.shell.engine, "premise: nothing to build from")
        let full = try resourcesWithPacks()
        for name in try FileManager.default.contentsOfDirectory(atPath: full.path) {
            try FileManager.default.moveItem(at: full.appendingPathComponent(name), to: empty.appendingPathComponent(name))
        }
        r.shell.selectLayout(.eten)
        XCTAssertNotNil(r.shell.engine)
        XCTAssertEqual(typed(controller(r.shell), "ne3hz3"), "你好")
    }

    /// The engine a background build made cannot take the layout: it is not installed, and one is built with the layout and the packs of now.
    func testAFailedSwitchOfABackgroundBuildBuildsAnEngine() throws {
        let r = try rig()
        let c = controller(r.shell)
        let frees = HandleFrees()
        r.shell.engineFree = frees.free
        let builds = r.shell.engineBuilds
        r.shell.setAcgPack(false)
        r.shell.selectLayout(.eten)
        var asked: [UInt32] = []
        r.shell.layoutSwitch = { asked.append($1); return .failed(4) }
        r.builder.complete()
        XCTAssertEqual(asked, [1], "only the new engine was asked, once")
        XCTAssertEqual(r.shell.engineBuilds - builds, 2, "the background build and the one here")
        XCTAssertEqual(frees.freed, 1, "the engine that was not installed; the one before it was made with the default free")
        XCTAssertEqual(frees.doubleFrees, 0)
        XCTAssertEqual(r.shell.engineCounter.live, 1)
        XCTAssertEqual(r.shell.loadedPackMask & CoreEngine.packACG, 0)
        XCTAssertEqual(typed(c, "ne3hz3"), "你好")
        XCTAssertNotEqual(typed(c, Self.packKeys[.eten]!), PackSwitchTests.withPack, "the packs of now")
        frees.release { shanjie_engine_free($0) }
    }

    // MARK: what was learned

    /// The word chosen once comes first after a change of layout, with no file read again; and a word whose forgetting could not be written does not come back with
    /// one (docs/spec/learning.md §10.3).
    func testLearnedAndForgottenWordsStayAsTheyAre() throws {
        let dir = TestLearning.directory()
        let r = try rig(learning: dir)
        let c = controller(r.shell)
        c.client.before = "他們"
        c.type("su3 ")
        let first = try XCTUnwrap(c.panel.items.first), second = try XCTUnwrap(c.panel.items.dropFirst().first)
        c.type("2")
        c.press(Keys.enter)
        /// ㄋㄧˇ after the same two characters: the candidate window's first item.
        func top(_ keys: String) -> String? {
            let d = controller(r.shell)
            d.client.before = "他們"
            d.type(keys)
            defer { d.press(Keys.esc); d.press(Keys.esc) }
            return d.panel.items.first
        }
        XCTAssertEqual(top("su3 "), second, "premise: learned")
        r.shell.selectLayout(.eten)
        XCTAssertEqual(top("ne3 "), second, "still learned")

        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: dir.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: dir.path) }
        let d = controller(r.shell)
        d.client.before = "他們"
        d.type("ne3 ")
        d.press(51, flags: .command)
        d.press(Keys.esc)
        d.press(Keys.esc)
        XCTAssertEqual(r.shell.engine?.learningStatus(), 1, "premise: the rewrite failed")
        XCTAssertFalse(TestLearning.records(in: dir).isEmpty, "premise: the file still has the word")
        XCTAssertEqual(top("ne3 "), first, "forgotten")
        r.shell.selectLayout(.standard)
        XCTAssertEqual(top("su3 "), first, "and not read back from the file")
    }
}
