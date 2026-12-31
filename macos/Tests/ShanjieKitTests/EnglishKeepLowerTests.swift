import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// 自動套用英文正式寫法 and 保留小寫清單 (docs/spec/english-mixed.md §4.9), through the real core: the stored values, the window's commands and what is typed.
@MainActor
final class EnglishKeepLowerTests: XCTestCase {
    private var resources: URL!

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    private func makeShell(_ store: MemoryEnglishStore, apps: MemoryAppProfileStore = MemoryAppProfileStore(), layout: MemoryLayoutStore = MemoryLayoutStore()) -> Shell {
        Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: layout,
              learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
              abbreviationStore: MemoryAbbreviationStore(), englishStore: store, acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(),
              glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(),
              rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(),
              appProfileStore: apps, spacingStore: MemorySpacingStore())
    }

    /// `count` different words of `length` letters.
    private func words(_ count: Int, _ length: Int) -> [String] {
        (0..<count).map { n in
            let tail = [n / 676, n / 26 % 26, n % 26].map { String(UnicodeScalar(UInt8(0x61 + $0))) }.joined()
            return String(repeating: "w", count: length - 3) + tail
        }
    }

    /// What `word`, its first letter with Shift, is sent as.
    private func sent(_ word: String, _ c: Controller) -> String {
        let before = c.client.text.count
        c.type(String(word.prefix(1)), flags: .shift)
        c.type(String(word.dropFirst()))
        c.press(Keys.enter)
        return String(c.client.text.dropFirst(before))
    }

    // MARK: what is typed

    func testTheSwitchIsOnUntilTurnedOffAndIsKept() {
        let store = MemoryEnglishStore()
        let shell = makeShell(store)
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertTrue(model.englishOfficialCase)
        XCTAssertNil(store.englishOfficialCase, "nothing is written until it is chosen")
        XCTAssertNil(store.englishKeepLower)
        XCTAssertEqual(sent("macos", c), "macOS")
        model.setEnglishOfficialCase(false)
        XCTAssertEqual(store.englishOfficialCase, false)
        XCTAssertFalse(model.englishOfficialCase)
        XCTAssertEqual(sent("macos", c), "Macos")
        XCTAssertEqual(sent("chatgpt", c), "Chatgpt")
        c.session.perform(.toggleAcgPack)
        XCTAssertEqual(sent("macos", c), "Macos", "a replacement pack engine receives the saved setting")

        let restarted = Controller(makeShell(store))
        restarted.session.activate()
        XCTAssertEqual(sent("macos", restarted), "Macos")
        model.setEnglishOfficialCase(true)
        XCTAssertEqual(sent("macos", c), "macOS")
    }

    func testAWordOfTheListStaysAsTypedAndTheOthersDoNot() {
        let store = MemoryEnglishStore()
        let shell = makeShell(store)
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()
        XCTAssertNil(model.addEnglishKeepLower(" macOS "))
        XCTAssertEqual(model.englishKeepLower, ["macos"])
        XCTAssertEqual(store.englishKeepLower as? [String], ["macos"])
        XCTAssertEqual(sent("macos", c), "Macos")
        XCTAssertEqual(sent("chatgpt", c), "ChatGPT")
        c.session.perform(.toggleAcgPack)
        XCTAssertEqual(sent("macos", c), "Macos", "a replacement pack engine receives the list")
        XCTAssertNil(model.addEnglishKeepLower("chatgpt"))
        XCTAssertEqual(sent("chatgpt", c), "Chatgpt")

        let restarted = Controller(makeShell(store))
        restarted.session.activate()
        XCTAssertEqual(sent("macos", restarted), "Macos")
        XCTAssertEqual(sent("chatgpt", restarted), "Chatgpt")

        model.removeEnglishKeepLower("macos")
        XCTAssertEqual(store.englishKeepLower as? [String], ["chatgpt"])
        XCTAssertEqual(sent("macos", c), "macOS")
        XCTAssertEqual(sent("chatgpt", c), "Chatgpt")
        model.clearEnglishKeepLower()
        XCTAssertNil(store.englishKeepLower, "an empty list removes the key")
        XCTAssertTrue(model.englishKeepLower.isEmpty)
        XCTAssertEqual(sent("chatgpt", c), "ChatGPT")
    }

    func testAnOpenCompositionIsKeptThroughAChange() {
        let shell = makeShell(MemoryEnglishStore())
        let model = SettingsModel(shell: shell)
        let c = Controller(shell)
        c.session.activate()
        c.type("m", flags: .shift)
        c.type("acos")
        XCTAssertNil(model.addEnglishKeepLower("macos"))
        XCTAssertEqual(c.client.marked, "Macos")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "Macos", "the run ends by the list of now")
    }

    /// Double Pinyin has the same path.
    func testDoublePinyin() {
        let shell = makeShell(MemoryEnglishStore(keepLower: ["macos"]), layout: MemoryLayoutStore("flypy"))
        let c = Controller(shell)
        c.session.activate()
        XCTAssertEqual(sent("macos", c), "Macos")
        XCTAssertEqual(sent("chatgpt", c), "ChatGPT")
        SettingsModel(shell: shell).setEnglishOfficialCase(false)
        XCTAssertEqual(sent("chatgpt", c), "Chatgpt")
    }

    // MARK: the window

    func testWhenTheControlsWorkAndThatTheChoicesAreKept() {
        let shell = makeShell(MemoryEnglishStore(keepLower: ["macos"]))
        let model = SettingsModel(shell: shell)
        func enabled() -> [Bool] { [model.englishOfficialCaseEnabled, model.englishKeepLowerEnabled] }
        XCTAssertEqual(enabled(), [true, true])
        model.setEnglishOfficialCase(false)
        XCTAssertEqual(enabled(), [true, false], "the list goes grey with the switch above it")
        model.setEnglishOfficialCase(true)
        model.setEnglish(false)
        XCTAssertEqual(enabled(), [false, false])
        XCTAssertTrue(model.englishOfficialCase)
        XCTAssertEqual(model.englishKeepLower, ["macos"])
        model.setEnglish(true)
        for (layout, on) in [(InputMode.flypy, true), (.eten, false), (.pinyin, false), (.standard, true)] {
            model.selectLayout(layout)
            XCTAssertEqual(enabled(), [on, on], "\(layout)")
        }
        XCTAssertEqual(model.englishKeepLower, ["macos"])
    }

    func testTheWindowSaysWhyAWordIsNotTakenAndSendsNothing() {
        final class Recorder: SettingsBackend {
            var onEvent: ((SettingsEvent) -> Void)?
            var sent: [SettingsCommand] = []
            func send(_ command: SettingsCommand) { sent.append(command) }
        }
        let r = Recorder()
        let model = SettingsModel(backend: r)
        var s = SettingsSnapshot()
        s.englishKeepLower = ["macos"]
        model.apply(.snapshot(s))
        XCTAssertEqual(model.englishKeepLowerSummary, "1 個字")
        for typed in ["", "  ", "mac os", "mac1", "mac-os", "麥", "ｍａｃ", String(repeating: "a", count: 33)] {
            XCTAssertEqual(model.addEnglishKeepLower(typed), SettingsModel.englishKeepLowerNotAWord, typed)
        }
        XCTAssertEqual(model.addEnglishKeepLower("MacOS"), SettingsModel.englishKeepLowerRepeated)
        s.englishKeepLower = words(500, 30)
        model.apply(.snapshot(s))
        XCTAssertEqual(model.addEnglishKeepLower("macos"), SettingsModel.englishKeepLowerFull)
        XCTAssertEqual(r.sent, [])
        s.englishKeepLower = []
        model.apply(.snapshot(s))
        XCTAssertEqual(model.englishKeepLowerSummary, "沒有字")
        XCTAssertNil(model.addEnglishKeepLower(" Git "))
        XCTAssertEqual(r.sent, [.addEnglishKeepLower("Git")])
    }

    /// The input method checks for itself: the window's list may be older than its own.
    func testAChangeThatIsNoneWritesNothing() {
        let store = MemoryEnglishStore(keepLower: ["macos", "not a word"])
        let host = SettingsHost(shell: makeShell(store))
        for c in [SettingsCommand.addEnglishKeepLower("MACOS"), .removeEnglishKeepLower("git")] { host.apply(c) }
        XCTAssertEqual(store.englishKeepLower as? [String], ["macos", "not a word"])
        host.apply(.removeEnglishKeepLower("MacOS"))
        XCTAssertNil(store.englishKeepLower)
    }

    // MARK: the stored value

    func testOnlyWordsAreReadFromTheStoredValue() {
        XCTAssertEqual(EnglishKeepLower.parse(nil), [])
        for root in ["macos", 7, true, Data("macos".utf8), Date(), ["macos": "macos"], NSNull()] as [Any] {
            XCTAssertEqual(EnglishKeepLower.parse(root), [], "\(type(of: root))")
        }
        let mixed: [Any] = [
            "python", "macOS", "MACOS", "", " git", "git ", "gi t", "git\n", "g\u{0}t", "g1t", "gi-t", "#git", "don't", "é", "e\u{301}", "\u{212A}", "ｇｉｔ", "麥",
            "\u{202E}git", String(repeating: "a", count: 33), String(repeating: "a", count: 1 << 20), 7, 1.5, true, Data("git".utf8), Date(), NSNull(),
            ["git"], ["git": "git"], "Git", String(repeating: "B", count: 32),
        ]
        XCTAssertEqual(EnglishKeepLower.parse(mixed), [String(repeating: "b", count: 32), "git", "macos", "python"])
        let shell = makeShell(MemoryEnglishStore(keepLower: mixed))
        XCTAssertEqual(shell.englishKeepLower.count, 4)
        XCTAssertNotNil(shell.engine)
    }

    func testOnlyTheFirst500ElementsAreLookedAt() {
        let all = words(501, 10)
        XCTAssertEqual(EnglishKeepLower.parse(all), Array(all.prefix(500)))
        XCTAssertEqual(EnglishKeepLower.parse(Array(repeating: 7 as Any, count: 499) + ["git", "macos"] as [Any]), ["git"])
        /// Counts what is asked of it, and says it holds far more than anyone should go through.
        final class Endless: NSArray, @unchecked Sendable {
            nonisolated(unsafe) var asked = 0
            override var count: Int { 50_000_000 }
            override func object(at index: Int) -> Any {
                asked += 1
                return "git"
            }
        }
        let endless = Endless()
        XCTAssertEqual(EnglishKeepLower.parse(endless), ["git"])
        XCTAssertLessThanOrEqual(endless.asked, 500)
    }

    /// The core takes 16,384 bytes at once: 500 words of 30 letters, but not 500 of 32.
    func testNoListIsMoreThanTheCoreTakes() throws {
        let engine = try XCTUnwrap(makeShell(MemoryEnglishStore()).engine)
        func takes(_ list: [String]) -> Bool { if case .ok = engine.setEnglishKeepLower(list) { true } else { false } }
        for list in [words(500, 30), words(495, 32), words(496, 32), []] {
            XCTAssertEqual(EnglishKeepLower.parse(list), list)
            XCTAssertTrue(takes(list), "\(list.count) words")
        }
        let most = EnglishKeepLower.parse(words(500, 32))
        XCTAssertEqual(most.count, 496, "what is over is left out, not the whole list")
        XCTAssertTrue(takes(most))
        XCTAssertFalse(takes(words(497, 32)), "premise: the core refuses one more")
        // To the byte.
        let full = try XCTUnwrap(EnglishKeepLower.adding(String(repeating: "x", count: 16), to: most))
        XCTAssertEqual(full.joined(separator: "\n").utf8.count, 16_384)
        XCTAssertTrue(takes(full))
        XCTAssertNil(EnglishKeepLower.adding(String(repeating: "x", count: 17), to: most))
        XCTAssertNil(EnglishKeepLower.adding("a", to: words(500, 30)))
    }

    // MARK: the line to the window

    /// The whole list always goes, whatever the app list leaves; that one is cut when it must be.
    func testAFullListAndThreeThousandAppsFitTheLine() throws {
        for list in [words(495, 32), words(496, 32), words(500, 30)] {
            for (name, whole) in [("com.example.some-company.app", true), (String(repeating: "b", count: 200), false)] {
                let apps = Dictionary(uniqueKeysWithValues: (0..<3_000).map { (name + String(format: "%05d", $0), "formal") })
                let shell = makeShell(MemoryEnglishStore(keepLower: list), apps: MemoryAppProfileStore(apps))
                let host = SettingsHost(shell: shell)
                var snapshots: [SettingsSnapshot] = []
                host.onEvent = { if case .snapshot(let s) = $0 { snapshots.append(s) } }
                host.sendSnapshot()
                let got = try XCTUnwrap(snapshots.first)
                XCTAssertEqual(got.englishKeepLower, list)
                XCTAssertTrue(got.englishOfficialCase && got.englishOfficialCaseEnabled && got.englishKeepLowerEnabled)
                XCTAssertEqual(got.appProfiles.count == 3_000, whole)
                XCTAssertGreaterThan(got.appProfiles.count, 500)
                let line = try XCTUnwrap(SettingsEvent.snapshot(got).encoded())
                XCTAssertLessThanOrEqual(line.count, SettingsWire.maxLineToSettings)
                XCTAssertEqual(try SettingsEvent.decode(line), .snapshot(got))
                XCTAssertLessThanOrEqual(list.joined(separator: "\n").utf8.count, EnglishKeepLower.maxBytes)
            }
        }
    }
}
