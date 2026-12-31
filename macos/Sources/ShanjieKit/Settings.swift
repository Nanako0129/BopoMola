import AppKit
import Combine

/// The input method's side of the settings window (SETTINGS-PROC-1 §1.2): it builds the snapshot, status and update state the
/// window shows from `Shell` and `Updates`, and applies the window's commands through the same `Shell` setters and stores as the
/// input menu. Every command reaching here is already a closed, in-range Swift value (`SettingsCommand.decode`); nothing here
/// trusts the other side for more than that (an app profile must be one of `Shell.appProfiles`, a diagnostics copy must name
/// the preview this side exported). It logs nothing.
@MainActor
public final class SettingsHost {
    private let shell: Shell
    /// Every event for the window: snapshots after a change, status after an external read, the 關於 page's state, a preview.
    public var onEvent: ((SettingsEvent) -> Void)?
    /// 匯入自訂方案…: the app opens the file panel (the user-selected-file permission is the input method's) and hands the chosen
    /// file to `importShuangpinCustom(from:)`. Not set in the tests, which call that directly.
    public var onImportRequest: (() -> Void)?
    /// 匯入… of 自訂詞: the app opens the file panel and answers with `readUserWordsImport(from:)` or `userWordsPanelCancelled()`; false when it
    /// cannot open one now. Not set: there is none.
    public var onUserWordsImportRequest: (() -> Bool)?
    /// The window took it back: the app closes the panel, if it is up. It answers nothing then.
    public var onUserWordsImportCancel: (() -> Void)?
    /// What the window used to read from the input method's own bundle (§1.2): set once by the app.
    public var models: [ModelRow] = []
    public var location = InstallLocation.user
    public var displayName = "善解"
    /// Where 複製 puts the diagnostics (the app: the general pasteboard; the tests: a fake).
    public var pasteboard: DiagPasteboard = NSPasteboard.general

    private var observer: NSObjectProtocol?
    private var updatesSink: AnyCancellable?
    /// The 雙拼 import (docs/spec/macos-shell.md §9.3): one at a time; a read that comes back to another generation is dropped.
    private var importBusy = false
    /// The input method's file panel for the import is up (SETTINGS-PROC-1 §1.3): the window's controls are locked as during a read.
    private var importPanelOpen = false
    private var importError: ShuangpinImportFailure?
    private var importGeneration = 0
    private static let importQueue = DispatchQueue(label: "shanjie.shuangpin-import", qos: .userInitiated)
    /// 匯入… of 自訂詞 (docs/spec/macos-shell.md §9.3): the request that waits for the panel or for the file, one at a time.
    private var userWordsPick: Int?
    /// The file of the preview the window shows, and how it was read. Zeroed when it is added, given up or replaced.
    private(set) var userWordsStaged: (buffer: UserWordsImportBuffer, token: UserWordsImportToken, format: UserWordsImportFormat, columns: UserWordsImportColumns)?
    /// Counts up whenever the file is given up: a read that comes back to another generation is zeroed and answered with nothing.
    private var userWordsImportGeneration: UInt64 = 0
    /// The tests hold the read back.
    var readUserWordsFile = UserWordsImporter.inBackground
    /// The diagnostics preview this side exported (§1.6 P2-7): only its id may be copied, and only while `DiagLog.clears` is unchanged.
    private var preview: (id: Int, text: String, clears: Int)?

    public init(shell: Shell) {
        self.shell = shell
        observer = NotificationCenter.default.addObserver(forName: Shell.didChangeSettings, object: shell, queue: .main) {
            [weak self] _ in MainActor.assumeIsolated { self?.sendSnapshot() }
        }
        shell.onBackupExcluded = { [weak self] in self?.sendStatus() }  // not read on the change notification
        updatesSink = shell.updates?.objectWillChange.sink { [weak self] _ in
            // objectWillChange fires before the value changes: read it on the next turn.
            DispatchQueue.main.async { MainActor.assumeIsolated { self?.sendUpdates() } }
        }
    }

    isolated deinit {
        if let observer { NotificationCenter.default.removeObserver(observer) }
    }

    /// Everything the window shows, for a fresh connection.
    public func sendAll() {
        sendSnapshot()
        sendStatus()
        sendUpdates()
    }

    public func sendSnapshot() { onEvent?(.snapshot(Self.fitted(snapshot()))) }
    public func sendStatus() { onEvent?(.status(status())) }
    public func sendUpdates() { onEvent?(.updates(updatesState())) }

    public func snapshot() -> SettingsSnapshot {
        var s = SettingsSnapshot()
        s.layout = shell.layout
        let bools: [(BoolSetting, Bool)] = [
            (.prediction, shell.predictionOn), (.simplifiedOutput, shell.simplifiedOutputOn), (.speedFirst, shell.speedFirstOn),
            (.browserFirstSyllable, shell.browserFirstSyllableOn), (.abbreviation, shell.abbreviationOn),
            (.english, shell.englishOn), (.englishRawPreedit, shell.englishRawPreeditOn), (.englishLowerFirst, shell.englishLowerFirstOn),
            (.englishOfficialCase, shell.englishOfficialCaseOn), (.tone3, shell.tone3On),
            (.englishOverwrite, shell.englishOverwriteOn), (.englishKeyOrder, shell.englishKeyOrderOn),
            (.englishReversalGuard, shell.englishReversalGuardOn), (.demote, shell.demoteOn), (.rerank, shell.rerankOn),
            (.acgPack, shell.acgPackOn), (.quotePack, shell.quotePackOn), (.itPack, shell.itPackOn), (.beautyPack, shell.beautyPackOn),
            (.memePack, shell.memePackOn), (.medicalPack, shell.medicalPackOn), (.legalPack, shell.legalPackOn),
            (.astroPack, shell.astroPackOn), (.acgmemePack, shell.acgmemePackOn), (.shiftEnterCommitOnly, shell.shiftEnterCommitOnly), (.compositionBoundaryNavigation, shell.compositionBoundaryNavigation),
            (.shiftToggle, shell.shiftToggleOn), (.halfPunct, shell.halfPunctOn), (.ctrlPunct, shell.ctrlPunctOn),
            (.spacing, shell.spacingOn), (.candidateVertical, shell.candidateVertical), (.candidateForward, shell.candidateForward),
            (.userWordMarking, shell.userWordMarkingOn),
        ]
        for (k, v) in bools { s.setBool(k, v) }
        s.browserFirstSyllableEnabled = shell.browserFirstSyllableEnabled
        s.englishEnabled = shell.englishEnabled
        s.englishRawPreeditEnabled = shell.englishRawPreeditEnabled
        s.englishLowerFirstEnabled = shell.englishLowerFirstEnabled
        s.englishOfficialCaseEnabled = shell.englishOfficialCaseEnabled
        s.englishKeepLower = shell.englishKeepLower
        s.englishKeepLowerEnabled = shell.englishKeepLowerEnabled
        s.fuzzyFlags = shell.fuzzyFlags
        s.fuzzySoundEnabled = shell.fuzzySoundEnabled
        s.candidateForwardEnabled = shell.candidateForwardEnabled
        s.fuzzyAdjacentEnabled = shell.fuzzyAdjacentEnabled
        s.fuzzyOneSymEnabled = shell.fuzzyOneSymEnabled
        s.abbreviationEnabled = shell.abbreviationEnabled
        s.englishOverwriteEnabled = shell.englishOverwriteEnabled
        s.englishKeyOrderEnabled = shell.englishKeyOrderEnabled
        s.englishReversalGuardEnabled = shell.englishReversalGuardEnabled
        s.rerankEnabled = shell.rerankEnabled
        s.rerankLevel = shell.rerankLevel
        s.rerankLevelEnabled = shell.rerankLevelEnabled
        s.shiftSide = shell.shiftSide
        s.punctLayout = shell.punctLayout
        s.halfPunctMask = shell.halfPunctMask
        s.shuangpinScheme = shell.shuangpinScheme
        s.hasCustomShuangpin = shell.hasCustomShuangpin
        s.shuangpinCustomName = shell.shuangpinCustomName
        s.shuangpinImportBusy = importBusy || importPanelOpen
        s.shuangpinError = importError
        s.backtickKey = shell.backtickKey
        s.spaceBehavior = shell.spaceBehavior
        s.spaceBehaviorEnabled = shell.spaceBehaviorEnabled
        s.selectionKeys = shell.selectionKeys
        s.selectionKeysEnabled = shell.selectionKeysEnabled
        s.userWordMarkingEnabled = shell.userWordMarkingEnabled
        s.glassTint = shell.glassTint
        s.profileMode = shell.profileMode
        s.appProfiles = shell.appProfiles.keys.sorted().map { AppProfileRow(bundle: $0, chat: shell.appProfiles[$0] == Shell.chat) }
        s.showsAbbreviation = shell.showsAbbreviation
        s.acgDataDate = shell.acgDataDate
        s.models = models
        s.location = location
        s.displayName = displayName
        s.versionText = shell.updates?.versionText ?? Updates.versionText(nil)
        return s
    }

    /// State the Shell does not announce: secure input, the backup flag (as last read), the core's write status, the log.
    public func status() -> SettingsStatus {
        var s = SettingsStatus()
        s.backupExcluded = shell.backupExcluded
        s.pausedSecure = shell.isSecureInput()
        s.unavailable = shell.learningUnavailable
        s.diagLog = shell.diag.enabled
        s.diagLogEmpty = shell.diag.isEmpty
        s.userWords = shell.userWordsInfo
        return s
    }

    public func updatesState() -> UpdatesState? {
        guard let u = shell.updates else { return nil }
        var s = UpdatesState()
        s.checking = u.checking
        s.lastCheck = u.lastCheck
        s.result = u.result
        s.available = u.available
        s.autoCheck = u.autoCheck
        s.checkInterval = u.checkInterval
        s.notifyEnabled = u.notifyEnabled
        s.showsPermissionLine = u.showsPermissionLine
        return s
    }

    /// One command from the window. `hello` is the connection's business, not handled here.
    public func apply(_ c: SettingsCommand) {
        switch c {
        case .hello: break
        case .set(let change): apply(change)
        case .clearLearning: shell.confirmAndClear { [weak self] in self?.sendStatus() }  // the "cannot save" row may change
        case .setBackupExcluded(let on):
            shell.setBackupExcluded(on)  // answered later, set or not: `onBackupExcluded`
        case .removeAppProfile(let bundle):
            // Only one of the stored profiles; anything else is dropped (§1.2).
            guard shell.appProfiles[bundle] != nil else { return }
            shell.removeAppProfile(bundle)
        case .setDiagLog(let on):
            shell.diag.enabled = on
            sendStatus()
        case .diagPreview:
            // Random, so a later connection cannot name an earlier connection's preview (§1.6 P2-7); within 2^53 for JSON.
            let id = Int.random(in: 1...(1 << 53))
            let text = Self.fitted(shell.diag.export(version: shell.updates?.version ?? "0.0.0"), id: id)
            preview = (id, text, shell.diag.clears)
            onEvent?(.diagPreview(id: id, text: text))
        case .copyDiag(let id):
            // The very text the sheet showed, and nothing when the log was emptied since (turned off, or off and on, outside the
            // window): those entries are gone. Either way the preview is spent.
            if let p = preview, p.id == id, shell.diag.clears == p.clears { DiagLog.copy(p.text, to: pasteboard) }
            preview = nil
        case .closeDiagPreview: preview = nil
        case .checkNow: shell.updates?.checkNow()
        case .setAutoCheck(let on): shell.updates?.setAutoCheck(on)
        case .setUpdateCheckInterval(let interval): shell.updates?.setCheckInterval(interval)
        case .setNotify(let on): shell.updates?.setNotify(on)
        case .install:
            // Only while an update is on offer (§1.2): the check decided, not the window.
            guard let u = shell.updates, u.available != nil else { return }
            u.install()
        case .openNotificationSettings: shell.updates?.openNotificationSettings()
        case .importShuangpin:
            guard !importBusy, !importPanelOpen, userWordsPick == nil else { return }
            onImportRequest?()
        case .cancelShuangpinImport: cancelShuangpinImport()
        case .resetShuangpinScheme:
            importError = shell.resetShuangpinScheme() ? nil : .save
            sendSnapshot()
        case .resetHalfPunctMask: shell.applyHalfPunctMask(CoreEngine.halfPunctDefaultMask)
        case .addEnglishKeepLower(let word): shell.addEnglishKeepLower(word)
        case .removeEnglishKeepLower(let word): shell.removeEnglishKeepLower(word)
        case .clearEnglishKeepLower: shell.clearEnglishKeepLower()
        case .refreshExternal:
            sendStatus()
            shell.readBackupExcluded()  // answered later: `onBackupExcluded`
            // docs/spec/install-and-update.md §3.8: the user may have just changed it in System Settings and come back.
            shell.updates?.refreshPermission()
        // Each of these is answered, whatever it is (docs/spec/macos-shell.md §9.4): the window waits for it.
        case .listUserWords(let id, let offset): onEvent?(.userWords(id: id, offset: offset, page: shell.userWords(from: offset)))
        case .removeUserWord(let id, let version, let index): userWordsDone(id, shell.removeUserWord(version, at: index))
        case .discardUnreadable(let id, let version, let what): userWordsDone(id, shell.discardUnreadable(version, what))
        case .clearUserWords(let id): userWordsDone(id, shell.clearUserWords())
        case .addUserWord(let id, let reading, let word):
            onEvent?(.userWordsImportResult(id: id, shell.addUserWord(reading: reading, word: word)))
            sendStatus()
        case .pickUserWordsImport(let id): pickUserWordsImport(id)
        case .previewUserWordsImport(let id, let token, let format, let columns):
            guard let staged = userWordsStaged, staged.token == token else { return answerImport(id, UserWordsImportResult(.stale)) }
            userWordsStaged = nil
            previewUserWords(id, staged.buffer, format, columns)
        case .commitUserWordsImport(let id, let token):
            guard let staged = userWordsStaged, staged.token == token else { return answerImport(id, UserWordsImportResult(.stale)) }
            userWordsStaged = nil
            let result = shell.importUserWords(staged.buffer, format: staged.format, columns: staged.columns, dryRun: false)
            staged.buffer.wipe()
            answerImport(id, result)
            sendStatus()
        case .cancelUserWordsImport:
            cancelUserWordsImport()
        case .inspectReading(let id, let query, let left):
            onEvent?(.inspectResult(id: id, Self.fitted(shell.inspectReading(query, left: left))))
        }
    }

    private func answerImport(_ id: Int, _ result: UserWordsImportResult) { onEvent?(.userWordsImportResult(id: id, result)) }

    // MARK: 匯入… of 自訂詞

    private func pickUserWordsImport(_ id: Int) {
        // Not with the panel or the read of the other import either: one file at a time.
        guard userWordsPick == nil, !importBusy, !importPanelOpen else { return answerImport(id, UserWordsImportResult(.busy)) }
        dropUserWordsImport()
        userWordsPick = id
        if onUserWordsImportRequest?() != true, userWordsPick == id {
            userWordsPick = nil
            answerImport(id, UserWordsImportResult(.busy))
        }
    }

    /// The panel was closed without a file.
    public func userWordsPanelCancelled() {
        guard let id = userWordsPick else { return }
        userWordsPick = nil
        answerImport(id, UserWordsImportResult(.cancelled))
    }

    /// `url` is what the open panel returned.
    public func readUserWordsImport(from url: URL) {
        guard let id = userWordsPick else { return }
        let generation = userWordsImportGeneration
        readUserWordsFile(url) { [weak self] outcome in
            guard let self, generation == self.userWordsImportGeneration, self.userWordsPick == id else {
                if case .ok(let buffer) = outcome { buffer.wipe() }
                return
            }
            self.userWordsPick = nil
            switch outcome {
            case .ok(let buffer): self.previewUserWords(id, buffer, .auto, .auto)
            case .failed(let code): self.answerImport(id, UserWordsImportResult(code))
            }
        }
    }

    /// Says what would come of `buffer` and holds it under a new token. Nothing is held when the core does not take it at all.
    private func previewUserWords(_ id: Int, _ buffer: UserWordsImportBuffer, _ format: UserWordsImportFormat, _ columns: UserWordsImportColumns) {
        var result = shell.importUserWords(buffer, format: format, columns: columns, dryRun: true)
        if result.code == .done {
            let token = UserWordsImportToken(.random(in: .min ... .max))
            userWordsStaged = (buffer, token, format, columns)
            result.token = token
        } else {
            buffer.wipe()
        }
        answerImport(id, result)
    }

    /// The file is given up: the one held is zeroed, and one still being read will be.
    private func dropUserWordsImport() {
        userWordsImportGeneration &+= 1
        userWordsPick = nil
        userWordsStaged?.buffer.wipe()
        userWordsStaged = nil
    }

    /// The window cancelled it, or the window is closing.
    public func cancelUserWordsImport() {
        dropUserWordsImport()
        onUserWordsImportCancel?()
    }

    private func userWordsDone(_ id: Int, _ code: UserWordsCode) {
        onEvent?(.userWordsDone(id: id, code: code))
        sendStatus()  // the number of words on the page
    }

    private func apply(_ c: SettingChange) {
        switch c {
        case .bool(let k, let on): applyBool(k, on)
        case .layout(let m): shell.selectLayout(m)
        case .rerankLevel(let l): shell.applyRerankLevel(l)
        case .shiftSide(let s): shell.setShiftSide(s)
        case .punctLayout(let p): shell.applyPunctLayout(p)
        case .shuangpinScheme(let s):
            // 自訂 with no loadable file falls back to 微軟雙拼 inside `applyShuangpinScheme`, which reads the stored file itself; the
            // snapshot's `hasCustomShuangpin` may be older than the file (§1.2: fail closed, never a trap).
            importError = nil
            shell.applyShuangpinScheme(s)
            sendSnapshot()
        case .backtickKey(let k): shell.applyBacktickKey(k)
        case .spaceBehavior(let b): shell.applySpaceBehavior(b)
        case .selectionKeys(let k): shell.applySelectionKeys(k)
        case .profileMode(let m): shell.setProfileMode(m)
        case .fuzzy(let bit, let on):
            let b = UInt32(1) << UInt32(bit)
            shell.applyFuzzy(on ? shell.fuzzyFlags | b : shell.fuzzyFlags & ~b)
        case .halfPunctBit(let bit, let on):
            let b = UInt32(1) << UInt32(bit)
            shell.applyHalfPunctMask(on ? (shell.halfPunctMask | b) : (shell.halfPunctMask & ~b))
        case .glassTint(let v): shell.setGlassTint(v)
        }
    }

    private func applyBool(_ k: BoolSetting, _ on: Bool) {
        switch k {
        case .prediction: shell.applyPrediction(on)
        case .simplifiedOutput: shell.setSimplifiedOutput(on)
        case .speedFirst: shell.setSpeedFirst(on)
        case .browserFirstSyllable: shell.setBrowserFirstSyllable(on)
        case .abbreviation: shell.applyAbbreviation(on)
        case .english: shell.applyEnglish(on)
        case .englishRawPreedit: shell.applyEnglishRawPreedit(on)
        case .englishLowerFirst: shell.applyEnglishLowerFirst(on)
        case .englishOfficialCase: shell.applyEnglishOfficialCase(on)
        case .tone3: shell.applyTone3(on)
        case .englishOverwrite: shell.applyEnglishOverwrite(on)
        case .englishKeyOrder: shell.applyEnglishKeyOrder(on)
        case .englishReversalGuard: shell.applyEnglishReversalGuard(on)
        case .demote: shell.applyDemote(on)
        case .rerank: shell.applyRerank(on)
        case .acgPack: shell.setAcgPack(on)
        case .quotePack: shell.setQuotePack(on)
        case .itPack: shell.setItPack(on)
        case .beautyPack: shell.setBeautyPack(on)
        case .memePack: shell.setMemePack(on)
        case .medicalPack: shell.setMedicalPack(on)
        case .legalPack: shell.setLegalPack(on)
        case .astroPack: shell.setAstroPack(on)
        case .acgmemePack: shell.setAcgmemePack(on)
        case .compositionBoundaryNavigation: shell.setCompositionBoundaryNavigation(on)
        case .shiftEnterCommitOnly: shell.setShiftEnterCommitOnly(on)
        case .shiftToggle: shell.applyShiftToggle(on)
        case .halfPunct: shell.applyHalfPunct(on)
        case .ctrlPunct: shell.applyCtrlPunct(on)
        case .spacing: shell.setSpacing(on)
        case .candidateVertical: shell.applyCandidateVertical(on)
        case .candidateForward: shell.applyCandidateForward(on)
        case .userWordMarking: shell.applyUserWordMarking(on)
        }
    }

    /// 匯入自訂方案…: `url` is what the open panel returned. One import at a time: false (nothing done) while one runs. The file is
    /// read and validated on a background queue; back on the main thread, unless cancelled meanwhile, it is saved and applied
    /// (`Shell.importShuangpinCustom`). `done` gets whether it was imported.
    @discardableResult
    public func importShuangpinCustom(from url: URL, done: (@MainActor @Sendable (Bool) -> Void)? = nil) -> Bool {
        guard !importBusy else { return false }
        importBusy = true
        importError = nil
        importGeneration &+= 1
        let generation = importGeneration
        let name = ShuangpinNameSanitizer.sanitize(url.lastPathComponent)
        sendSnapshot()
        Self.importQueue.async { [weak self] in
            let result = ShuangpinImporter.read(url)
            DispatchQueue.main.async { [weak self] in
                MainActor.assumeIsolated { self?.finishImport(generation, result, name: name, done: done) }
            }
        }
        return true
    }

    private func finishImport(_ generation: Int, _ result: ShuangpinImportResult, name: String, done: (@MainActor @Sendable (Bool) -> Void)?) {
        guard generation == importGeneration else { return }
        importBusy = false
        switch result {
        case .ok(let data): importError = shell.importShuangpinCustom(data, name: name)
        case .failed(let f): importError = f
        }
        sendSnapshot()
        done?(importError == nil)
    }

    /// The app's file panel opened or closed (its response, if any, comes through `importShuangpinCustom(from:)`).
    public func setImportPanelOpen(_ open: Bool) {
        guard open != importPanelOpen else { return }
        importPanelOpen = open
        sendSnapshot()
    }

    /// The window closed or its import was cancelled: a read still running is dropped when it comes back.
    public func cancelShuangpinImport() {
        importGeneration &+= 1
        importBusy = false
        sendSnapshot()
    }

    /// The snapshot as one line can carry it: when it would be over the cap, only as many rows of the app list as fit, from the top. The
    /// choices themselves stay and work; removing a row brings up the next one. Without a snapshot the window would open with every setting
    /// at its default. The cap takes about 5,600 apps, a few hundred fewer beside a full 保留小寫清單, which always goes whole.
    static func fitted(_ s: SettingsSnapshot) -> SettingsSnapshot {
        func with(_ rows: Int) -> SettingsSnapshot {
            var short = s
            short.appProfiles = Array(s.appProfiles.prefix(rows))
            return short
        }
        func fits(_ s: SettingsSnapshot) -> Bool { SettingsEvent.snapshot(s).encoded().map { $0.count <= SettingsWire.maxLineToSettings } ?? false }
        if fits(s) { return s }
        var (low, high) = (0, s.appProfiles.count)  // `low` rows fit (or nothing does), `high` do not
        while high - low > 1 {
            let mid = (low + high) / 2
            if fits(with(mid)) { low = mid } else { high = mid }
        }
        return with(low)
    }

    /// The core's answer as one line can carry it: at most `maxInspectTotalCandidates` candidates, shared out evenly so that a reading with many
    /// does not hide the others, each reading keeping its first ones; fewer when their texts are very long. An answer with a number that is not
    /// finite, or anything else the window would not take, is an internal error.
    static func fitted(_ all: InspectResult) -> InspectResult {
        guard all.code == .done else { return all }
        let some = all.groups.filter { !$0.candidates.isEmpty }
        let groups = Array(some.prefix(SettingsWire.maxInspectGroups))
        var room = SettingsWire.maxInspectTotalCandidates
        while true {
            var take = groups.map { _ in 0 }, left = room, before = -1
            while left != before {  // one more for each, from the first reading on, until there is no room or no candidate
                before = left
                for (i, g) in groups.enumerated() where left > 0 && take[i] < g.candidates.count {
                    take[i] += 1
                    left -= 1
                }
            }
            var r = InspectResult(.done)
            r.groups = zip(groups, take).map { InspectGroup(reading: $0.reading, candidates: Array($0.candidates.prefix($1))) }.filter { !$0.candidates.isEmpty }
            // The core stops at the same numbers for all readings and for each, and does not say so.
            r.truncated = some.count > r.groups.count || zip(groups, take).contains { $0.candidates.count > $1 }
                || all.groups.count >= SettingsWire.maxInspectGroups || some.contains { $0.candidates.count >= SettingsWire.maxInspectTotalCandidates }
            guard r.isValid else { return InspectResult(.internalError) }
            // With the longest id.
            guard let line = SettingsEvent.inspectResult(id: SettingsCommand.userWordsIDs.upperBound, r).encoded() else { return InspectResult(.internalError) }
            if line.count <= SettingsWire.maxLineToSettings { return r }
            room = room * 3 / 4
        }
    }

    /// The export as the preview line can carry it: the settings program ends on a line over `SettingsWire.maxLineToSettings`, so
    /// the oldest entries go (the first line, the header, stays) until the encoded event fits. Typical logs fit whole.
    static func fitted(_ text: String, id: Int) -> String {
        var lines = text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        while true {
            let t = lines.joined(separator: "\n")
            guard let line = SettingsEvent.diagPreview(id: id, text: t).encoded() else { return t }
            let over = line.count + 1 - SettingsWire.maxLineToSettings
            guard over > 0, lines.count > 2 else { return t }
            // At least one line; roughly as many as the overflow needs, so a 230 KB log takes a few passes, not hundreds.
            var drop = 0, bytes = 0
            while 1 + drop < lines.count - 1, bytes < over { bytes += lines[1 + drop].utf8.count + 1; drop += 1 }
            lines.removeSubrange(1..<(1 + max(1, drop)))
        }
    }

    /// The connection is gone (window closed, program ended or abandoned): drop what belonged to it.
    public func disconnected() {
        preview = nil
        importError = nil  // the next window starts without the last one's import error (the scheme itself stays)
        if importBusy { cancelShuangpinImport() }
        cancelUserWordsImport()
    }
}

/// Which commands from the window are dropped when they come too fast, each kind on its own. Never one the window waits for an answer to: the
/// commands about the user's words and `inspectReading`. Those and the ones of 保留小寫清單 carry text of the user, and none of it becomes a key here (R2).
public struct SettingsThrottle {
    /// `refreshExternal` reads secure input and the backup flag, `checkNow` goes to the network: repeats closer than this are dropped.
    static let debounce: TimeInterval = 1
    /// Commands that do synchronous work on the main thread (read and check a scheme file, export the diagnostics, open the update
    /// helper, System Settings or a dialog): repeats closer than this are dropped. A person clicks far slower.
    static let heavyInterval: TimeInterval = 0.5
    /// Times are `systemUptime` (monotonic): setting the clock back must not stall commands.
    private(set) var last: [String: TimeInterval] = [:]

    public init() {}

    static func rule(_ c: SettingsCommand) -> (key: String, interval: TimeInterval)? {
        switch c {
        case .refreshExternal: ("refreshExternal", debounce)
        case .checkNow: ("checkNow", debounce)
        case .set(.shuangpinScheme): ("shuangpinScheme", heavyInterval)
        case .diagPreview: ("diagPreview", heavyInterval)
        case .install: ("install", heavyInterval)
        case .openNotificationSettings: ("openNotificationSettings", heavyInterval)
        case .clearLearning: ("clearLearning", heavyInterval)
        case .importShuangpin: ("importShuangpin", heavyInterval)
        case .resetShuangpinScheme: ("resetShuangpinScheme", heavyInterval)
        default: nil
        }
    }

    /// True when the same kind of command came less than its interval ago (then it is dropped); records the time otherwise.
    public mutating func drops(_ c: SettingsCommand, now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Bool {
        guard let rule = Self.rule(c) else { return false }
        if let t = last[rule.key], now - t < rule.interval { return true }
        last[rule.key] = now
        return false
    }
}

/// The in-process backend: the model talks to a `SettingsHost` directly. Used by the tests (through the real C core), never by
/// the shipping input method, which runs the window in the settings program.
@MainActor
public final class LocalSettingsBackend: SettingsBackend {
    public let host: SettingsHost
    public var onEvent: ((SettingsEvent) -> Void)?

    public init(host: SettingsHost) {
        self.host = host
        host.onEvent = { [weak self] e in self?.onEvent?(e) }
    }

    public func send(_ command: SettingsCommand) {
        host.apply(command)
        // Synchronous like the old in-process model: every command is followed by the values it changed.
        host.sendSnapshot()
    }
}

extension SettingsModel {
    /// A model over the in-process backend (tests).
    public convenience init(shell: Shell) {
        let backend = LocalSettingsBackend(host: SettingsHost(shell: shell))
        self.init(backend: backend)
        backend.host.sendAll()
    }

    /// The in-process host behind a model made by `init(shell:)` (tests: imports, the pasteboard).
    public var localHost: SettingsHost? { (backend as? LocalSettingsBackend)?.host }

    /// 匯入自訂方案… with a chosen file (tests; the program goes through the input method's own panel).
    @discardableResult
    public func importShuangpinCustom(from url: URL, done: (@MainActor @Sendable (Bool) -> Void)? = nil) -> Bool {
        localHost?.importShuangpinCustom(from: url, done: done) ?? false
    }

    /// 複製 into `pasteboard` (tests).
    public func copyDiagPreview(to pasteboard: DiagPasteboard) {
        localHost?.pasteboard = pasteboard
        copyDiagPreview()
    }
}
