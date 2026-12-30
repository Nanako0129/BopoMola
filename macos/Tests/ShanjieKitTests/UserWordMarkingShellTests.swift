import AppKit
import CShanjie
import Carbon.HIToolbox
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// 圈選加詞 (docs/spec/keys-and-composition.md §4.1.7, docs/spec/macos-shell.md §4): what the client and the hints get while a part of the
/// composition is marked, Return on it, the setting, and that nothing is different without it. Which key does what is the core's
/// (core/tests/engine_user_words_marking.rs).
@MainActor
final class UserWordMarkingShellTests: XCTestCase {
    private var resources: URL!

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    @MainActor private final class Rig {
        let hint = FakeShiftHint()
        let runner = HeldRerankRunner()
        let store: MemoryHalfPunctStore
        let dir: URL?
        var secure = false
        private(set) var shell: Shell!
        private(set) var c: Controller!

        init(_ resources: URL, on: Bool? = true, dir: URL? = TestLearning.directory(), layout: String? = nil, commitOnly: Bool = false,
             bundle: String = "com.apple.TextEdit", packBuilder: PackBuilder = ImmediatePackBuilder()) {
            store = MemoryHalfPunctStore(userWordMarking: on)
            self.dir = dir
            shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { [unowned self] in secure }, layoutStore: MemoryLayoutStore(layout),
                          learningDirectory: dir, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
                          abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(),
                          quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
                          candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: runner,
                          profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), packBuilder: packBuilder,
                          spacingStore: MemorySpacingStore(), shiftToggleStore: MemoryShiftToggleStore(true), shiftHint: hint, halfPunctStore: store)
            shell.mouseAgo = { 1000 }
            shell.uptime = { 0.1 }
            shell.setShiftEnterCommitOnly(commitOnly)
            c = Controller(shell, bundle: bundle)
            c.session.activate()
        }

        /// The words of the file, newest last.
        var words: [String] {
            guard let dir, let text = try? String(contentsOf: dir.appendingPathComponent("userwords.tsv"), encoding: .utf8) else { return [] }
            return text.split(separator: "\n").dropFirst().map { String($0.split(separator: "\t")[1]) }
        }

        func mark(_ n: Int, _ code: Int = kVK_LeftArrow) { for _ in 0..<n { XCTAssertTrue(c.press(UInt16(code), flags: .shift)) } }

        func held(_ code: UInt16 = Keys.enter, flags: NSEvent.ModifierFlags = []) -> Bool {
            c.session.handle(Keys.event(code, flags: flags, repeated: true))
        }

        /// The text under the thick underline; the rest has a single one.
        var thick: String {
            var s = ""
            for r in c.client.underlineRuns {
                if r.style == NSUnderlineStyle.thick.rawValue { s += (c.client.marked as NSString).substring(with: r.range) } else {
                    XCTAssertEqual(r.style, NSUnderlineStyle.single.rawValue)
                }
            }
            return s
        }
    }

    private static let hello = "su3cl3"  // 你好

    // MARK: what is shown

    func testTheMarkedPartIsUnderlinedAndTheHintSaysWhatReturnDoes() {
        let r = Rig(resources), c = r.c!
        c.type(Self.hello + "a87")
        XCTAssertEqual(c.client.marked, "你好嗎")
        XCTAssertEqual(r.thick, "")
        XCTAssertTrue(c.panel.visible, "premise: a prediction row")
        XCTAssertNil(c.panel.hint)
        r.mark(1)
        XCTAssertEqual(r.thick, "嗎")
        XCTAssertEqual(c.client.calls.last, .mark("你好嗎", cursor: 2, underlined: true))
        XCTAssertEqual(c.panel.hint, "Return：加入自訂詞")
        XCTAssertEqual(c.client.lineCursor, 2, "at the start of the marked part")
        c.client.line = NSRect(x: 50, y: 200, width: 8, height: 18)
        r.mark(1)
        XCTAssertEqual(r.thick, "好嗎")
        XCTAssertEqual(c.client.lineCursor, 1)
        XCTAssertEqual(c.panel.lineRect, c.client.line)
        r.mark(1, kVK_RightArrow)
        XCTAssertEqual(r.thick, "嗎")
        r.mark(1, kVK_Home)
        XCTAssertEqual(r.thick, "你好嗎")
        XCTAssertEqual(c.panel.hint, "Return：加入自訂詞")
        r.mark(1, kVK_End)
        XCTAssertEqual(r.thick, "", "back where it began")
        XCTAssertNil(c.panel.hint)
        XCTAssertEqual(c.client.text, "")
        XCTAssertEqual(r.words, [])
        XCTAssertEqual(r.hint.shown.count, 0, "nothing above the line")
    }

    /// Marked from the left, the hint stays where the marked part begins; it lies as the prediction row does, and a click on it picks nothing.
    func testTheHintStaysAtTheStart() {
        for vertical in [false, true] {
            let r = Rig(resources), c = r.c!
            SettingsModel(shell: r.shell).setCandidateVertical(vertical)
            c.type(Self.hello + "a87")
            c.press(UInt16(kVK_Home))
            r.mark(1, kVK_RightArrow)
            XCTAssertEqual(c.client.lineCursor, 0)
            let asks = c.client.lineAsks
            r.mark(1, kVK_RightArrow)
            XCTAssertEqual(r.thick, "你好")
            XCTAssertEqual(c.client.lineAsks, asks, "asked once")
            XCTAssertEqual(c.panel.hint, "Return：加入自訂詞")
            XCTAssertEqual(c.panel.vertical, vertical ? VerticalLayout.predictions : 0)
            XCTAssertFalse(c.session.candidateSelected(at: 0))
            XCTAssertEqual(r.thick, "你好")
        }
    }

    /// Taking the mark away moves no cursor and changes no text, and still has to reach the client.
    func testTheUnderlineGoesWithTheMark() {
        let r = Rig(resources), c = r.c!
        for take in [Keys.esc, Keys.enter] {
            c.type(Self.hello)
            r.mark(2)
            let calls = c.client.calls.count
            XCTAssertTrue(c.press(take))
            XCTAssertEqual(Array(c.client.calls[calls...]), [.mark("你好", cursor: 0, underlined: true)])
            XCTAssertEqual(r.thick, "")
            XCTAssertNil(c.panel.hint)
            XCTAssertEqual(c.client.text, "")
            c.press(Keys.esc)
        }
        XCTAssertEqual(r.words, ["你好"])
    }

    /// Other ends of a mark, none of which adds: the settings switch, another one, a layout, English, a click elsewhere, another client.
    func testAMarkGoesWithoutAWord() {
        let ends: [(String, @MainActor (Rig) -> Void)] = [
            ("the setting", { SettingsModel(shell: $0.shell).setUserWordMarking(false) }),
            ("another setting", { SettingsModel(shell: $0.shell).setFuzzy(bit: 0, true) }),
            ("a letter", { $0.c.type("s") }),
            ("commit", { $0.c.session.commitComposition() }),
            ("deactivate", { $0.c.session.deactivate() }),
            ("a layout", { $0.c.session.selectLayout(.eten) }),
        ]
        for (name, end) in ends {
            let r = Rig(resources), c = r.c!
            c.type(Self.hello)
            r.mark(2)
            XCTAssertEqual(r.thick, "你好")
            end(r)
            XCTAssertEqual(r.thick, "", name)
            XCTAssertNil(c.panel.hint, name)
            XCTAssertEqual(r.words, [], name)
            XCTAssertTrue(c.session.handle(Keys.event(Keys.enter)) || c.client.marked.isEmpty, name)
            XCTAssertEqual(r.words, [], name)
            XCTAssertEqual(r.hint.shown.count, 0, name)
        }
    }

    /// What is on screen and what the core has agree: the thick underline and the hint are there as long as a part is marked, and Return adds the word
    /// then and sends the text otherwise. `what` was done to `你好` marked as a whole; the composition is gone afterwards. Whether the core had the mark.
    @discardableResult
    private func checkTheMark(_ r: Rig, _ what: String, line: UInt = #line) -> Bool {
        let c = r.c!
        // This setting takes no mark away, and its value stays.
        guard case .ok(let o)? = r.shell.engine?.setEnglishRawPreedit(r.shell.englishRawPreeditOn) else { XCTFail("no snapshot", line: line); return false }
        let marked = o.markLength > 0
        XCTAssertEqual(r.thick.isEmpty, !marked, "the underline: \(what)", line: line)
        XCTAssertEqual(c.panel.hint == Shell.markingHint, marked, "the hint: \(what)", line: line)
        XCTAssertEqual(r.shell.marking, marked, what, line: line)
        XCTAssertEqual(c.client.marked, o.preedit, what, line: line)
        if c.client.marked.isEmpty { return marked }
        let sent = c.client.text, words = r.hint.shown.count
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text != sent, !marked, "Return sends: \(what)", line: line)
        XCTAssertEqual(r.hint.shown.count, words + (marked ? 1 : 0), "Return adds: \(what)", line: line)
        for _ in 0..<4 where !c.client.marked.isEmpty { c.press(Keys.esc) }
        return marked
    }

    /// Every command of the settings window with a part marked. Most settings take the mark away in the core, also those that change nothing else on
    /// screen, and each has to show it. The commands come from the list of the protocol's tests, so a setting that is added is in here.
    func testEverySettingShowsWhatBecameOfTheMark() {
        var kept = 0, gone = 0
        for vertical in [false, true] {
            // No pack is built: the engine is one and the same.
            let r = Rig(resources, packBuilder: HeldPackBuilder()), c = r.c!
            let host = SettingsHost(shell: r.shell)
            host.pasteboard = FakePasteboard()
            host.apply(.set(.bool(.candidateVertical, vertical)))
            let base = host.snapshot()
            /// Puts the setting of `c` back.
            func undo(_ c: SettingChange) {
                switch c {
                case .bool(let k, _): host.apply(.set(.bool(k, base.bool(k))))
                case .layout: host.apply(.set(.layout(base.layout)))
                case .rerankLevel: host.apply(.set(.rerankLevel(base.rerankLevel)))
                case .shiftSide: host.apply(.set(.shiftSide(base.shiftSide)))
                case .punctLayout: host.apply(.set(.punctLayout(base.punctLayout)))
                case .shuangpinScheme: host.apply(.set(.shuangpinScheme(base.shuangpinScheme)))
                case .backtickKey: host.apply(.set(.backtickKey(base.backtickKey)))
                case .spaceBehavior: host.apply(.set(.spaceBehavior(base.spaceBehavior)))
                case .selectionKeys: host.apply(.set(.selectionKeys(base.selectionKeys)))
                case .profileMode: host.apply(.set(.profileMode(base.profileMode)))
                case .fuzzy(let bit, _): host.apply(.set(.fuzzy(bit: bit, on: base.fuzzyFlags >> UInt32(bit) & 1 == 1)))
                case .halfPunctBit(let bit, _): host.apply(.set(.halfPunctBit(bit: bit, on: base.halfPunctMask >> UInt32(bit) & 1 == 1)))
                case .glassTint: host.apply(.set(.glassTint(base.glassTint)))
                }
            }
            for command in SettingsProtocolTests.allCommands {
                // A word to take away, so that these two change the list.
                switch command {
                case .removeEnglishKeepLower(let word): host.apply(.addEnglishKeepLower(word))
                case .clearEnglishKeepLower: host.apply(.addEnglishKeepLower("macos"))
                default: break
                }
                c.type(Self.hello)
                r.mark(2)
                XCTAssertEqual(r.thick, "你好", "premise: \(command)")
                host.apply(command)
                if checkTheMark(r, "\(command), vertical \(vertical)") { kept += 1 } else { gone += 1 }
                if case .set(let change) = command { undo(change) }
                host.apply(.clearEnglishKeepLower)
                XCTAssertEqual(host.snapshot(), base, "premise: \(command) is undone")
            }
        }
        XCTAssertGreaterThan(kept, 0)
        XCTAssertGreaterThan(gone, 0)
    }

    /// The items of the menu, of the session that is typed in and of another one, and what else comes from outside the keys.
    func testNothingElseLeavesAMarkOnScreen() {
        let r = Rig(resources, packBuilder: HeldPackBuilder()), c = r.c!, other = Controller(r.shell)
        let model = SettingsModel(shell: r.shell)
        func check(_ what: String, _ act: () -> Void) {
            model.selectLayout(.standard)
            c.session.activate()
            c.type(Self.hello)
            r.mark(2)
            XCTAssertEqual(r.thick, "你好", "premise: \(what)")
            act()
            checkTheMark(r, what)
        }
        for from in [c, other] {
            for item in c.session.menu {
                guard let action = item.action else { continue }
                // Twice, so that every switch is as it was.
                for _ in 0..<2 { check("\(item.title), \(from === c)") { from.session.perform(action) } }
            }
        }
        func shift(_ down: Bool, _ at: TimeInterval) {
            let flags: NSEvent.ModifierFlags = down ? NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.shift.rawValue | 0x2) : []
            c.session.handle(Keys.event(56, flags: flags, type: .flagsChanged, time: at))
        }
        check("a tap of Shift") { shift(true, 0); shift(false, 0.1) }
        XCTAssertTrue(r.shell.engineAscii, "premise: it switched to English")
        shift(true, 0)
        shift(false, 0.1)
        check("Control-Command-G") { c.press(UInt16(kVK_ANSI_G), flags: [.control, .command]) }
        check("secure input") { r.secure = true; c.press(UInt16(kVK_ANSI_C), flags: .command); r.secure = false }
        check("a removal in the settings") {
            model.userWords.open()
            if let row = model.userWords.rows.first { model.userWords.remove(row) }
            model.userWords.close()
        }
        check("the memory given back") { r.shell.trimMemory() }
        check("another app's profile") { r.shell.setProfileMode(.chat); r.shell.setProfileMode(.auto) }
        check("a key the core refuses") { XCTAssertFalse(c.session.send(ShanjieKey(kind: 99, ch: 0, modifiers: 0))) }
        check("a click elsewhere") { c.session.commitComposition() }
        check("another client") { other.session.activate() }
    }

    // MARK: Return

    func testReturnAddsAndSaysWhatCameOfIt() throws {
        let r = Rig(resources), c = r.c!
        c.type(Self.hello)
        r.mark(2)
        r.c.client.line = NSRect(x: 70, y: 300, width: 8, height: 18)
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(r.words, ["你好"])
        XCTAssertEqual([c.client.text, c.client.marked], ["", "你好"], "the text stays")
        XCTAssertEqual(r.hint.onScreen, "已加入自訂詞")
        XCTAssertEqual(r.hint.shown.last?.rect, c.client.line)
        let hides = r.hint.hides
        c.session.handle(Keys.event(56, type: .flagsChanged))  // letting go of Shift is no key
        XCTAssertEqual(r.hint.onScreen, "已加入自訂詞")
        r.mark(2, kVK_RightArrow)
        XCTAssertNil(r.hint.onScreen, "until the next key")
        XCTAssertEqual(r.hint.hides, hides + 1)
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(r.hint.onScreen, "已經是自訂詞")
        r.mark(1)
        XCTAssertTrue(c.press(UInt16(kVK_ANSI_KeypadEnter)))
        XCTAssertEqual(r.hint.onScreen, "只能加入 2 到 8 個中文字")
        XCTAssertEqual(r.words, ["你好"])
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.text, "你好", "and the next one sends")
        XCTAssertNil(r.hint.onScreen)
        XCTAssertEqual(r.hint.hides, hides + 3, "once each")
        c.type("s")
        XCTAssertEqual(r.hint.hides, hides + 3)
    }

    /// 英 or 中 that came after it stays its own time.
    func testTheNextKeyTakesOnlyThatHintAway() {
        let r = Rig(resources), c = r.c!
        c.type(Self.hello)
        r.mark(2)
        c.press(Keys.enter)
        XCTAssertEqual(r.hint.onScreen, "已加入自訂詞")
        for (down, at) in [(true, 0.0), (false, 0.1)] {
            let flags: NSEvent.ModifierFlags = down ? NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.shift.rawValue | 0x2) : []
            c.session.handle(Keys.event(56, flags: flags, type: .flagsChanged, time: at))
        }
        XCTAssertEqual(r.hint.onScreen, "英")
        c.type("a")
        XCTAssertEqual(r.hint.onScreen, "英")
    }

    /// Every result of the core has its text (docs/spec/keys-and-composition.md §4.1.7, the table), and no text has the word.
    func testEveryResultHasItsText() throws {
        XCTAssertEqual(MarkedWord.allCases.map { UInt32($0.rawValue) },
                       [SHANJIE_WORD_ADDED, SHANJIE_WORD_ALREADY, SHANJIE_WORD_INVALID, SHANJIE_WORD_NOT_HERE, SHANJIE_WORD_FAILED, SHANJIE_WORD_FULL,
                        SHANJIE_WORD_UNAVAILABLE])
        XCTAssertNil(MarkedWord(rawValue: 0))
        let spec = try String(contentsOf: TestData.repo.appendingPathComponent("docs/spec/keys-and-composition.md"), encoding: .utf8)
        for w in MarkedWord.allCases {
            let row = spec.split(separator: "\n").first { $0.hasPrefix("| \(w.rawValue) | `") && $0.hasSuffix(" | \(w.hint) |") }
            XCTAssertNotNil(row, "\(w)")
        }
        XCTAssertTrue(spec.contains("「\(Shell.markingHint.replacingOccurrences(of: "Return", with: "Enter"))」（macOS 寫 Return）"))
    }

    /// The results that need a file or an app of their own, from the core to the hint: the text and the file stay as they are.
    func testAWordThatCouldNotBeAdded() throws {
        func rig(_ file: String? = nil, dir: URL? = TestLearning.directory(), bundle: String = "com.apple.TextEdit") throws -> Rig {
            if let file, let dir { try Data(file.utf8).write(to: dir.appendingPathComponent("userwords.tsv")) }
            return Rig(resources, dir: dir, bundle: bundle)
        }
        let header = "#shanjie-userwords v1\n"
        let full = header + (0..<5_000).map { "ㄘˊ ㄧ\t詞\(String(UnicodeScalar(0x4E00 + $0)!))\n" }.joined()
        for (r, text) in [(try rig(bundle: "com.1password.1password"), "這裡不能加入自訂詞"), (try rig(full), "自訂詞已滿，請先移除幾個"),
                          (try rig("#shanjie-userwords v99\n"), "自訂詞現在無法使用"), (try rig(dir: nil), "自訂詞現在無法使用")] {
            let file = r.dir?.appendingPathComponent("userwords.tsv"), before = file.flatMap { try? Data(contentsOf: $0) }
            r.c.type(Self.hello)
            r.mark(2)
            XCTAssertEqual(r.c.panel.hint, "Return：加入自訂詞")
            XCTAssertTrue(r.c.press(Keys.enter))
            XCTAssertEqual(r.hint.onScreen, text)
            XCTAssertEqual([r.c.client.text, r.c.client.marked, r.thick], ["", "你好", ""], text)
            XCTAssertTrue(r.held(), text)
            XCTAssertEqual(file.flatMap { try? Data(contentsOf: $0) }, before, text)
            XCTAssertTrue(r.c.press(Keys.enter))
            XCTAssertEqual(r.c.client.text, "你好", text)
        }
    }

    /// docs/spec/privacy.md §5.1: in a password field nothing is said and nothing is added. The keys do what they do elsewhere.
    func testNothingIsSaidInAPasswordField() {
        let r = Rig(resources), c = r.c!
        c.type(Self.hello)
        r.secure = true
        let hints = r.hint.shown.count
        r.mark(2)
        XCTAssertEqual(r.thick, "你好")
        XCTAssertNil(c.panel.hint)
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertTrue(r.held())
        XCTAssertEqual([c.client.text, r.thick], ["", ""])
        XCTAssertEqual(r.hint.shown.count, hints)
        XCTAssertNil(c.panel.hint)
        XCTAssertEqual(r.words, [])
        c.press(Keys.enter)
        XCTAssertEqual(c.client.text, "你好")
    }

    /// The first press adds; what follows while it is held does nothing, with Shift or without, whatever came of it. A press of its own sends.
    func testAHeldReturnDoesNotSend() {
        for code in [Keys.enter, UInt16(kVK_ANSI_KeypadEnter)] {
            for (n, commitOnly) in [(2, false), (1, false), (2, true)] {
                let r = Rig(resources, commitOnly: commitOnly), c = r.c!
                c.type(Self.hello)
                r.mark(n)
                XCTAssertTrue(c.press(code, flags: .shift))
                let calls = c.client.calls.count, shown = r.hint.onScreen
                XCTAssertNotNil(shown)
                for i in 0..<8 { XCTAssertTrue(r.held(code, flags: i < 4 ? .shift : []), "\(i)") }
                XCTAssertEqual(c.client.calls.count, calls)
                XCTAssertEqual(c.client.marked, "你好")
                XCTAssertEqual(r.hint.onScreen, shown, "the hint stays too")
                XCTAssertEqual(r.words, n == 2 ? ["你好"] : [])
                XCTAssertTrue(c.press(code))
                XCTAssertEqual(c.client.text, "你好")
                XCTAssertFalse(r.held(code), "and that one goes on to the app")
            }
        }
    }

    /// Only the repeats of that press: another key ends it, and a Return held for something else is as ever.
    func testOnlyThatReturnIsTaken() {
        let r = Rig(resources), c = r.c!
        c.type(Self.hello)
        XCTAssertTrue(r.held(), "a repeat with nothing marked sends")
        XCTAssertEqual(c.client.text, "你好")
        c.type(Self.hello)
        r.mark(2)
        c.press(Keys.enter)
        XCTAssertTrue(c.session.handle(Keys.event(UInt16(kVK_RightArrow), repeated: true)), "another key, held")
        XCTAssertEqual(c.client.calls.last, .mark("你好", cursor: 1, underlined: true))
        XCTAssertTrue(r.held())
        XCTAssertEqual(c.client.text, "你好你好")
        // The composition went with a click elsewhere while Return was down: no new line in the other field either.
        c.type(Self.hello)
        r.mark(2)
        c.press(Keys.enter)
        c.session.deactivate()
        let other = Controller(r.shell)
        other.session.activate()
        XCTAssertTrue(other.session.handle(Keys.event(Keys.enter, repeated: true)))
        XCTAssertFalse(other.session.handle(Keys.event(Keys.enter)))
    }

    /// Shift+Return that only confirms (docs/spec/macos-shell.md §9.3) is the core's with a mark.
    func testShiftReturnAddsWhenItOnlyConfirms() {
        let r = Rig(resources, commitOnly: true), c = r.c!
        c.type(Self.hello)
        r.mark(2)
        XCTAssertTrue(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(r.words, ["你好"])
        XCTAssertEqual([c.client.text, c.client.marked], ["", "你好"])
        XCTAssertTrue(c.press(Keys.enter, flags: .shift))
        XCTAssertEqual(c.client.text, "你好")
    }

    /// Return adds what is on screen, so it does not wait for a correction of it (docs/spec/keys-and-composition.md §7.3).
    func testReturnOnAMarkDoesNotWaitForTheCorrection() {
        for mode in [HeldRerankRunner.WaitMode.timeout, .complete] {
            let r = Rig(resources, bundle: RerankTests.chatApp), c = r.c!
            c.client.selectedOverride = NSRange(location: NSNotFound, length: 0)
            r.runner.waitMode = mode
            c.type(RerankRow.standardKeys)
            XCTAssertFalse(r.runner.held.isEmpty, "premise: a job is with the runner")
            r.mark(3)
            XCTAssertEqual(r.thick, "就規定")
            XCTAssertTrue(c.press(Keys.enter))
            XCTAssertEqual(r.runner.waited, 0)
            XCTAssertEqual([c.client.text, c.client.marked], ["", RerankRow.ngram])
            XCTAssertEqual(r.words, ["就規定"])
            r.runner.drain()
            XCTAssertEqual(c.client.marked, RerankRow.ngram, "what was corrected before the mark is not shown")
        }
        // Without a mark it waits.
        let r = Rig(resources, bundle: RerankTests.chatApp), c = r.c!
        c.client.selectedOverride = NSRange(location: NSNotFound, length: 0)
        c.type(RerankRow.standardKeys)
        c.press(Keys.enter)
        XCTAssertEqual(r.runner.waited, 1)
    }

    /// A Shift that was held to mark is no lone tap (docs/spec/keys-and-composition.md §9.1).
    func testMarkingDoesNotSwitchToEnglish() {
        let r = Rig(resources), c = r.c!
        c.type(Self.hello)
        let left = NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.shift.rawValue | 0x2)
        c.session.handle(Keys.event(56, flags: left, type: .flagsChanged, time: 0))
        c.press(UInt16(kVK_LeftArrow), flags: left)
        c.session.handle(Keys.event(56, type: .flagsChanged, time: 0.1))
        XCTAssertFalse(r.shell.engineAscii)
        XCTAssertEqual(r.thick, "好")
        // Nor one pressed while the Return is held.
        c.press(Keys.enter)
        c.session.handle(Keys.event(56, flags: left, type: .flagsChanged, time: 0))
        XCTAssertTrue(r.held(flags: left))
        c.session.handle(Keys.event(56, type: .flagsChanged, time: 0.1))
        XCTAssertFalse(r.shell.engineAscii)
    }

    /// docs/spec/privacy.md §6.2: nothing about it goes to the diagnostics.
    func testTheDiagnosticsHaveNothingOfIt() {
        let r = Rig(resources), c = r.c!
        SettingsModel(shell: r.shell).setDiagLog(true)
        c.type(Self.hello)
        let before = r.shell.diag.export(version: "0").split(separator: "\n").count
        r.mark(2)
        c.press(Keys.enter)
        XCTAssertEqual(r.shell.diag.export(version: "0").split(separator: "\n").count, before)
    }

    // MARK: the setting

    func testItIsOffUntilChosen() {
        let r = Rig(resources, on: nil), c = r.c!
        let model = SettingsModel(shell: r.shell)
        XCTAssertFalse(model.userWordMarking)
        XCTAssertNil(r.store.userWordMarking, "an untouched setting writes nothing")
        func marks() -> Bool {
            c.type(Self.hello)
            r.mark(2)
            XCTAssertEqual([c.client.marked, "\(r.shell.composingCursor)"], ["你好", "0"], "the cursor moves either way")
            let marked = r.thick == "你好"
            XCTAssertEqual(c.panel.hint != nil, marked)
            while !c.client.marked.isEmpty { c.press(Keys.esc) }
            return marked
        }
        XCTAssertFalse(marks())
        model.setUserWordMarking(true)
        XCTAssertEqual(r.store.userWordMarking, true)
        XCTAssertTrue(model.userWordMarking)
        XCTAssertTrue(marks())
        model.setUserWordMarking(false)
        XCTAssertEqual(r.store.userWordMarking, false)
        XCTAssertFalse(marks())
        // Off, Return sends at once and a held one is the app's.
        c.type(Self.hello)
        r.mark(2)
        XCTAssertTrue(c.press(Keys.enter))
        XCTAssertEqual(c.client.text, "你好")
        XCTAssertFalse(r.held())
        XCTAssertEqual(r.words, [])
    }

    /// Removing the call from `Shell.setUp` fails here: at the start and after a pack build in the background.
    func testEveryEngineBuildReceivesIt() {
        let builder = HeldPackBuilder()
        let r = Rig(resources, packBuilder: builder), c = r.c!
        func marks(_ keys: String = UserWordMarkingShellTests.hello) -> Bool {
            c.type(keys)
            c.press(UInt16(kVK_LeftArrow), flags: .shift)
            let marked = r.thick == "好"
            while !c.client.marked.isEmpty { c.press(Keys.esc) }
            return marked
        }
        XCTAssertTrue(marks(), "the first engine")
        let model = SettingsModel(shell: r.shell)
        model.selectLayout(.eten)
        XCTAssertTrue(marks(Layouts.keys("ㄋㄧˇ ㄏㄠˇ", eten: true)), "in the ETen layout")
        model.selectLayout(.flypy)
        model.selectLayout(.standard)
        XCTAssertTrue(marks())
        weak var before = r.shell.engine
        r.shell.setQuotePack(true)
        builder.complete()
        XCTAssertTrue(r.shell.engine !== before, "no swap")
        XCTAssertTrue(marks(), "the engine built in the background")
    }

    /// Double Pinyin and Hanyu Pinyin: greyed, the value kept, and nothing marked.
    func testGreyedInDoublePinyinAndHanyuPinyinWithTheValueKept() {
        let r = Rig(resources), c = r.c!
        let model = SettingsModel(shell: r.shell)
        XCTAssertTrue(model.userWordMarkingEnabled)
        for (layout, keys) in [(InputMode.flypy, "nihk"), (.pinyin, "nihao")] {
            model.selectLayout(layout)
            XCTAssertFalse(model.userWordMarkingEnabled, "\(layout)")
            XCTAssertTrue(model.userWordMarking, "\(layout): the value is kept")
            c.type(keys)
            c.press(UInt16(kVK_LeftArrow), flags: .shift)
            XCTAssertEqual(r.thick, "", "\(layout)")
            XCTAssertNil(c.panel.hint, "\(layout)")
            while !c.client.marked.isEmpty { c.press(Keys.esc) }
        }
        model.selectLayout(.eten)
        XCTAssertTrue(model.userWordMarkingEnabled)
        XCTAssertEqual(r.store.userWordMarking, true)
    }

    /// The menu's 自訂詞… is not 善解設定….
    func testTheMenuHasTheList() {
        let r = Rig(resources, on: nil)
        var opened: [String] = []
        r.shell.onOpenSettings = { opened.append("settings") }
        r.shell.onOpenUserWords = { opened.append("words") }
        let menu = r.c.session.menu
        let at = menu.firstIndex { $0.title == "自訂詞…" }
        XCTAssertEqual(at.map { menu[$0 - 1].title }, "善解設定…")
        XCTAssertEqual(at.map { menu[$0].enabled }, true)
        at.flatMap { menu[$0].action }.map(r.c.session.perform)
        XCTAssertEqual(opened, ["words"])
    }

    // MARK: with nothing marked

    /// Everything the client, the panel and the hint above the line were given, key by key.
    private func transcript(_ r: Rig, _ keys: [(UInt16, NSEvent.ModifierFlags, Bool)]) -> [String] {
        var calls = r.c.client.calls.count, shown = r.hint.shown.count
        return keys.map { code, flags, repeated in
            let handled = r.c.session.handle(Keys.event(code, flags: flags, repeated: repeated))
            defer { calls = r.c.client.calls.count; shown = r.hint.shown.count }
            let p = r.c.panel, client = r.c.client
            return """
                \(code) \(flags.rawValue) \(repeated) \(handled) \(client.calls[calls...]) \(client.underlineRuns) \(client.lineAsks) \(client.caretAsks) \
                \(p.visible) \(p.items) \(p.hint ?? "-") \(p.selected) \(p.first) \(p.hides) \(p.glassTints.count) \(r.hint.shown[shown...].map(\.text)) \
                \(r.hint.hides) \(r.runner.received) \(r.runner.waited)
                """
        }
    }

    /// On or off, nothing is different as long as nothing is marked: every key but Shift with the arrows, Home and End, in every layout; and those
    /// too in the layouts that do not mark. What on changes otherwise is in the tests above, and off was compared with the program before it.
    func testNothingIsDifferentWithNothingMarked() {
        var seed: UInt64 = 0x5EED
        func random(_ n: Int) -> Int {
            seed = seed &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
            return Int((seed >> 33) % UInt64(n))
        }
        let moves = [kVK_LeftArrow, kVK_RightArrow, kVK_Home, kVK_End].map(UInt16.init)
        let others = [kVK_Return, kVK_ANSI_KeypadEnter, kVK_Escape, kVK_Delete, kVK_ForwardDelete, kVK_Space, kVK_Tab, kVK_DownArrow, kVK_UpArrow].map(UInt16.init)
        for layout in InputMode.allCases {
            let zhuyin = layout == .standard || layout == .eten
            let words = zhuyin ? ["ㄋㄧˇ ㄏㄠˇ", "ㄨㄛˇ", "ㄇㄚ˙", "ㄗㄞˋ", "ㄍㄨㄛˋ ㄑㄩˋ"].map { Layouts.keys($0, eten: layout == .eten) } : ["nihk", "wo", "ma", "zd", "go"]
            var keys: [(UInt16, NSEvent.ModifierFlags, Bool)] = []
            while keys.count < 600 {
                switch random(10) {
                case 0..<5: keys += words[random(words.count)].map { (Keys.code(for: $0), [], false) }
                case 5, 6: keys.append((moves[random(4)], zhuyin || random(2) == 0 ? [] : .shift, random(3) == 0))
                case 7: keys.append((Keys.code(for: Array("abc,./12")[random(8)]), random(2) == 0 ? .shift : [], false))
                default: keys.append((others[random(others.count)], random(3) == 0 ? .shift : [], random(3) == 0))
                }
            }
            let off = transcript(Rig(resources, on: nil, layout: layout.rawValue), keys)
            let on = transcript(Rig(resources, on: true, layout: layout.rawValue), keys)
            for (i, (a, b)) in zip(off, on).enumerated() where a != b { return XCTFail("\(layout), key \(i)\n\(a)\n\(b)") }
            XCTAssertTrue(off.contains { $0.contains("insert") } && off.contains { $0.contains("mark") }, "premise: \(layout) types and sends")
        }
    }
}
