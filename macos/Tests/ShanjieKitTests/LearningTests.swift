import AppKit
import CShanjie
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// S4 in the shell (docs/spec/learning.md §13.3, shell parts): left context,
/// privacyGate, menu and the learning directory, through the real C core. Learning directories
/// are temporary.
@MainActor
final class LearningTests: XCTestCase {
    private var resources: URL!

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    /// A gate whose secure-input answer a test can flip mid-composition.
    final class Gate { var secure = false }

    private func makeShell(gate: Gate = Gate(), learning: URL? = nil, dialogs: FakeDialogs = FakeDialogs()) -> Shell {
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { gate.secure },
                          layoutStore: MemoryLayoutStore(), learningDirectory: learning, dialogs: dialogs, demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(), backupFlag: ImmediateBackupFlag())
        XCTAssertNotNil(shell.engine)
        return shell
    }

    // MARK: 6.11 left context (string processing, range, timing)

    func testOnlyTheTrailingHanCharactersAreKept() {
        let c = Controller(makeShell())
        let cases: [(String, String?)] = [
            ("ab\t中", "中"), ("x\r國", "國"), ("\"中\"", nil), ("好😀", nil), ("中👨‍👩‍👧", nil),
            ("我們今天", "今天"), ("第一行\n他", "他"), ("", nil), ("abc", nil),
        ]
        for (before, expected) in cases {
            c.client.before = before
            XCTAssertEqual(c.client.markedRange()?.location, NSNotFound, "no marked text: {NSNotFound, 0}")
            XCTAssertEqual(LeftContext.han(before, truncated: false), expected, "case \(cases.firstIndex { $0.0 == before }!)")
        }
    }

    func testRangeIsAtMost256UnitsBeforeTheInsertion() {
        let c = Controller(makeShell())
        c.client.before = String(repeating: "中", count: 10_000)
        XCTAssertEqual(c.readLeft().text, String(repeating: "中", count: 64))
        XCTAssertEqual(LeftContext.maxUTF16, 256)
        XCTAssertEqual(c.client.requested, [NSRange(location: 10_000 - 256, length: 256)])
        c.client.before = "ab中"
        XCTAssertEqual(c.readLeft().text, "ab中")
        XCTAssertEqual(c.client.requested.last, NSRange(location: 0, length: 3))
        XCTAssertTrue(c.client.requested.allSatisfy { $0.length <= LeftContext.maxUTF16 })
    }

    /// An app that adds an offset to an inner `NSNotFound` (an `NSUInteger` sum in Objective-C) reports a location just above `Int.min`:
    /// no context and no read, and the key still composes.
    func testAnInsertionPointPastNSNotFoundIsNoContext() {
        for insertion in [Int.min, Int.min + 4, Int.min + 255, Int.min + 256, -257, -1, 0] {
            XCTAssertEqual(LeftContext.range(insertion: insertion), NSRange(location: 0, length: 0), "\(insertion)")
        }
        XCTAssertEqual(LeftContext.range(insertion: 1), NSRange(location: 0, length: 1))
        XCTAssertEqual(LeftContext.range(insertion: 256), NSRange(location: 0, length: 256))
        XCTAssertEqual(LeftContext.range(insertion: 257), NSRange(location: 1, length: 256))
        XCTAssertEqual(LeftContext.range(insertion: .max), NSRange(location: .max - 256, length: 256))

        let c = Controller(makeShell())
        c.client.before = "今天"
        c.client.selectedOverride = NSRange(location: Int(bitPattern: UInt(bitPattern: NSNotFound) + 5), length: 0)
        XCTAssertEqual(c.client.selectedRange().location, Int.min + 4)
        c.session.activate()
        c.type("su3")
        XCTAssertFalse(c.client.marked.isEmpty, "the key composes")
        XCTAssertEqual(c.client.requested, [], "nothing read")
    }

    // MARK: docs/spec/semantic-rerank.md §5.1: the raw text of the same line (after the last line break), at most 64 graphemes

    /// What the session passes to the core for `before` (TextEdit, not a terminal).
    private func passer() -> (String) -> String? {
        let c = Controller(makeShell())
        return { before in
            c.client.before = before
            return c.readLeft().text
        }
    }

    func testTheLastLineBreakEndsTheContext() {
        let passed = passer()
        for br in ["\n", "\r\n", "\r", "\u{2028}", "\u{2029}", "\u{0B}", "\u{0C}", "\u{85}"] {
            XCTAssertEqual(passed("第一行，有 English\(br)你好 Joe"), "你好 Joe", "\(br.unicodeScalars.map { $0.value })")
        }
        XCTAssertEqual(passed("中\0文"), "文", "NUL is a break, not deleted")
        XCTAssertEqual(passed("我說：「Joe 😀」，"), "我說：「Joe 😀」，", "punctuation, spaces, English and emoji stay")
        XCTAssertNil(passed("第一行\n"), "nothing after the break")
    }

    func testSixtyFourGraphemesAreKept() {
        let passed = passer()
        XCTAssertEqual(passed(String(repeating: "中", count: 65)), String(repeating: "中", count: 64))
        // A ZWJ sequence, a skin-tone modifier and a combining mark count one grapheme each.
        let wide = "👨‍👩‍👧" + "👍🏽" + "e\u{301}"
        XCTAssertEqual(["👨‍👩‍👧", "👍🏽", "e\u{301}"].map(\.utf16.count), [8, 4, 2], "the units of each (LeftContext.maxUTF16's comment)")
        XCTAssertEqual(passed("x" + wide + String(repeating: "中", count: 61)), wide + String(repeating: "中", count: 61))
        // A 4-byte character right at the 64th grapheme from the end is kept whole; one more and it goes.
        XCTAssertEqual(passed("a𠮷" + String(repeating: "中", count: 63)), "𠮷" + String(repeating: "中", count: 63))
        XCTAssertEqual(passed("𠮷" + String(repeating: "中", count: 64)), String(repeating: "中", count: 64))
    }

    /// A read that starts inside the text drops its first grapheme (it may be cut): 100 four-unit emoji, the last 256 units read.
    func testATruncatedReadDropsItsFirstGrapheme() {
        let c = Controller(makeShell())
        c.client.before = String(repeating: "👍🏽", count: 100)
        let read = c.readLeft()
        XCTAssertEqual(c.client.requested.last, NSRange(location: 400 - 256, length: 256))
        XCTAssertEqual(read.text, String(repeating: "👍🏽", count: 63))
        // Cut inside a surrogate pair: nothing of the half character reaches the core.
        c.client.before = String(repeating: "𠮷", count: 200) + "中"
        XCTAssertEqual(c.readLeft().text, String(repeating: "𠮷", count: 63) + "中")
    }

    /// an app that answers with more than was asked for is cut to the last `maxUTF16` units and treated as truncated.
    func testAnOverlongReplyIsClampedFirst() {
        let c = Controller(makeShell())
        c.client.before = "你好"
        for br in ["\n", "\0"] {
            c.client.replyOverride = String(repeating: "中", count: 1_000) + br + "你好"
            XCTAssertEqual(c.readLeft().text, "你好", "\(br.unicodeScalars.map { $0.value })")
            XCTAssertEqual(LeftContext.han(LeftContext.clamp(c.client.replyOverride!).text, truncated: true), "你好", "the same read's Han tail")
        }
        // The clamped reply counts as truncated: of 100 four-unit emoji the last 256 units hold 64, and the first of them goes.
        c.client.replyOverride = "\n" + String(repeating: "👍🏽", count: 100)
        XCTAssertEqual(c.readLeft().text, String(repeating: "👍🏽", count: 63))
        // 1 MB without a line break: only the last maxUTF16 units are looked at.
        let big = String(repeating: "a", count: 1 << 20)
        XCTAssertLessThanOrEqual(LeftContext.clamp(big).text.utf16.count, LeftContext.maxUTF16)
        XCTAssertTrue(LeftContext.clamp(big).truncated)
        c.client.replyOverride = big
        let start = ContinuousClock.now
        let read = c.readLeft()
        let took = ContinuousClock.now - start
        XCTAssertEqual(read.text, String(repeating: "a", count: 64))
        print("context-return: leftContext() on a 1 MB reply took \(took)")
    }

    /// Without an `activate` the first key reads the bundle ID once, for the gate and the terminal check together, and the next key not at all.
    func testTheFirstKeyReadsTheBundleIDOnceAndTheNextNotAtAll() {
        let c = Controller(makeShell(), bundle: "com.apple.Terminal")
        c.client.before = "$ ls 我們今天"
        let before = c.client.bundleReads
        XCTAssertTrue(c.session.send(ShanjieKey(kind: KeyMap.char, ch: UInt32(Character("g").asciiValue!), modifiers: 0)))
        XCTAssertEqual(c.client.bundleReads - before, 1)
        XCTAssertEqual(c.client.requested.count, 1, "the left context was read")
        XCTAssertTrue(c.session.send(ShanjieKey(kind: KeyMap.char, ch: UInt32(Character("j").asciiValue!), modifiers: 0)))
        XCTAssertEqual(c.client.bundleReads - before, 1)
    }

    /// docs/spec/macos-shell.md §2.2: a nil or empty read is not kept. Learning stays paused and every key asks again until the client answers;
    /// then the gate opens and the asking stops.
    func testAnUnknownAppIsAskedAgainOnEveryKeyUntilItAnswers() {
        for unknown in [nil, ""] as [String?] {
            let c = Controller(makeShell(), bundle: unknown)
            c.client.before = "我們今天"
            c.session.activate()
            for k in "su" {
                let before = c.client.bundleReads
                c.type(String(k))
                XCTAssertEqual(c.client.bundleReads - before, 1, "\(unknown ?? "nil") \(k)")
            }
            XCTAssertEqual(c.client.requested.count, 0, "paused: the left context was not read")
            c.press(Keys.esc)
            c.client.bundle = "com.apple.TextEdit"
            c.type("s")
            XCTAssertEqual(c.client.requested.count, 1, "the gate opened")
            let before = c.client.bundleReads
            c.type("u")
            XCTAssertEqual(c.client.bundleReads - before, 0)
        }
    }

    /// docs/spec/macos-shell.md §2.2: `activate` and the first key after a `deactivate` ask the client again, so an ID is never carried over
    /// from an earlier activation. The second client answers with a denylisted app: the gate must follow it.
    func testTheBundleIDIsReadAgainAfterActivateAndDeactivate() {
        for reactivates in [true, false] {
            let c = Controller(makeShell())
            c.client.before = "我們今天"
            c.session.activate()
            c.type("s")
            XCTAssertEqual(c.client.requested.count, 1, "the control: learning on, the left context was read")
            c.press(Keys.esc)
            if !reactivates { c.session.deactivate() }
            c.client.bundle = "org.keepassxc.keepassxc"
            if reactivates { c.session.activate() }
            c.type("s")
            XCTAssertEqual(c.client.requested.count, 1, "paused for the denylisted app (reactivates: \(reactivates))")
        }
    }

    /// docs/spec/macos-shell.md §2.2: within one activation a client that stops answering keeps the app it named, allowed or denylisted; an
    /// `activate` that reads nil does not.
    func testANilReadWithinOneActivationKeepsTheKnownApp() {
        for (bundle, open) in [("com.apple.TextEdit", true), ("org.keepassxc.keepassxc", false)] {
            let c = Controller(makeShell(), bundle: bundle)
            c.client.before = "我們今天"
            c.session.activate()
            c.client.bundle = nil
            c.type("s")
            XCTAssertEqual(c.client.requested.count, open ? 1 : 0, bundle)
            c.press(Keys.esc)
            c.session.activate()
            c.type("s")
            XCTAssertEqual(c.client.requested.count, open ? 1 : 0, "\(bundle): activated without an answer, paused")
        }
    }

    /// docs/spec/macos-shell.md §2.2: the menu reads the bundle ID itself. When that is not the ID the keys use (the client stopped answering, or
    /// names another app), the next key asks again, so what the menu says about learning is what the keys do.
    func testTheMenuAndTheNextKeyAgreeOnThePause() {
        for (first, then) in [("com.apple.TextEdit", nil), ("com.apple.TextEdit", ""), ("com.apple.TextEdit", "org.keepassxc.keepassxc"),
                              ("org.keepassxc.keepassxc", "com.apple.TextEdit")] as [(String, String?)] {
            let c = Controller(makeShell(), bundle: first)
            c.client.before = "我們今天"
            c.session.activate()
            c.client.bundle = then
            let paused = c.session.menu.contains { $0.title == "學習已暫停（此 App）" }
            XCTAssertEqual(paused, then != "com.apple.TextEdit", "the menu, \(first) then \(then ?? "nil")")
            c.type("s")
            XCTAssertEqual(c.client.requested.isEmpty, paused, "the next key, \(first) then \(then ?? "nil")")
        }
    }

    /// docs/spec/learning.md §3.1: a pick and a `commitComposition` read the bundle ID themselves, and the keys after them follow that read.
    func testAPickAndACommitReadTheBundleIDThemselves() {
        for picks in [true, false] {
            let c = Controller(makeShell())
            c.client.before = "我們今天"
            c.session.activate()
            c.type("su3")
            XCTAssertEqual(c.client.requested.count, 1, "the control: learning on, the left context was read")
            c.client.bundle = "org.keepassxc.keepassxc"
            let before = c.client.bundleReads
            if picks { XCTAssertTrue(c.session.candidateSelected(at: 0)) } else { c.session.commitComposition() }
            XCTAssertEqual(c.client.bundleReads - before, 1, "picks: \(picks)")
            c.press(Keys.enter)
            c.type("s")
            XCTAssertEqual(c.client.requested.count, 1, "paused for the app just read (picks: \(picks))")
        }
    }

    /// docs/spec/macos-shell.md §2.2: a key that takes the composition back from another session asks its client again.
    func testRegainingOwnershipReadsTheBundleIDAgain() {
        let shell = makeShell()
        let a = Controller(shell), b = Controller(shell, bundle: "com.example.B")
        a.client.before = "我們今天"
        a.session.activate()
        b.type("s")
        b.press(Keys.esc)
        a.client.bundle = "org.keepassxc.keepassxc"
        a.type("s")
        XCTAssertEqual(a.client.requested.count, 0, "paused for the app read at the owner change")
    }

    /// Two apps typed into in turn, with no `activate`: each key goes through the gate of its own app.
    func testAnOwnerChangeUsesTheNewClientsApp() {
        let shell = makeShell()
        let text = Controller(shell), denied = Controller(shell, bundle: "org.keepassxc.keepassxc")
        for c in [text, denied] { c.client.before = "我們今天" }
        for _ in 0..<2 {
            text.type("s")
            text.press(Keys.esc)
            denied.type("s")
            denied.press(Keys.esc)
        }
        XCTAssertEqual(text.client.requested.count, 2)
        XCTAssertEqual(denied.client.requested.count, 0)
    }

    func testTerminalAppsGetOnlyTheHanTail() {
        XCTAssertEqual(LeftContext.terminals, [
            "com.apple.Terminal", "com.googlecode.iterm2", "dev.warp.Warp-Stable", "net.kovidgoyal.kitty", "com.github.wez.wezterm",
            "org.alacritty", "co.zeit.hyper", "com.mitchellh.ghostty", "com.stablyai.orca",
        ])
        let shell = makeShell()
        for bundle in LeftContext.terminals {
            let c = Controller(shell, bundle: bundle)
            c.client.before = "$ ls secret.txt 我們今天"
            XCTAssertEqual(c.readLeft().text, "今天", bundle)
            c.client.before = "$ ls secret.txt"
            XCTAssertNil(c.readLeft().text, bundle)
        }
        let c = Controller(shell, bundle: "com.apple.TextEdit")
        c.client.before = "$ ls secret.txt 我們今天"
        XCTAssertEqual(c.readLeft().text, "$ ls secret.txt 我們今天")
    }

    func testNoInsertionPointOrLeftoverMarkedTextMeansNoContext() {
        let c = Controller(makeShell())
        c.client.before = "ab\t中"
        c.client.selectedOverride = NSRange(location: NSNotFound, length: 0)
        XCTAssertNil(c.readLeft().text)
        c.client.selectedOverride = nil
        c.client.markedOverride = NSRange(location: 3, length: 1)
        XCTAssertNil(c.readLeft().text)
        XCTAssertEqual(c.client.requested, [], "nothing read in either case")
    }

    /// A marked range that could not be read may hide marked text: the text before the caret is not asked for, and the key still composes.
    func testAMarkedRangeThatFailsMeansNoContext() {
        let c = Controller(makeShell())
        c.client.before = "今天"
        c.client.markedFails = true
        let left = c.readLeft()
        XCTAssertNil(left.text)
        XCTAssertNil(left.last)
        c.session.activate()
        c.type("su3")
        XCTAssertFalse(c.client.marked.isEmpty, "the key composes")
        XCTAssertEqual(c.client.requested, [], "attributedSubstring was never called")
        c.press(Keys.esc)
        c.client.markedFails = false
        XCTAssertEqual(c.readLeft().text, "今天", "the same client, once it answers")
    }

    /// Clients measured on device (2026-10-06) report no marked text as an empty range at the
    /// insertion point, or as {NSNotFound, NSNotFound}; both still mean no marked text.
    func testEmptyMarkedRangeAnywhereStillReadsTheContext() {
        let c = Controller(makeShell())
        c.client.before = "ab\t中"
        for marked in [NSRange(location: 4, length: 0), NSRange(location: 0, length: 0),
                       NSRange(location: NSNotFound, length: NSNotFound)] {
            c.client.markedOverride = marked
            XCTAssertEqual(c.readLeft().text, "ab\t中", "\(marked)")
        }
    }

    func testReadOncePerCompositionAndNeverDuringIt() {
        let c = Controller(makeShell())
        c.client.before = "今天"
        c.session.activate()
        c.press(Keys.enter)          // pass-through outside a composition: no read
        XCTAssertEqual(c.client.reads, 0)
        c.type("su3cl3 ")            // composition, then the candidate window
        XCTAssertEqual(c.client.requested.count, 1)
        let reads = c.client.reads
        c.type("2")
        c.press(Keys.enter)
        XCTAssertEqual(c.client.reads, reads, "no read during the composition or at its commit")
        c.type("su3")
        XCTAssertEqual(c.client.requested.count, 2, "the next composition reads once")
        c.session.commitComposition()
        XCTAssertEqual(c.client.requested.count, 2)
    }

    func testNoReadWhenGated() {
        let gate = Gate()
        gate.secure = true
        for (shell, bundle) in [(makeShell(gate: gate), "com.apple.TextEdit"),
                                (makeShell(), "com.bitwarden.desktop"),
                                (makeShell(), nil)] as [(Shell, String?)] {
            let c = Controller(shell, bundle: bundle)
            c.client.before = "今天"
            c.session.activate()
            c.type("su3cl3")
            c.press(Keys.enter)
            XCTAssertEqual(c.client.text, "你好", "typing still works")
            XCTAssertEqual(c.client.reads, 0, "a paused gate reads nothing")
        }
    }

    // MARK: 6.12 privacyGate

    func testGatePausesOnSecureInputDenylistAndUnknownApps() {
        let gate = Gate()
        let shell = makeShell(gate: gate)
        XCTAssertNil(shell.learningPause(bundle: "com.apple.TextEdit"))
        XCTAssertNil(shell.learningPause(bundle: "com.apple.Terminal"), "terminals learn (docs/spec/learning.md §3.1)")
        for id in Shell.learningDenylist {
            XCTAssertEqual(shell.learningPause(bundle: id), .app)
        }
        XCTAssertEqual(shell.learningPause(bundle: "com.1password.1password"), .app)
        XCTAssertEqual(shell.learningPause(bundle: nil), .app)
        XCTAssertEqual(shell.learningPause(bundle: ""), .app)
        gate.secure = true
        XCTAssertEqual(shell.learningPause(bundle: "com.apple.TextEdit"), .secureInput)
        XCTAssertEqual(Shell.learningDenylist, [
            "com.1password.1password", "com.agilebits.onepassword7", "com.bitwarden.desktop",
            "org.keepassxc.keepassxc", "com.apple.Passwords", "com.apple.keychainaccess",
        ])
    }

    func testMenuShowsThePauseFirstWithFixedStrings() {
        let gate = Gate()
        let shell = makeShell(gate: gate)
        let text = Controller(shell), denied = Controller(shell, bundle: "org.keepassxc.keepassxc")
        let unknown = Controller(shell, bundle: nil)
        XCTAssertEqual(text.session.menu.first?.title, "標準鍵盤", "nothing paused: no status line")
        XCTAssertFalse(text.session.menu.contains { $0.title.hasPrefix("學習已暫停") })
        XCTAssertEqual(denied.session.menu.first, MenuEntry(title: "學習已暫停（此 App）"))
        XCTAssertEqual(unknown.session.menu.first, MenuEntry(title: "學習已暫停（此 App）"))
        gate.secure = true
        XCTAssertEqual(text.session.menu.first, MenuEntry(title: "學習已暫停（安全輸入）"))
        XCTAssertEqual(denied.session.menu.first?.action, nil, "a status line, not an action")
    }

    // MARK: menu: clear and backup (docs/spec/learning.md §10)

    /// The clear asks in a window; 取消 keeps everything, 清除 clears.
    func testClearAsksInAWindowFirst() throws {
        let dir = TestLearning.directory()
        let dialogs = FakeDialogs()
        let c = Controller(makeShell(learning: dir, dialogs: dialogs))
        XCTAssertEqual(c.session.menu.map(\.title), ["標準鍵盤", "倚天鍵盤", "雙拼", "漢語拼音", "簡體中文輸出", "避免把敏感字詞排在前面", "即時預測", "可省略韻母", "中英混打（實驗）", "語意校正", "這個 App 用聊天設定", "善解設定…", "自訂詞…", "清除選字記憶…", "不要備份選字記憶與自訂詞"])
        XCTAssertEqual(c.session.menu.first { $0.title == "清除選字記憶…" }?.action, .clear)
        c.session.activate()
        try repick(c)
        c.press(Keys.enter)
        XCTAssertFalse(TestLearning.records(in: dir).isEmpty)
        dialogs.answer = false
        c.session.perform(.clear)
        XCTAssertEqual(dialogs.asked, 1)
        XCTAssertFalse(TestLearning.records(in: dir).isEmpty, "取消 cleared the records")
        dialogs.answer = true
        c.session.perform(.clear)
        XCTAssertEqual(dialogs.asked, 2)
        XCTAssertTrue(TestLearning.records(in: dir).isEmpty, "清除 did not clear")
        XCTAssertEqual(dialogs.failures, 0)
        XCTAssertEqual(c.session.menu.map(\.title), ["標準鍵盤", "倚天鍵盤", "雙拼", "漢語拼音", "簡體中文輸出", "避免把敏感字詞排在前面", "即時預測", "可省略韻母", "中英混打（實驗）", "語意校正", "這個 App 用聊天設定", "善解設定…", "自訂詞…", "清除選字記憶…", "不要備份選字記憶與自訂詞"])
    }

    /// The clear window's disclosure (docs/spec/learning.md §11.2): the words learned from character re-picks are named
    /// along with re-picks and prediction picks, the words the user added stay, and so does the Time Machine caveat.
    func testClearMessageNamesNewWords() {
        XCTAssertEqual(DialogText.clearMessage, "會刪除這台電腦上記住的改選、預測列選取，以及從逐字改選學到的新詞，之後要重新學。自訂詞會留著。清除只刪本機檔案；已經進 Time Machine 備份或本機快照的副本不受影響。")
    }

    /// A clear that does not succeed is shown, never passed off as done (here: no engine at all).
    func testFailedClearIsShown() {
        let dialogs = FakeDialogs()
        let shell = Shell(resources: resources.appendingPathComponent("missing"), panel: FakePanel(),
                          isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: TestLearning.directory(), dialogs: dialogs, demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        XCTAssertNil(shell.engine)
        let c = Controller(shell)
        c.session.perform(.clear)
        XCTAssertEqual(dialogs.failures, 1, "the failure window did not open")
    }

    func testBackupIsOnByDefaultAndTheExclusionSurvivesAClear() throws {
        let dir = TestLearning.directory()
        let c = Controller(makeShell(learning: dir))
        let toggle = { c.session.menu.first { $0.title == MenuText.excludeBackup } }
        let excluded = { try dir.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup }
        XCTAssertEqual(toggle()?.checked, false, "backed up by default (docs/spec/learning.md §10.6)")
        XCTAssertEqual(try excluded(), false)
        click(c)
        XCTAssertEqual(try excluded(), true, "set on the directory")
        XCTAssertEqual(toggle()?.checked, true)
        c.session.perform(.clear)
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.path), "the directory stays")
        XCTAssertEqual(try excluded(), true, "a clear keeps the flag")
        click(c)
        // Clearing the flag soon after setting it can reach the file system a few ms after setResourceValues returns
        // (measured: a fresh read right after said true in 12 of 400 runs with no gap, none with 50 ms or more;
        // the slowest clear seen, under load, landed after about 740 ms), so wait for it to land before the two reads.
        let deadline = Date().addingTimeInterval(5)
        while try excluded() != false && Date() < deadline {
            var d = dir
            d.removeAllCachedResourceValues()
            usleep(2_000)
        }
        XCTAssertEqual(try excluded(), false)
        XCTAssertEqual(toggle()?.checked, false)
    }

    /// 不要備份選字記憶與自訂詞, as a menu built now has it.
    private func click(_ c: Controller, line: UInt = #line) {
        guard let action = c.session.menu.first(where: { $0.title == MenuText.excludeBackup })?.action else { return XCTFail("no such item", line: line) }
        c.session.perform(action)
    }

    private func makeShell(flag: BackupFlag, learning: URL) -> Shell {
        Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: learning, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(), backupFlag: flag)
    }

    /// docs/spec/learning.md §11.1: the system can take long to answer, and it asks for the menu whenever an app comes to the front. The menu shows
    /// what is known and does not wait.
    func testTheMenuNeverWaitsForTheBackupFlag() {
        let flag = HeldBackupFlag()
        let shell = makeShell(flag: flag, learning: TestLearning.directory())
        var now: TimeInterval = 100
        shell.uptime = { now }
        let c = Controller(shell)
        let toggle = { c.session.menu.first { $0.title == MenuText.excludeBackup } }
        XCTAssertEqual(flag.asked, 1, "once, when the shell is made")
        for _ in 0..<3 { XCTAssertEqual(toggle()?.checked, false, "no answer yet") }
        XCTAssertEqual(flag.asked, 1)
        flag.answerRead(true)
        XCTAssertEqual(toggle()?.checked, true)
        XCTAssertEqual(flag.asked, 1)
        // Another program may have changed it: a menu a minute later has it read for the next one.
        now += Shell.backupFlagFresh - 1
        _ = toggle()
        XCTAssertEqual(flag.asked, 1)
        now += 1
        XCTAssertEqual(toggle()?.checked, true, "this menu does not wait")
        XCTAssertEqual(flag.asked, 2)
        flag.answerRead(false)
        XCTAssertEqual(toggle()?.checked, false)
        XCTAssertEqual(flag.asked, 2)
    }

    func testTheBackupCheckmarkMovesOnlyWhenTheFlagWasSet() {
        let flag = HeldBackupFlag()
        let c = Controller(makeShell(flag: flag, learning: TestLearning.directory()))
        let toggle = { c.session.menu.first { $0.title == MenuText.excludeBackup } }
        flag.answerRead(false)
        click(c)
        XCTAssertEqual(flag.pendingWrites, [true])
        XCTAssertEqual(toggle()?.checked, false, "not set yet")
        flag.answerWrite(false)
        XCTAssertEqual(toggle()?.checked, false, "a failure leaves it as it was")
        click(c)
        flag.answerWrite(true)
        XCTAssertEqual(toggle()?.checked, true)
        click(c)
        XCTAssertEqual(flag.pendingWrites, [false])
    }

    /// The value can move between the menu and the click, and another session can build a menu meanwhile: the item keeps what it showed.
    func testAClickDoesWhatTheMenuShowed() throws {
        let flag = HeldBackupFlag()
        let shell = makeShell(flag: flag, learning: TestLearning.directory())
        let c = Controller(shell), other = Controller(shell)
        let item = { (c: Controller) in try XCTUnwrap(c.session.menu.first { $0.title == MenuText.excludeBackup }) }
        let early = try item(c)
        XCTAssertFalse(early.checked)
        flag.answerRead(true)
        let late = try item(other)
        XCTAssertTrue(late.checked)
        c.session.perform(try XCTUnwrap(early.action))
        XCTAssertEqual(flag.pendingWrites, [true], "the unchecked item was clicked: do not back up")
        other.session.perform(try XCTUnwrap(late.action))
        XCTAssertEqual(flag.pendingWrites, [true, false])
    }

    /// Right after a change the system can still give the old answer.
    func testAnOldAnswerDoesNotUndoAChange() {
        let flag = HeldBackupFlag()
        let shell = makeShell(flag: flag, learning: TestLearning.directory())
        var now: TimeInterval = 100
        shell.uptime = { now }
        shell.setBackupExcluded(true)
        flag.answerRead(false)  // the question from the start, answered while the change is on its way
        XCTAssertEqual(flag.pendingReads, 0, "not asked while a change is on its way")
        flag.answerWrite(true)
        XCTAssertTrue(shell.backupExcluded)
        now += Shell.backupFlagSettling - 1
        shell.readBackupExcluded()
        XCTAssertEqual(flag.pendingReads, 0, "too soon")
        now += 1
        shell.readBackupExcluded()
        XCTAssertEqual(flag.pendingReads, 1, "another program may have changed it since")
        flag.answerRead(false)
        XCTAssertFalse(shell.backupExcluded)

        let late = HeldBackupFlag()
        let other = makeShell(flag: late, learning: TestLearning.directory())
        other.setBackupExcluded(true)
        late.answerWrite(true)
        late.answerRead(false)  // asked before the change, answered after it
        XCTAssertTrue(other.backupExcluded)
    }

    func testAnUnreadableFlagLeavesWhatWasKnownAndIsAskedAgain() {
        let flag = HeldBackupFlag()
        let shell = makeShell(flag: flag, learning: TestLearning.directory())
        let c = Controller(shell)
        let toggle = { c.session.menu.first { $0.title == MenuText.excludeBackup } }
        flag.answerRead(nil)
        XCTAssertEqual(flag.pendingReads, 0)
        XCTAssertEqual(toggle()?.checked, false)
        XCTAssertEqual(flag.pendingReads, 1, "nothing known yet: the menu has it asked again")
        flag.answerRead(true)
        XCTAssertEqual(toggle()?.checked, true)
        shell.readBackupExcluded()
        flag.answerRead(nil)
        XCTAssertEqual(toggle()?.checked, true, "what was known stays")
        XCTAssertEqual(flag.pendingReads, 0)
    }

    /// An answer dropped because of a change that then failed is asked for again, whichever comes first.
    func testAFailedChangeHasTheFlagReadAgain() {
        for readFirst in [true, false] {
            let flag = HeldBackupFlag()
            let shell = makeShell(flag: flag, learning: TestLearning.directory())
            shell.setBackupExcluded(false)
            if readFirst { flag.answerRead(true); flag.answerWrite(false) } else { flag.answerWrite(false); flag.answerRead(true) }
            XCTAssertFalse(shell.backupExcluded)
            XCTAssertEqual(flag.pendingReads, 1)
            flag.answerRead(true)
            XCTAssertTrue(shell.backupExcluded)
        }
    }

    /// The end of the process waits for a change the user made, not for a read.
    func testTheEndWaitsForAChange() {
        let hold = DispatchSemaphore(value: 0)
        let made = Counted()
        let flag = QueueBackupFlag(read: { _ in _ = hold.wait(timeout: .now() + 20); return false }, write: { _, _ in usleep(50_000); made.add(); return true })
        flag.read(TestLearning.directory()) { _ in }
        flag.write(true, TestLearning.directory()) { _ in }
        let asked = ProcessInfo.processInfo.systemUptime
        flag.finishChanges(limit: 10)
        XCTAssertLessThan(ProcessInfo.processInfo.systemUptime - asked, 9, "it waited for the read")
        XCTAssertEqual(made.count, 1)
        hold.signal()

        let stuck = DispatchSemaphore(value: 0)
        let silent = QueueBackupFlag(read: { _ in nil }, write: { _, _ in _ = stuck.wait(timeout: .now() + 20); return true })
        silent.write(true, TestLearning.directory()) { _ in }
        let start = ProcessInfo.processInfo.systemUptime
        silent.finishChanges(limit: 0.1)
        XCTAssertLessThan(ProcessInfo.processInfo.systemUptime - start, 2, "it waited the default time or longer")
        stuck.signal()
    }

    /// The app's: the caller does not wait, changes keep their order, and the answers come on the main thread.
    func testTheAppsBackupFlagAnswersLaterOnTheMainThread() {
        let dir = TestLearning.directory(), flag = QueueBackupFlag()
        var wrote: Bool?, read: Bool?
        let set = expectation(description: "write"), answered = expectation(description: "read")
        flag.write(false, dir) { _ in XCTAssertNil(wrote, "out of order") }
        flag.write(true, dir) { wrote = $0; set.fulfill() }
        XCTAssertNil(wrote, "answered in the call")
        wait(for: [set], timeout: 30)
        XCTAssertEqual(wrote, true)
        flag.read(dir) { read = $0; answered.fulfill() }
        XCTAssertNil(read, "answered in the call")
        wait(for: [answered], timeout: 30)
        XCTAssertEqual(read, true)
    }

    /// While the system does not answer, the main thread goes on and a change still gets through.
    func testASlowAnswerHoldsUpNothing() {
        let hold = DispatchSemaphore(value: 0)
        let flag = QueueBackupFlag(read: { _ in XCTAssertFalse(Thread.isMainThread); _ = hold.wait(timeout: .now() + 20); return false },
                                   write: { _, _ in XCTAssertFalse(Thread.isMainThread); return true })
        let shell = makeShell(flag: flag, learning: TestLearning.directory())
        let c = Controller(shell)
        let toggle = { c.session.menu.first { $0.title == MenuText.excludeBackup } }
        XCTAssertEqual(toggle()?.checked, false)
        click(c)
        let turned = expectation(description: "the change was answered on a turning main loop")
        shell.onBackupExcluded = { turned.fulfill() }
        wait(for: [turned], timeout: 30)
        XCTAssertEqual(toggle()?.checked, true)
        shell.onBackupExcluded = nil
        hold.signal()
        let late = expectation(description: "the slow answer came")
        flag.read(TestLearning.directory()) { _ in late.fulfill() }
        hold.signal()
        wait(for: [late], timeout: 30)
        XCTAssertEqual(toggle()?.checked, true, "an old answer does not undo the change")
    }

    func testAppLearningDirectoryIsApplicationSupportShanjie() throws {
        // Path arithmetic only: nothing is created or read there.
        let url = try XCTUnwrap(Shell.learningURL())
        XCTAssertTrue(url.path.hasSuffix("/Library/Application Support/shanjie"))
    }

    // MARK: through the learning core

    /// Types ㄋㄧˇ, opens the candidates, picks the second one (a re-pick) and leaves the composition
    /// open; returns the picked word.
    @discardableResult
    private func repick(_ c: Controller) throws -> String {
        c.client.before = "他們"         // a single character learns only after two Han characters (docs/spec/learning.md §5.3)
        c.type("su3 ")
        let second = try XCTUnwrap(c.panel.items.dropFirst().first)
        c.type("2")
        return second
    }

    /// Like `repick`, for a word of two characters (ㄋㄧˇ ㄏㄠˇ): it may learn at sentence start too (under
    /// a "^>..." key), so when a gate test stores nothing the gate is the reason, not the single-character rule (docs/spec/learning.md §5.3).
    @discardableResult
    private func repickTwo(_ c: Controller) throws -> String {
        c.type("su3cl3 ")
        let items = c.panel.items
        let i = try XCTUnwrap(items.indices.dropFirst().first { items[$0].count == 2 })
        // one digit selects within the first page of 9; an off-page candidate must fail loudly
        XCTAssertLessThan(i, 9, "the two-character candidate is not on the first page")
        guard i < 9 else { return items[i] }
        c.type("\(i + 1)")
        return items[i]
    }

    func testRepickThenEnterStoresARecord() throws {
        let dir = TestLearning.directory()
        let c = Controller(makeShell(learning: dir))
        c.session.activate()
        let word = try repick(c)
        c.press(Keys.enter)
        let lines = TestLearning.records(in: dir)
        XCTAssertTrue(lines.contains { $0.split(separator: "\t", omittingEmptySubsequences: false).dropFirst(2).first.map(String.init) == word })
        XCTAssertTrue(lines.allSatisfy { $0.split(separator: "\t", omittingEmptySubsequences: false).count == 5 })
        let attrs = try FileManager.default.attributesOfItem(atPath: dir.appendingPathComponent("learning.tsv").path)
        XCTAssertEqual((attrs[.posixPermissions] as? NSNumber)?.intValue, 0o600)
    }

    /// A mouse pick samples the learning gate before the core call, as a key does: the gate turns on
    /// after the last key and before the click, and the click must still learn nothing.
    func testClickWhilePausedLearnsNothing() throws {
        let dir = TestLearning.directory(), gate = Gate()
        let c = Controller(makeShell(gate: gate, learning: dir))
        c.session.activate()
        c.type("su3 ")
        gate.secure = true
        c.panel.click(1)
        gate.secure = false
        c.press(Keys.enter)
        XCTAssertEqual(TestLearning.records(in: dir), [])
    }

    func testClickWhileEnabledLearns() throws {
        let dir = TestLearning.directory()
        let c = Controller(makeShell(learning: dir))
        c.session.activate()
        // A two-character word: a single character at sentence start learns nothing (docs/spec/learning.md §5.3).
        c.type("su3cl3 ")
        let items = c.panel.items
        let i = try XCTUnwrap(items.indices.dropFirst().first { items[$0].count == 2 })
        c.panel.click(i)
        c.press(Keys.enter)
        XCTAssertTrue(TestLearning.records(in: dir).contains { $0.contains("\t\(items[i])\t") })
    }

    func testGateTurningOnMidCompositionStoresNothing() throws {
        let dir = TestLearning.directory(), gate = Gate()
        let c = Controller(makeShell(gate: gate, learning: dir))
        c.session.activate()
        try repickTwo(c)
        gate.secure = true
        c.press(Keys.enter)
        XCTAssertEqual(TestLearning.records(in: dir), [])
    }

    func testPickWhileGatedThenOpenedStoresNothing() throws {
        let dir = TestLearning.directory(), gate = Gate()
        let c = Controller(makeShell(gate: gate, learning: dir))
        c.session.activate()
        gate.secure = true
        try repickTwo(c)
        gate.secure = false
        c.press(Keys.enter)
        XCTAssertEqual(TestLearning.records(in: dir), [])
    }

    /// Control for the two tests above: the same two-character pick, ungated, is stored.
    func testTwoCharacterRepickUngatedStoresARecord() throws {
        let dir = TestLearning.directory()
        let c = Controller(makeShell(learning: dir))
        c.session.activate()
        let word = try repickTwo(c)
        c.press(Keys.enter)
        XCTAssertTrue(TestLearning.records(in: dir).contains { $0.contains("\t\(word)\t") })
    }

    /// XCTest part: secure input on mid-composition, then each reset path.
    func testResetPathsWithSecureInputStoreNothing() throws {
        for path in ["commitComposition", "deactivate", "claim"] {
            let dir = TestLearning.directory(), gate = Gate()
            let shell = makeShell(gate: gate, learning: dir)
            let c = Controller(shell)
            c.session.activate()
            try repick(c)
            gate.secure = true
            switch path {
            case "commitComposition": c.session.commitComposition()
            case "deactivate": c.session.deactivate()
            default: Controller(shell).type("su3")
            }
            XCTAssertEqual(TestLearning.records(in: dir), [], path)
        }
    }

    func testLayoutSwitchReenablesLearning() throws {
        let dir = TestLearning.directory()
        let c = Controller(makeShell(learning: dir))
        c.session.activate()
        c.session.selectLayout(.eten)    // learning goes on after a layout change
        c.client.before = "他們"         // a single character learns only after two Han characters (docs/spec/learning.md §5.3)
        c.type("ne3 ")                   // ㄋㄧˇ on ETen, then the candidates
        let second = try XCTUnwrap(c.panel.items.dropFirst().first)
        c.type("2")
        c.press(Keys.enter)
        XCTAssertTrue(TestLearning.records(in: dir).contains { $0.contains("\t\(second)\t") })
    }

    func testClearRemovesFilesKeepsDirectoryAndFlag() throws {
        let dir = TestLearning.directory()
        let c = Controller(makeShell(learning: dir))
        c.session.activate()
        try repick(c)
        c.press(Keys.enter)
        XCTAssertFalse(TestLearning.records(in: dir).isEmpty)
        click(c)
        c.session.perform(.clear)
        let left = try FileManager.default.contentsOfDirectory(atPath: dir.path)
        XCTAssertEqual(left, [])
        XCTAssertEqual(try dir.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup, true)
    }

    // MARK: the words the user added (docs/spec/user-words.md §5)

    /// What the keys of a word only the user has give.
    private func typedUserWord(_ c: Controller, _ keys: String = "m,4vup ") -> String? {
        c.session.activate()
        c.type(keys)
        let shown = c.client.marked
        c.press(Keys.esc)
        return shown
    }

    /// Both files are opened, on the first engine and on the next; a layout switch keeps the words. A clear of what was learned leaves the words.
    func testUserWordsAreOpenedBesideLearning() throws {
        let dir = TestLearning.directory()
        let file = dir.appendingPathComponent("userwords.tsv")
        try Data("#shanjie-userwords v1\nㄩㄝˋ ㄒㄧㄣ\t閱心\n".utf8).write(to: file)
        let shell = makeShell(learning: dir)
        let c = Controller(shell)
        XCTAssertEqual(typedUserWord(c), "閱心")
        weak var before = shell.engine
        c.session.selectLayout(.eten)
        XCTAssertTrue(shell.engine === before, "premise: switched in place")
        XCTAssertEqual(typedUserWord(c, "uw4ce9 "), "閱心")
        shell.setQuotePack(true)
        XCTAssertTrue(shell.engine !== before, "premise: another engine")
        XCTAssertEqual(typedUserWord(c, "uw4ce9 "), "閱心")
        c.session.perform(.clear)
        XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))
        XCTAssertEqual(typedUserWord(c, "uw4ce9 "), "閱心")
    }

    /// Learning that cannot be opened (a broken file that cannot be set aside) does not keep the words from being used.
    func testUserWordsAreUsedWithoutLearning() throws {
        let dir = TestLearning.directory()
        try Data("#shanjie-userwords v1\nㄩㄝˋ ㄒㄧㄣ\t閱心\n".utf8).write(to: dir.appendingPathComponent("userwords.tsv"))
        try Data("broken\n".utf8).write(to: dir.appendingPathComponent("learning.tsv"))
        try FileManager.default.createDirectory(at: dir.appendingPathComponent("learning.tsv.corrupt"), withIntermediateDirectories: false)
        let c = Controller(makeShell(learning: dir))
        XCTAssertTrue(c.session.menu.contains(MenuEntry(title: "選字記憶無法存檔")), "premise")
        XCTAssertEqual(typedUserWord(c), "閱心")
    }

    /// And the other way round.
    func testLearningIsUsedWithoutUserWords() throws {
        let dir = TestLearning.directory()
        try Data("#shanjie-userwords v99\n".utf8).write(to: dir.appendingPathComponent("userwords.tsv"))
        let c = Controller(makeShell(learning: dir))
        XCTAssertFalse(c.session.menu.contains(MenuEntry(title: "選字記憶無法存檔")))
        c.session.activate()
        try repick(c)
        c.press(Keys.enter)
        XCTAssertFalse(TestLearning.records(in: dir).isEmpty)
    }

    /// Code 3 from the core (a file that cannot be deleted) opens the failure window.
    func testCoreClearFailureIsShown() throws {
        let dir = TestLearning.directory()
        let dialogs = FakeDialogs()
        let c = Controller(makeShell(learning: dir, dialogs: dialogs))
        let blocker = dir.appendingPathComponent("learning.tsv", isDirectory: true)
        try FileManager.default.createDirectory(at: blocker, withIntermediateDirectories: false)
        try Data("x".utf8).write(to: blocker.appendingPathComponent("x"))
        c.session.perform(.clear)
        XCTAssertEqual(dialogs.failures, 1, "the failure window did not open")
    }

    /// A failed write (read-only directory) shows the fixed status line.
    func testFailedWriteIsShown() throws {
        let dir = TestLearning.directory()
        let c = Controller(makeShell(learning: dir))
        c.session.activate()
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: dir.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: dir.path) }
        try repick(c)
        c.press(Keys.enter)
        XCTAssertTrue(c.session.menu.contains(MenuEntry(title: "選字記憶無法存檔")))
    }
}
