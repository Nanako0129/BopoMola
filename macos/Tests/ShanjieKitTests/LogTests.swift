import AppKit
import CShanjie
import Foundation
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// Acceptance 5 (R2, docs/spec/macos-shell.md §6.1): drive every shell path that handles
/// input, an app's bundle ID or the data path while `log stream --level debug` captures this
/// whole process, and require that none of it shows up.
@MainActor
final class LogTests: XCTestCase {
    /// While stdout/stderr are captured, an XCTest issue (from this test or any helper, such as
    /// FakeClient's replacement-range check) would print its message, typed text included, into the
    /// capture. Issues are held during the capture and recorded once it has ended. XCTest may record
    /// from any thread, so the override is nonisolated and the holder is lock-protected.
    private let issueLock = NSLock()
    nonisolated(unsafe) private var heldIssues: [XCTIssue]?

    nonisolated override func record(_ issue: XCTIssue) {
        issueLock.lock()
        if heldIssues != nil {
            heldIssues!.append(issue)
            issueLock.unlock()
            return
        }
        issueLock.unlock()
        super.record(issue)
    }

    private func holdIssues() {
        issueLock.lock(); heldIssues = []; issueLock.unlock()
    }

    private func releaseIssues() {
        issueLock.lock()
        let held = heldIssues ?? []
        heldIssues = nil
        issueLock.unlock()
        held.forEach { super.record($0) }
    }

    /// Han text before the insertion point (docs/spec/learning.md §2); its last two characters reach the core.
    static let contextMarker = "鑑識前文"
    /// An English word in the left context (docs/spec/semantic-rerank.md §10): the shell passes the raw text now.
    static let englishMarker = "Quixotry"
    /// Two Han characters side by side in a long left context: a pair the core keeps for the context recurrence term (docs/spec/decoder.md §4.6).
    static let pairMarker = "鑫犇"

    func testShellLogsNothingButStaticTextAndCodes() throws {
        let nonce = UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
        let start = "shanjie-logtest-start-\(nonce)"
        let end = "shanjie-logtest-end-\(nonce)"
        let bundleMarker = "com.marker.\(nonce)"
        let pathMarker = "pathmarker-\(nonce)"
        // docs/spec/semantic-rerank.md §10: an ASCII random marker, a space, an English word and Han characters, longer than two Han
        // characters, so the whole raw text goes from the shell to the core.
        let asciiMarker = "ctx\(nonce)"
        let leftText = "\(asciiMarker) \(Self.englishMarker)\(Self.contextMarker)"
        // The context recurrence term (docs/spec/decoder.md §4.6): 64 characters, all of which reach the core, with an ASCII
        // marker and the Han pair marker.
        let recurAscii = "recur\(nonce.prefix(12))"
        let (recurHead, recurTail) = ("\(recurAscii) ", "\(Self.pairMarker)。")
        let recurLeft = recurHead + String(String(repeating: "今天的天氣很好", count: 10).prefix(64 - recurHead.count - recurTail.count)) + recurTail
        XCTAssertEqual(recurLeft.count, 64)

        // Everything this process logs, through any API or subsystem (NSLog, another Logger, ...);
        // the subsystem is used only for the `<private>` assertion below.
        let capture = try LogCapture(predicate: "processIdentifier == \(getpid())")
        defer { capture.stop() }

        // Start marker: the shell's own Logger and subsystem at debug, the lowest level there is
        // (the shell uses debug and error). Nothing negative happens until it is seen, unless
        // `/usr/bin/log stream` explicitly exited non-zero because this runner is non-admin
        // (`com.apple.logd.admin`), in which case stdout/stderr leak checks still run in full
        // before throwing XCTSkip for the unified log assertions.
        let started = capture.wait(for: start, timeout: 10) {
            Log.shell.debug("\(start, privacy: .public)")
        }
        let logStreamDeniedNonAdmin = !started && capture.isNonAdminDenied
        guard started || logStreamDeniedNonAdmin else {
            return XCTFail("log stream never delivered the start marker within 10 s: the capture is not connected")
        }

        // Negative actions, with this process's stdout and stderr captured too: in a process that
        // has a stderr (a test runner, unlike the launchd-started input method), NSLog and print
        // write there instead of to the unified log, so the log stream alone would miss them.
        // Issues raised while stdout/stderr are captured are held (record(_:) above) so their
        // messages cannot carry typed text into the capture; they are recorded right after it.
        let resources = try XCTUnwrap(TestData.resources())
        holdIssues()
        let std = StdCapture()
        defer { _ = std.finish(); releaseIssues() }  // an early exit must neither leave the pipe nor lose held issues
        let stdProbe = "shanjie-std-probe-\(nonce)"
        FileHandle.standardError.write(Data("\(stdProbe)\n".utf8))
        // S4: a marked learning directory and a marked left context.
        let learning = FileManager.default.temporaryDirectory
            .appendingPathComponent("shanjie-tests-\(pathMarker)", isDirectory: true)
        try? FileManager.default.createDirectory(at: learning, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: learning) }
        let runner = HeldRerankRunner()
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(),
                          learningDirectory: learning, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(true), rerankRunner: runner, profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(), backupFlag: ImmediateBackupFlag())
        let c = Controller(shell, bundle: bundleMarker)
        c.client.before = leftText
        c.session.activate()                            // profile from a marked bundle ID
        c.type(Row131.standardKeys)
        c.press(Keys.enter)                             // commits the marker sentence
        XCTAssertEqual(c.client.text, Row131.formal, "the typing path did not commit row 131")
        // s7c2b: the async rerank path (rerankFinished -> applyRerankJob -> apply) with the job's candidate text, in a chat app
        // and without left context, where the small model changes the sentence.
        let chat = Controller(shell, bundle: RerankTests.chatApp)
        chat.client.selectedOverride = NSRange(location: NSNotFound, length: 0)
        chat.session.activate()
        chat.type(RerankRow.standardKeys)
        runner.drain()
        XCTAssertEqual(chat.client.marked, RerankRow.reranked, "the rerank result was not applied")
        chat.press(Keys.esc)
        // The same round with the marked left context (docs/spec/semantic-rerank.md §10): a job is made and run with it.
        let jobs = runner.received
        let chatContext = Controller(shell, bundle: RerankTests.chatApp)
        chatContext.client.before = leftText
        chatContext.session.activate()
        chatContext.type(RerankRow.standardKeys)
        runner.drain()
        XCTAssertGreaterThan(runner.received, jobs, "no rerank job ran with the left context")
        chatContext.press(Keys.esc)
        // The same round with the 64-character left text.
        let recurContext = Controller(shell, bundle: RerankTests.chatApp)
        recurContext.client.before = recurLeft
        recurContext.session.activate()
        recurContext.type(RerankRow.standardKeys)
        runner.drain()
        recurContext.press(Keys.esc)
        c.session.activate()
        c.type("su3 ")
        let first = c.panel.items.first                 // optional, not XCTUnwrap: no throw while captured
        XCTAssertNotNil(first, "no candidate was shown for the mouse-selection path")
        if first != nil { c.panel.click(0) }   // mouse selection
        XCTAssertFalse(c.session.send(ShanjieKey(kind: 99, ch: 0, modifiers: 0)), "the non-zero return code path was not taken")  // non-zero code
        c.type("su3cl3")
        c.session.deactivate()                          // commits 你好
        XCTAssertTrue(c.client.text.hasSuffix("你好"), "deactivate did not commit the composition")
        c.session.activate()
        // docs/spec/keys-and-composition.md §4.1.7: a word marked and added, and one that is not (Return at once again sends the text).
        SettingsModel(shell: shell).setUserWordMarking(true)
        for left in [2, 1] {
            c.type("su3cl3")
            for _ in 0..<left { c.press(123, flags: .shift) }
            XCTAssertEqual(c.panel.hint, Shell.markingHint, "nothing was marked")
            c.press(Keys.enter)
            c.press(Keys.enter)
        }
        let added = try? String(contentsOf: learning.appendingPathComponent("userwords.tsv"), encoding: .utf8)
        XCTAssertEqual(added?.contains("\t你好\n"), true, "the word was not added")
        XCTAssertTrue(c.client.text.hasSuffix("你好你好你好"), "Return after a marked word did not send the text")
        c.type("su3")
        runner.drain()
        c.session.selectLayout(.eten) // commits and switches the engine
        for action: MenuEntry.Action in [.clear, .excludeBackup(true), .excludeBackup(false)] {
            c.session.perform(action)                   // S4 menu: clear, backup exclusion
        }
        // docs/spec/macos-shell.md §5.5: the per-app switch twice (stored, then removed as equal to the built-in rule), once more
        // so the window has the marked app to remove, then the window's mode picker and remove button.
        for _ in 0..<3 { c.session.perform(.toggleAppChat) }
        let settings = SettingsModel(shell: shell)
        XCTAssertEqual(settings.appProfiles.map(\.bundle), [bundleMarker], "the menu switch did not store the marked app")
        settings.setProfileMode(.chat)
        settings.setProfileMode(.auto)
        settings.removeAppProfile(bundleMarker)
        XCTAssertTrue(settings.appProfiles.isEmpty, "the settings window did not remove the marked app")
        XCTAssertGreaterThan(c.client.reads, 0, "the left-context read did not run")
        let broken = FileManager.default.temporaryDirectory.appendingPathComponent(pathMarker, isDirectory: true)
        let failed = Shell(resources: broken, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())  // engine_new fails on a marked path
        XCTAssertNil(failed.engine, "the marked data path did not fail engine creation")
        // s3e: no punctuation table at a marked path -> the fixed fallback line (the path never logged).
        _ = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(),
                  punctuationTable: broken.appendingPathComponent("punct.plist"), spacingStore: MemorySpacingStore())
        // docs/spec/english-mixed.md §4.9, docs/spec/privacy.md §6.3: 保留小寫清單 with marked words: stored ones, one of them beside values that are not
        // words, then added, refused, taken away and all cleared in the window, with one typed. The pipe further down carries one more.
        let letters = String(nonce.lowercased().unicodeScalars.compactMap { s in
            ("a"..."z").contains(s) ? Character(s) : ("0"..."9").contains(s) ? Character(UnicodeScalar(s.value - 0x30 + 0x67)!) : nil
        }.prefix(20))
        let keepStored = "kst" + letters, keepBad = "kbad" + letters, keepAdded = "kadd" + letters, keepPiped = "kpip" + letters
        let keepStore = MemoryEnglishStore(keepLower: ["\(keepBad) 1", keepStored, 7, ["\(keepBad)": 1]] as [Any])
        let keepShell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: keepStore, acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore())
        let keepModel = SettingsModel(shell: keepShell)
        XCTAssertEqual(keepModel.englishKeepLower.count, 1, "the stored word was not read")
        let keepClient = Controller(keepShell, bundle: bundleMarker)
        keepClient.session.activate()
        XCTAssertNil(keepModel.addEnglishKeepLower(keepAdded.uppercased()))
        XCTAssertNotNil(keepModel.addEnglishKeepLower(keepAdded))
        XCTAssertNotNil(keepModel.addEnglishKeepLower(keepBad + " 1"))
        XCTAssertNil(try? SettingsCommand.decode(Data("{\"t\":\"addEnglishKeepLower\",\"word\":\"\(keepBad) 1\"}".utf8)))
        keepClient.type("k", flags: .shift)
        keepClient.type(String(keepAdded.dropFirst()))
        keepClient.press(Keys.enter)
        keepClient.session.perform(.toggleAcgPack)      // a new engine gets the list again
        XCTAssertEqual(keepModel.englishKeepLower.count, 2, "the word was not added")
        keepModel.setEnglishOfficialCase(false)
        keepModel.removeEnglishKeepLower(keepStored)
        XCTAssertEqual(keepModel.englishKeepLower.count, 1, "the word was not taken away")
        keepModel.clearEnglishKeepLower()
        XCTAssertTrue(keepModel.englishKeepLower.isEmpty && keepStore.englishKeepLower == nil, "the list was not cleared")
        // docs/spec/macos-shell.md §13.4: the diagnostic log with a marked bundle ID: activate, a Shift tap, a copy through a fake
        // pasteboard (never the real one).
        // The words the user added, for the settings window's commands below (docs/spec/user-words.md §5).
        let userWord = "驫鱻靐龘", userReading = "ㄅㄧㄠ ㄒㄧㄢ ㄅㄧㄥˋ ㄉㄚˊ"
        let wordsDir = learning.appendingPathComponent("words", isDirectory: true)
        try? FileManager.default.createDirectory(at: wordsDir, withIntermediateDirectories: true)
        try? Data("#shanjie-userwords v1\n\(userReading)\t\(userWord)\n".utf8).write(to: wordsDir.appendingPathComponent("userwords.tsv"))
        let diagShell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: wordsDir, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(),
                              shiftToggleStore: MemoryShiftToggleStore(true))
        diagShell.mouseAgo = { 1000 }
        var diagUptime: TimeInterval = 0
        diagShell.uptime = { diagUptime }
        let diagClient = Controller(diagShell, bundle: bundleMarker)
        diagClient.session.activate()
        for (down, at) in [(true, 50.0), (false, 50.1)] {
            diagUptime = at
            let flags: NSEvent.ModifierFlags = down ? NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.shift.rawValue | 0x2) : []
            diagClient.session.handle(Keys.event(56, flags: flags, type: .flagsChanged, time: at))
        }
        let diagModel = SettingsModel(shell: diagShell)
        diagModel.openDiagPreview()
        let diagText = diagModel.diagPreview ?? ""
        let pasteboard = FakePasteboard()
        diagModel.copyDiagPreview(to: pasteboard)
        let diagEvents = diagText.split(separator: "\n").dropFirst().map { String($0.drop(while: { $0 != " " }).dropFirst()) }
        XCTAssertTrue(diagEvents.contains("shift left toggled") && diagText.contains(bundleMarker), "the diagnostic log did not record the tap")
        // docs/spec/macos-shell.md §9.3, docs/spec/privacy.md §3: the Double Pinyin scheme import with a marked directory, marked file names and
        // marked bytes: a valid import, an invalid one, a missing file, switches, a tampered stored file (live and at start-up), the reset.
        let schemeMarker = "schememarker\(nonce)"
        let schemeDir = learning.appendingPathComponent("schemes-\(pathMarker)", isDirectory: true)
        let schemeFiles = DiskShuangpinFileStore(directory: schemeDir)
        let schemeStore = MemoryShuangpinStore()
        func schemeShell() -> Shell {
            Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore("flypy"), learningDirectory: nil, dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(), abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(overwrite: true), acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(), candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(), rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(), spacingStore: MemorySpacingStore(),
                  shuangpinStore: schemeStore, shuangpinFileStore: schemeFiles)
        }
        let schemeModel = SettingsModel(shell: schemeShell())
        let goodScheme = "good-\(nonce).ini", badScheme = "bad-\(nonce).json", missingScheme = "missing-\(nonce).yaml"
        try? Data("# \(schemeMarker)\n\(ShuangpinTests.xiaoheINI)".utf8).write(to: learning.appendingPathComponent(goodScheme))
        try? Data("{\"\(schemeMarker)\":1}".utf8).write(to: learning.appendingPathComponent(badScheme))
        var schemeResults: [Bool] = []
        for name in [goodScheme, badScheme, missingScheme] {
            schemeModel.importShuangpinCustom(from: learning.appendingPathComponent(name)) { schemeResults.append($0) }
            _ = spin(timeout: 10) { !schemeModel.shuangpinImportBusy }
        }
        XCTAssertEqual(schemeResults, [true, false, false], "the scheme imports did not run as planned")
        XCTAssertEqual(schemeModel.shuangpinCustomName, goodScheme)
        schemeModel.selectShuangpinScheme(.gb)
        schemeModel.selectShuangpinScheme(.custom)
        try? Data("[\(schemeMarker)]\n".utf8).write(to: schemeDir.appendingPathComponent(DiskShuangpinFileStore.fileName))
        schemeModel.selectShuangpinScheme(.microsoft)
        schemeModel.selectShuangpinScheme(.custom)               // the tampered file, live: refused, back to Microsoft
        XCTAssertEqual(schemeModel.shuangpinScheme, .microsoft, "the tampered scheme file was used")
        schemeStore.shuangpinScheme = ShuangpinScheme.custom.rawValue
        XCTAssertEqual(schemeShell().shuangpinScheme, .microsoft, "the tampered scheme file was used at start-up")
        schemeModel.resetShuangpinScheme()
        XCTAssertFalse(FileManager.default.fileExists(atPath: schemeDir.appendingPathComponent(DiskShuangpinFileStore.fileName).path))
        // SETTINGS-PROC-1 §1.2, docs/spec/macos-shell.md §9.4: the pipe to the settings program, with marked lines both ways: a
        // command naming the marked app, a diagnostics preview carrying the marked bundle out, the user's words listed, removed and cleared,
        // then a malformed line carrying a marker, which closes the connection. Nothing of it is logged.
        let pipeMarker = "pipemarker\(nonce)"
        var toChild: [Int32] = [-1, -1], fromChild: [Int32] = [-1, -1]
        XCTAssertEqual(Darwin.pipe(&toChild), 0)
        XCTAssertEqual(Darwin.pipe(&fromChild), 0)
        let host = SettingsHost(shell: diagShell)
        let pipeEnd = SettingsPipe(pid: getpid(), toChild: toChild[1], fromChild: fromChild[0], stallLimit: 5)
        pipeEnd.reaped = true  // getpid() is never signalled
        pipeEnd.onHello = { v, b in v == SettingsWire.protocolVersion && b == "dev" }
        pipeEnd.onCommands = { $0.forEach(host.apply) }
        // A marked file of words: one row to add, one that is not a word.
        let importFile = learning.appendingPathComponent("import-\(pathMarker).csv")
        try? Data("\(userReading),\(userWord)\n\(pipeMarker),\(userWord)\n".utf8).write(to: importFile)
        host.onUserWordsImportRequest = { host.readUserWordsImport(from: importFile); return true }
        var wordsOut: [UserWordsPage] = [], imports: [UserWordsImportResult] = [], inspected: [InspectResult] = []
        host.onEvent = {
            if case .userWords(_, _, let page) = $0 { wordsOut.append(page) }
            if case .userWordsImportResult(_, let r) = $0 { imports.append(r) }
            if case .inspectResult(_, let r) = $0 { inspected.append(r) }
            pipeEnd.send($0)
        }
        let wordsVersion = diagShell.userWordsInfo.version
        var pipeClosed = false
        pipeEnd.onClosed = { pipeClosed = true }
        let childIn = toChild[0]
        let drained = DispatchSemaphore(value: 0)
        DispatchQueue.global().async {  // the "settings program" reads everything until EOF
            var b = [UInt8](repeating: 0, count: 16 * 1024)
            while read(childIn, &b, b.count) > 0 {}
            drained.signal()
        }
        pipeEnd.start()
        pipeEnd.send(.hello(protocolVersion: SettingsWire.protocolVersion, build: "dev"))
        // An event too long for the line is left out with one fixed line in the log, and nothing of the event.
        pipeEnd.onHandshake = {
            host.sendAll()
            pipeEnd.send(.diagPreview(id: 1, text: String(repeating: pipeMarker, count: SettingsWire.maxLineToSettings / pipeMarker.utf8.count + 1)))
        }
        for line in [SettingsCommand.hello(protocolVersion: SettingsWire.protocolVersion, build: "dev").encoded(),
                     SettingsCommand.removeAppProfile(bundleMarker).encoded(), SettingsCommand.diagPreview.encoded(),
                     SettingsCommand.listUserWords(id: 1, offset: 0).encoded(), SettingsCommand.removeUserWord(id: 2, version: wordsVersion, index: 0).encoded(),
                     SettingsCommand.listUserWords(id: 3, offset: 0).encoded(), SettingsCommand.discardUnreadable(id: 4, version: UserWordsVersion(0), what: .lines).encoded(),
                     SettingsCommand.clearUserWords(id: 5).encoded()] {
            feed(line)
            _ = spin(timeout: 0.2)
        }
        func feed(_ line: Data) {
            var l = line
            l.append(0x0A)
            _ = l.withUnsafeBytes { write(fromChild[1], $0.baseAddress, $0.count) }
        }
        // The same word added, asked about, taken away, and added again from the file; then a query that is nothing but a marker.
        feed(SettingsCommand.addUserWord(id: 6, reading: userReading, word: userWord).encoded())
        feed(SettingsCommand.addUserWord(id: 7, reading: pipeMarker, word: userWord).encoded())
        feed(SettingsCommand.inspectReading(id: 8, query: userWord, left: "驫").encoded())
        feed(SettingsCommand.inspectReading(id: 9, query: pipeMarker, left: pipeMarker).encoded())
        feed(SettingsCommand.clearUserWords(id: 10).encoded())
        feed(SettingsCommand.pickUserWordsImport(id: 11).encoded())
        XCTAssertTrue(spin(timeout: 5) { imports.count == 3 }, "the file was not read")
        let preview = imports.last?.token ?? UserWordsImportToken(0)
        feed(SettingsCommand.previewUserWordsImport(id: 12, token: preview, format: .csv, columns: .readingFirst).encoded())
        XCTAssertTrue(spin(timeout: 5) { imports.count == 4 }, "no second preview")
        feed(SettingsCommand.commitUserWordsImport(id: 13, token: imports.last?.token ?? UserWordsImportToken(0)).encoded())
        XCTAssertTrue(spin(timeout: 5) { imports.count == 5 }, "nothing was added")
        feed(SettingsCommand.cancelUserWordsImport.encoded())
        XCTAssertEqual(imports.map(\.applied), [true, false, false, false, true])
        XCTAssertEqual(imports.map { $0.errors.map(\.line) }, [[], [1], [2], [2], [2]])
        XCTAssertEqual(inspected.map { $0.groups.first?.candidates.first?.source }, [.userWord, nil])
        feed(SettingsCommand.addEnglishKeepLower(keepPiped).encoded())
        XCTAssertTrue(spin(timeout: 5) { diagShell.englishKeepLower == [keepPiped] }, "the word did not come through the pipe")
        diagModel.openDiagPreview()
        for word in [keepStored, keepBad, keepAdded, keepPiped] {
            XCTAssertFalse((diagModel.diagPreview ?? word).lowercased().contains(word), "a word of the list reached the diagnostics")
        }
        feed(SettingsCommand.removeEnglishKeepLower(keepPiped).encoded())
        XCTAssertTrue(spin(timeout: 5) { diagShell.englishKeepLower.isEmpty }, "the word was not taken away through the pipe")
        feed(Data("{\"t\":\"\(pipeMarker)\"}".utf8))
        XCTAssertTrue(spin(timeout: 5) { pipeClosed }, "the malformed line did not close the pipe")
        XCTAssertEqual(wordsOut.map { $0.words.map(\.word) }, [[userWord], []], "the user's word did not go out, or was not removed")
        Darwin.close(fromChild[1])
        XCTAssertEqual(drained.wait(timeout: .now() + 5), .success, "the input method's end was not closed")
        Darwin.close(childIn)

        let stdText = std.finish()
        releaseIssues()
        XCTAssertTrue(stdText.contains(stdProbe), "the stdout/stderr capture is not connected")
        XCTAssertTrue(std.complete, "the stdout/stderr capture did not reach end-of-file: it may be incomplete")

        let negatives = [
            Row131.formal, Row131.chat, "你好", Row131.zhuyin, "ㄑㄧ", "ㄋㄧ",
            Row131.standardKeys, String(Row131.standardKeys.prefix(6)), "su3cl3",
            bundleMarker, pathMarker, Self.contextMarker, asciiMarker, Self.englishMarker, leftText,
            recurAscii, Self.pairMarker, recurLeft,
            RerankRow.ngram, RerankRow.reranked, RerankRow.zhuyin, RerankRow.standardKeys, "回復你", "回覆你",
            schemeMarker, goodScheme, badScheme, missingScheme, "Xiaohe Double Pinyin", "小鹤双拼", DiskShuangpinFileStore.fileName,
            pipeMarker, userWord, "驫鱻", userReading, "ㄒㄧㄢ ㄅㄧㄥˋ",
            keepStored, keepBad, keepAdded, keepAdded.uppercased(), "K" + keepAdded.dropFirst(), keepPiped,
        ]
        for marker in negatives {
            XCTAssertFalse(stdText.contains(marker), "a negative marker reached stdout or stderr")
        }
        if logStreamDeniedNonAdmin {
            throw XCTSkip("/usr/bin/log stream requires admin (com.apple.logd.admin); stdout/stderr leak checks passed, skipping unified log assertions on non-admin runner")
        }

        // End marker: a different one, same Logger and level; the capture runs until it is seen.
        let ended = capture.wait(for: end, timeout: 10) {
            Log.shell.debug("\(end, privacy: .public)")
        }
        XCTAssertTrue(ended, "log stream never delivered the end marker: the capture is incomplete")

        let entries = capture.entries()
        let everything = entries.map(\.text).joined(separator: "\n")
        XCTAssertTrue(everything.contains(start) && everything.contains(end))
        // Positive control on the shell's own error path: its static text and code are captured.
        XCTAssertTrue(entries.contains { $0.subsystem == Log.subsystem && $0.text.contains("shanjie_engine_new failed, code 3") },
                      "the shell's error log did not reach the capture")
        XCTAssertTrue(entries.contains { $0.subsystem == Log.subsystem && $0.text.contains("core call failed, code 2") },
                      "the non-zero return code path (fail, reset 1) did not run")
        XCTAssertTrue(entries.contains { $0.subsystem == Log.subsystem && $0.text.contains("punctuation candidates: system table unavailable, using the built-in list") },
                      "the punctuation fallback did not log its fixed line")
        XCTAssertTrue(entries.contains { $0.subsystem == Log.subsystem && $0.text.contains("custom Double Pinyin scheme unavailable, using the default") },
                      "the scheme fallback did not log its fixed line")

        XCTAssertTrue(entries.contains { $0.subsystem == Log.subsystem && $0.text.contains("a settings event could not be sent") },
                      "the event left out did not log its fixed line")

        for marker in negatives {
            XCTAssertFalse(everything.contains(marker), "a negative marker reached the log")
        }
        let shellLines = entries.filter { $0.subsystem == Log.subsystem }
        XCTAssertFalse(shellLines.isEmpty)
        XCTAssertFalse(shellLines.contains { $0.text.contains("<private>") },
                       "the shell logged a redacted value; it may log static text and return codes only")
        for event in diagEvents {
            XCTAssertFalse(shellLines.contains { $0.text.contains(event) }, "a diagnostic log line reached the shell's log")
        }
    }

    /// The commands with text of the user, and those the window waits for: never dropped, however fast they come, and none leaves a key behind.
    func testCommandsWithTextAreNeitherDroppedNorKept() {
        var t = SettingsThrottle()
        let token = UserWordsImportToken(1)
        let commands: [SettingsCommand] = [
            .addUserWord(id: 1, reading: "ㄩㄝˋ ㄒㄧㄣ", word: "閱心"), .pickUserWordsImport(id: 2),
            .previewUserWordsImport(id: 3, token: token, format: .auto, columns: .auto), .commitUserWordsImport(id: 4, token: token),
            .cancelUserWordsImport, .inspectReading(id: 5, query: "重要", left: "很"),
            .listUserWords(id: 6, offset: 0), .removeUserWord(id: 7, version: token, index: 0), .discardUnreadable(id: 8, version: token, what: .lines),
            .clearUserWords(id: 9), .removeAppProfile("com.example.app"),
            .addEnglishKeepLower("macos"), .removeEnglishKeepLower("macos"), .clearEnglishKeepLower,
        ]
        for c in commands + commands { XCTAssertFalse(t.drops(c, now: 100)) }
        XCTAssertEqual(t.last, [:])
        // The others as before: 1 second for these two, half of one for the rest, each kind on its own.
        for (c, interval) in [(.refreshExternal, 1), (.checkNow, 1), (.set(.shuangpinScheme(.gb)), 0.5), (.diagPreview, 0.5), (.install, 0.5),
                              (.openNotificationSettings, 0.5), (.clearLearning, 0.5), (.importShuangpin, 0.5), (.resetShuangpinScheme, 0.5)] as [(SettingsCommand, TimeInterval)] {
            XCTAssertFalse(t.drops(c, now: 100), "\(c)")
            XCTAssertTrue(t.drops(c, now: 100 + interval - 0.01), "\(c)")
            XCTAssertFalse(t.drops(c, now: 100 + interval), "\(c)")
        }
        XCTAssertFalse(t.drops(.set(.bool(.tone3, true)), now: 100))
        XCTAssertEqual(t.last.count, 9)
    }

    func testNonAdminDenialDetectionOnlyMatchesExplicitMustBeAdmin() {
        XCTAssertTrue(LogCapture.isNonAdminDenial(reason: .exit, exitStatus: 1, output: "log: Must be admin to run 'stream' command\n"))
        XCTAssertFalse(LogCapture.isNonAdminDenial(reason: .uncaughtSignal, exitStatus: 9, output: "log: Must be admin to run 'stream' command\n"))
        XCTAssertFalse(LogCapture.isNonAdminDenial(reason: .exit, exitStatus: 0, output: "log: Must be admin to run 'stream' command\n"))
        XCTAssertFalse(LogCapture.isNonAdminDenial(reason: .exit, exitStatus: 1, output: ""))
        XCTAssertFalse(LogCapture.isNonAdminDenial(reason: .exit, exitStatus: 1, output: "log: Stream failed: timeout\n"))
    }
}

/// `/usr/bin/log stream` (the full path: zsh's `log` is a builtin) in ndjson, decoded per entry.
/// JSON escapes are decoded before matching, so a marker cannot hide behind `\uXXXX`.
final class LogCapture: @unchecked Sendable {
    struct Entry {
        var subsystem: String
        var text: String  // every string field of the entry, decoded
    }

    private let process = Process()
    private let lock = NSLock()
    private let eof = DispatchGroup()
    private var buffer = Data()

    init(predicate: String) throws {
        process.executableURL = URL(fileURLWithPath: "/usr/bin/log")
        process.arguments = ["stream", "--level", "debug", "--style", "ndjson", "--predicate", predicate]
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = pipe
        let eof = self.eof
        eof.enter()
        do {
            try process.run()
        } catch {
            eof.leave()
            throw error
        }
        try? pipe.fileHandleForWriting.close()
        pipe.fileHandleForReading.readabilityHandler = { [weak self] h in
            let d = h.availableData
            if d.isEmpty {
                h.readabilityHandler = nil
                eof.leave()
                return
            }
            guard let self else { return }
            self.lock.lock()
            self.buffer.append(d)
            self.lock.unlock()
        }
    }

    func stop() {
        if process.isRunning {
            process.terminate()
            process.waitUntilExit()
        }
        _ = eof.wait(timeout: .now() + 2)
    }

    /// True only when `/usr/bin/log stream` exited normally with a non-zero status and macOS's
    /// non-admin denial (`com.apple.logd.admin`). Never matches a timeout, signal termination,
    /// zero exit, or any unrelated error.
    static func isNonAdminDenial(reason: Process.TerminationReason, exitStatus: Int32, output: String) -> Bool {
        reason == .exit && exitStatus != 0 && output.contains("Must be admin")
    }

    var isNonAdminDenied: Bool {
        guard !process.isRunning else { return false }
        _ = eof.wait(timeout: .now() + 2)
        lock.lock()
        let text = String(decoding: buffer, as: UTF8.self)
        lock.unlock()
        return Self.isNonAdminDenial(reason: process.terminationReason, exitStatus: process.terminationStatus, output: text)
    }

    /// Calls `emit` every 200 ms until an entry contains `marker`; false after `timeout` seconds or early exit.
    func wait(for marker: String, timeout: TimeInterval, emit: () -> Void) -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            emit()
            Thread.sleep(forTimeInterval: 0.2)
            if entries().contains(where: { $0.text.contains(marker) }) { return true }
            if !process.isRunning {
                _ = eof.wait(timeout: .now() + 2)
                return entries().contains(where: { $0.text.contains(marker) })
            }
        }
        return false
    }

    func entries() -> [Entry] {
        lock.lock()
        let data = buffer
        lock.unlock()
        return data.split(separator: UInt8(ascii: "\n")).compactMap { line in
            guard let obj = try? JSONSerialization.jsonObject(with: Data(line)) as? [String: Any] else { return nil }
            return Entry(subsystem: obj["subsystem"] as? String ?? "", text: Self.strings(obj).joined(separator: " "))
        }
    }

    private static func strings(_ v: Any) -> [String] {
        switch v {
        case let s as String: [s]
        case let d as [String: Any]: d.values.flatMap(strings)
        case let a as [Any]: a.flatMap(strings)
        default: []
        }
    }
}

/// Redirects this process's stdout and stderr into a pipe until `finish()`, then restores them.
final class StdCapture: @unchecked Sendable {
    private final class Sink: @unchecked Sendable {
        let lock = NSLock()
        var data = Data()
    }
    private let pipe = Pipe()
    private let savedOut = dup(STDOUT_FILENO), savedErr = dup(STDERR_FILENO)
    private let sink = Sink()
    private let drained = DispatchSemaphore(value: 0)
    private var finished = false
    private var text = ""
    /// Set by finish(): true once the reader reached end-of-file, false on a timeout (something
    /// still held the pipe open). False before finish() has run.
    private(set) var complete = false

    init() {
        fflush(stdout)
        fflush(stderr)
        // The reader runs until end-of-file, which comes only after finish() has restored fd 1/2
        // and closed the pipe's write end; finish() waits for it, so nothing written meanwhile can
        // be missed. It holds only the sink, so this object can still be freed (deinit restores).
        let reader = pipe.fileHandleForReading, sink = sink, drained = drained
        DispatchQueue.global().async {
            while true {
                let d = reader.availableData
                if d.isEmpty { break }
                sink.lock.lock()
                sink.data.append(d)
                sink.lock.unlock()
            }
            drained.signal()
        }
        dup2(pipe.fileHandleForWriting.fileDescriptor, STDOUT_FILENO)
        dup2(pipe.fileHandleForWriting.fileDescriptor, STDERR_FILENO)
    }

    deinit { _ = finish() }

    /// Restores both descriptors and returns everything written meanwhile. Idempotent (the test
    /// also calls it from a defer): every call returns the same text.
    func finish() -> String {
        if finished { return text }
        finished = true
        fflush(stdout)
        fflush(stderr)
        dup2(savedOut, STDOUT_FILENO)
        dup2(savedErr, STDERR_FILENO)
        close(savedOut)
        close(savedErr)
        try? pipe.fileHandleForWriting.close()
        complete = drained.wait(timeout: .now() + 10) == .success
        sink.lock.lock()
        text = String(decoding: sink.data, as: UTF8.self)
        sink.lock.unlock()
        return text
    }
}
