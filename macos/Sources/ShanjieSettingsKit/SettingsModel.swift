import Combine
import Foundation

/// How `SettingsModel` reaches the input method (SETTINGS-PROC-1 §1.2): commands go out through `send`, and the input method's
/// events come back through `onEvent`. Two implementations: in process around `Shell` (ShanjieKit, for the tests through the real
/// C core) and over the pipes (the settings program).
@MainActor
public protocol SettingsBackend: AnyObject {
    var onEvent: ((SettingsEvent) -> Void)? { get set }
    func send(_ command: SettingsCommand)
}

/// The settings window's columns (docs/spec/macos-shell.md §9.2).
extension SettingsLayout {
    /// A round number for the short labels of the sidebar, not measured against System Settings.
    public static let sidebarWidth: CGFloat = 160
    /// Fits the controls and their labels on one line each; not measured against any reference.
    public static let formWidth: CGFloat = 480
}

/// The settings window's view model (docs/spec/macos-shell.md §9.3). Every value comes from the input method's snapshot; every
/// control sends one command, which the input method applies through the same `Shell` setters and stores as its menu and then
/// answers with a new snapshot, so the window and the menu never disagree. The SwiftUI form only binds to this.
@MainActor
public final class SettingsModel: ObservableObject {
    public let backend: SettingsBackend

    @Published public private(set) var snapshot = SettingsSnapshot()
    @Published public private(set) var status = SettingsStatus()
    /// Whether `status` came from the input method yet.
    @Published private var hasStatus = false
    /// `nil`: no updater in this build (the 關於 page shows no update section).
    @Published public private(set) var updates: UpdatesState?
    /// The text the preview sheet shows (docs/spec/macos-shell.md §13.3), as the input method exported it; `nil` while closed.
    @Published public private(set) var diagPreview: String?
    private var diagPreviewID: Int?
    /// The page `show(page)` asked for; the window follows it.
    @Published public var requestedPage: SettingsPage?
    /// The sheet behind 自訂詞.
    public let userWords: UserWordsModel
    /// The sheet behind 詞彙排序查詢….
    public let inspect: InspectModel

    /// `after` runs its block on the main thread that many seconds later (the tests: when they say so).
    public init(backend: SettingsBackend, after: @escaping UserWordsModel.After = UserWordsModel.later) {
        self.backend = backend
        let ids = RequestIDs()
        userWords = UserWordsModel(backend: backend, ids: ids, after: after)
        inspect = InspectModel(backend: backend, ids: ids, after: after)
        backend.onEvent = { [weak self] e in self?.apply(e) }
    }

    /// One event from the input method. `hello`, `show` and `close` are the window's business (the program handles them, and what
    /// `showUserWords` does to the window); the model keeps the values.
    public func apply(_ e: SettingsEvent) {
        switch e {
        case .snapshot(let s):
            if s != snapshot { snapshot = s }
            let marking: UserWordsModel.Marking = !userWordMarkingEnabled ? .notInThisLayout : userWordMarking ? .on : .off
            if marking != userWords.marking { userWords.marking = marking }
            let keys = BopomofoInput.isOffered(in: s.layout) ? s.layout : nil
            if keys != userWords.bopomofoLayout { userWords.bopomofoLayout = keys }
            if keys != inspect.bopomofoLayout { inspect.bopomofoLayout = keys }
        case .status(let s):
            hasStatus = true
            if s != status { status = s }
            userWords.apply(s.userWords)
        case .updates(let u): if u != updates { updates = u }
        case .diagPreview(let id, let text): diagPreviewID = id; diagPreview = text
        case .userWords(let id, let offset, let page): userWords.apply(id: id, offset: offset, page)
        case .userWordsDone(let id, let code): userWords.apply(id: id, code)
        case .userWordsImportResult(let id, let result): userWords.apply(id: id, result)
        case .inspectResult(let id, let result):
            userWords.apply(id: id, result)
            inspect.apply(id: id, result)
        case .show(let page): if let page { requestedPage = page }
        case .showUserWords:
            requestedPage = .memory
            inspect.close()  // a window has one sheet at a time
            userWords.open()
        case .hello, .close: break
        }
    }

    private func set(_ c: SettingChange) { backend.send(.set(c)) }

    // MARK: values (read from the snapshot)

    public var layout: InputMode { snapshot.layout }
    public var prediction: Bool { snapshot.bool(.prediction) }
    public var simplifiedOutput: Bool { snapshot.bool(.simplifiedOutput) }
    /// 速度優先 (docs/spec/c-abi.md §5.6).
    public var speedFirst: Bool { snapshot.bool(.speedFirst) }
    public var browserFirstSyllable: Bool { snapshot.bool(.browserFirstSyllable) }
    public var browserFirstSyllableEnabled: Bool { snapshot.browserFirstSyllableEnabled }
    public var abbreviation: Bool { snapshot.bool(.abbreviation) }
    public var english: Bool { snapshot.bool(.english) }
    public var englishEnabled: Bool { snapshot.englishEnabled }
    public var englishRawPreedit: Bool { snapshot.bool(.englishRawPreedit) }
    public var englishRawPreeditEnabled: Bool { snapshot.englishRawPreeditEnabled }
    public static let englishRawPreeditTitle = "未完成音節顯示原始按鍵"
    public static let englishRawPreeditNote = "先顯示英文字母，聲調鍵與空白鍵仍照原規則判斷中英文；不改變選字；Backspace 一次刪一個畫面上的按鍵。Enter 或離開輸入欄位時送出畫面上的文字。"
    public var englishLowerFirst: Bool { snapshot.bool(.englishLowerFirst) }
    public var englishLowerFirstEnabled: Bool { snapshot.englishLowerFirstEnabled }
    public static let englishLowerFirstTitle = "Shift＋字母開始的英文，首字母用小寫"
    public static let englishLowerFirstNote = "按 Shift＋字母開始打英文時，第一個字母顯示並送出小寫（例如 bug）。同一段英文裡還有別的大寫就不變（例如 API）；GitHub、macOS 這類寫法和 K書、T恤 也不受影響。"
    /// 自動套用英文正式寫法 and 保留小寫清單 (docs/spec/english-mixed.md §4.9).
    public var englishOfficialCase: Bool { snapshot.englishOfficialCase }
    public var englishOfficialCaseEnabled: Bool { snapshot.englishOfficialCaseEnabled }
    public static let englishOfficialCaseTitle = "自動套用英文正式寫法"
    public static let englishOfficialCaseNote = "打 chatgpt、macos 這類字時，換成 ChatGPT、macOS。關掉就照你打的留著。"
    /// In lower case, in order. R2: the user's own words.
    public var englishKeepLower: [String] { snapshot.englishKeepLower }
    public var englishKeepLowerEnabled: Bool { snapshot.englishKeepLowerEnabled }
    public static let englishKeepLowerTitle = "保留小寫清單"
    public static let englishKeepLowerNote = "清單裡的字照你打的留著，不換成正式寫法。例如加了 macos，打 macos 就不會變成 macOS。"
    public static let englishKeepLowerPlaceholder = "英文字"
    public static let englishKeepLowerAdd = "新增", englishKeepLowerClear = "全部清除", englishKeepLowerCancel = "取消"
    public static let englishKeepLowerClearTitle = "要清除保留小寫清單嗎？"
    public static let englishKeepLowerClearMessage = "清單裡的字會全部移除，之後打這些字會再換成正式寫法。"
    public static let englishKeepLowerNotAWord = "請輸入 1 到 32 個英文字母，不能有空格、數字或符號。"
    public static let englishKeepLowerRepeated = "清單裡已經有這個字。"
    public static let englishKeepLowerFull = "清單已滿，請先移除一些字。"
    /// Beside the closed list: how many, none of the words.
    public var englishKeepLowerSummary: String { englishKeepLower.isEmpty ? "沒有字" : "\(englishKeepLower.count) 個字" }
    /// The 模糊輸入 flags (docs/spec/decoder.md §6.1): bits 0-3 the four sound pairs, bit 4 the adjacent-key slips, bit 5 the
    /// one-symbol typos, as `shanjie_engine_set_fuzzy`.
    public var fuzzyFlags: UInt32 { snapshot.fuzzyFlags }
    public var fuzzySoundEnabled: Bool { snapshot.fuzzySoundEnabled }
    public var candidateForwardEnabled: Bool { snapshot.candidateForwardEnabled }
    public var fuzzyAdjacentEnabled: Bool { snapshot.fuzzyAdjacentEnabled }
    public var fuzzyOneSymEnabled: Bool { snapshot.fuzzyOneSymEnabled }
    public var abbreviationEnabled: Bool { snapshot.abbreviationEnabled }
    /// The 變調與口語讀音 checkbox (docs/spec/decoder.md §6.6), default on.
    public var tone3: Bool { snapshot.bool(.tone3) }
    /// The checkbox's title and the sentence about it in the section's note (the settings window shows both; Tone3ShellTests pins them).
    public static let tone3Title = "變調與口語讀音"
    /// The sentence about the 單一注音打錯 checkbox in the same note (the window shows it; FuzzyShellTests pins it).
    public static let oneSymNote = "單一注音打錯：打出詞庫沒有的讀音時，把聲母、介音或韻母換一個符號來猜（標準與倚天排列皆適用）。單獨開著時，多鍵小寫英文（如 line、steam）維持英文，部分簡短小寫英文（如 go、cp、cpu）會收成中文；同時開啟「鄰鍵打錯」時由鄰鍵規則優先；要英文可按住 Shift 打，或關閉此項。"
    public static let tone3Note = "變調與口語讀音：照實際讀音打的變調（眨眼打 ㄓㄚˊ ㄧㄢˇ、小姐打 ㄒㄧㄠˊ ˙ㄐㄧㄝ）與口語讀音（厲害打 ㄌㄧˋ ˙ㄏㄞ、熱騰騰打 ㄖㄜˋ ㄊㄥ ㄊㄥ）也解得出來。"
    public var englishOverwrite: Bool { snapshot.bool(.englishOverwrite) }
    public var englishOverwriteEnabled: Bool { snapshot.englishOverwriteEnabled }
    public var englishKeyOrder: Bool { snapshot.bool(.englishKeyOrder) }
    public var englishKeyOrderEnabled: Bool { snapshot.englishKeyOrderEnabled }
    public var englishReversalGuard: Bool { snapshot.bool(.englishReversalGuard) }
    public var englishReversalGuardEnabled: Bool { snapshot.englishReversalGuardEnabled }
    /// 中英文之間自動加空格 (docs/spec/english-mixed.md §9, §11).
    public var spacing: Bool { snapshot.bool(.spacing) }
    /// The abbreviation toggle is shown only when the input method offers it.
    public var showsAbbreviation: Bool { snapshot.showsAbbreviation }
    public var demote: Bool { snapshot.bool(.demote) }
    /// 語意校正 (docs/spec/semantic-rerank.md §8.2) and whether its toggle is enabled, like the menu item.
    public var rerank: Bool { snapshot.bool(.rerank) }
    public var rerankEnabled: Bool { snapshot.rerankEnabled }
    public var rerankLevel: RerankLevel { snapshot.rerankLevel }
    public var rerankLevelEnabled: Bool { snapshot.rerankLevelEnabled }
    public var acgPack: Bool { snapshot.bool(.acgPack) }
    public var quotePack: Bool { snapshot.bool(.quotePack) }
    public var itPack: Bool { snapshot.bool(.itPack) }
    public var beautyPack: Bool { snapshot.bool(.beautyPack) }
    public var memePack: Bool { snapshot.bool(.memePack) }
    public var medicalPack: Bool { snapshot.bool(.medicalPack) }
    public var legalPack: Bool { snapshot.bool(.legalPack) }
    public var astroPack: Bool { snapshot.bool(.astroPack) }
    public var acgmemePack: Bool { snapshot.bool(.acgmemePack) }
    public var compositionBoundaryNavigation: Bool { snapshot.bools[BoolSetting.compositionBoundaryNavigation.rawValue] ?? false }
    public var shiftEnterCommitOnly: Bool { snapshot.bool(.shiftEnterCommitOnly) }
    public var shiftToggle: Bool { snapshot.bool(.shiftToggle) }
    public var shiftSide: ShiftSide { snapshot.shiftSide }
    public var shiftSideEnabled: Bool { shiftToggle }
    public var punctLayout: PunctLayout { snapshot.punctLayout }
    public var halfPunct: Bool { snapshot.bool(.halfPunct) }
    public var halfPunctMask: UInt32 { snapshot.halfPunctMask }
    public var shuangpinScheme: ShuangpinScheme { snapshot.shuangpinScheme }
    public var hasCustomShuangpin: Bool { snapshot.hasCustomShuangpin }
    public var shuangpinCustomName: String? { snapshot.shuangpinCustomName }
    /// An import is running (one at a time); its controls are locked meanwhile (SETTINGS-PROC-1 §1.3).
    public var shuangpinImportBusy: Bool { snapshot.shuangpinImportBusy }
    public var shuangpinError: String? { snapshot.shuangpinError.map(MenuText.shuangpinError) }
    public var ctrlPunct: Bool { snapshot.bool(.ctrlPunct) }
    public static let ctrlPunctTitle = "用 Ctrl 打全形標點"
    public static let ctrlPunctNote = "Ctrl 加 , . ; ' [ ] 打出「，。；、【】」，Ctrl+Shift 加 1 / ; [ ] 打出「！？：｛｝」（同 Windows 版微軟注音按鍵習慣）。開啟後，中文狀態下這些組合鍵不再交給 App，例如終端機的 Ctrl+[ 不再當 Esc。"
    public var backtickKey: BacktickKey { snapshot.backtickKey }
    public var backtickKeyEnabled: Bool { layout == .standard || layout == .eten }
    public static let backtickKeyTitle = "按 ` 時"
    public static func backtickKeyLabel(_ k: BacktickKey) -> String {
        switch k {
        case .dot: "輸入間隔號「·」"
        case .leader: "下一個鍵打全形"
        case .symbols: "開啟特殊符號表"
        }
    }
    public static let backtickKeyNote = "只在中文狀態有作用。「輸入間隔號」：「部分符號使用半形」開著並勾了 ` 時，打出的是半形 `。「下一個鍵打全形」：先按 `，再按數字或符號鍵，例如 ` 1 是「１」、` ' 是「、」（同 Windows 版微軟注音按鍵習慣）。「開啟特殊符號表」：用方向鍵、數字鍵或滑鼠選分類和符號，按 Esc 或 Backspace 關閉。雙拼與漢語拼音的 ` 不受這個設定影響。"
    public var spaceBehavior: SpaceBehavior { snapshot.spaceBehavior }
    public var spaceBehaviorEnabled: Bool { snapshot.spaceBehaviorEnabled }
    public static let spaceBehaviorTitle = "空白鍵"
    public static func spaceBehaviorLabel(_ b: SpaceBehavior) -> String {
        switch b {
        case .original: "選字（原有規則）"
        case .commit: "句尾送出並加空格"
        case .compose: "插入空格"
        }
    }
    public static let spaceBehaviorNote = "組字中按空白鍵時：「插入空格」在游標處打一個空格，留在組字區可再編輯；「句尾送出並加空格」在句尾把整句送出再加一個空格，在句中則插入空格。兩者都改用 ↓ 選字。注音打到一半時空白鍵仍是一聲，候選窗開著時照舊。雙拼與漢語拼音不適用。"
    /// The grey "資料更新至 …" line under the 動漫與遊戲詞 toggle (docs/spec/lexicon-and-packs.md §4.5); `nil` for no line.
    public var acgDataLine: String? { snapshot.acgDataDate.map(MenuText.acgDataDate) }
    public var glassTint: Double { snapshot.glassTint }
    /// The 候選窗方向 control (docs/spec/macos-shell.md §8.6.1): true is 直排.
    public var candidateVertical: Bool { snapshot.bool(.candidateVertical) }
    /// 從游標右側選字 (docs/spec/keys-and-composition.md §6.1).
    public var candidateForward: Bool { snapshot.bool(.candidateForward) }
    public static let candidateForwardTitle = "從游標右側選字"
    public static let candidateForwardNote = "按空白鍵或 ↓ 選字時，從游標右邊的字開始列候選（同 Windows 版微軟注音按鍵習慣的 ↓）；游標在句尾時選最後一個字。例如「你｜好」會選「好」。"
    public var selectionKeys: SelectionKeys { snapshot.selectionKeys }
    public var selectionKeysEnabled: Bool { snapshot.selectionKeysEnabled }
    public static let selectionKeysTitle = "選字鍵"
    public static func selectionKeysLabel(_ k: SelectionKeys) -> String {
        switch k {
        case .digits: "1 2 3 4 5 6 7 8 9"
        case .asdf: "A S D F G H J K L"
        }
    }
    public static let selectionKeysNote = "候選窗開著，或按 Tab 進入預測列後，也可以用 A S D F G H J K L 選第 1 到 9 個。數字鍵照樣能選。候選窗開著時，這九個鍵不能直接接著打注音，要先選完或按 Esc。雙拼與漢語拼音不使用此設定。"
    /// 圈選加詞 (docs/spec/keys-and-composition.md §4.1.7).
    public var userWordMarking: Bool { snapshot.bool(.userWordMarking) }
    public var userWordMarkingEnabled: Bool { snapshot.userWordMarkingEnabled }
    public var profileMode: ProfileMode { snapshot.profileMode }
    /// The 個別設定的 App list, ordered by bundle ID (names and icons are looked up by the window).
    public var appProfiles: [AppProfileRow] { snapshot.appProfiles }
    /// Status rows (docs/spec/macos-shell.md §9.3).
    public var backupExcluded: Bool { status.backupExcluded }
    public var pausedSecure: Bool { status.pausedSecure }
    public var unavailable: Bool { status.unavailable }
    /// What stands beside 自訂詞 on the page (docs/spec/user-words.md); no words are asked for to show it.
    public var userWordsSummary: String {
        if userWords.unreachable { return UserWordsText.unreachable }
        return hasStatus ? UserWordsDisplay(status.userWords).summary : UserWordsText.loading
    }
    /// 診斷 (docs/spec/macos-shell.md §13.3): the switch, and whether there is anything to copy.
    public var diagLog: Bool { status.diagLog }
    public var diagLogEmpty: Bool { status.diagLogEmpty }

    // MARK: commands

    /// The secure-input, backup and cannot-save rows have no notification: re-read when the window becomes key.
    public func refreshExternal() { backend.send(.refreshExternal) }
    public func setDiagLog(_ on: Bool) { backend.send(.setDiagLog(on)) }
    /// 複製診斷紀錄…: the input method exports now and keeps that text; the sheet shows it.
    public func openDiagPreview() { backend.send(.diagPreview) }
    /// 複製: the input method copies the text it showed, unless the log was emptied since (docs/spec/macos-shell.md §13.3).
    public func copyDiagPreview() {
        if let id = diagPreviewID { backend.send(.copyDiag(id: id)) }
        diagPreview = nil
        diagPreviewID = nil
    }
    public func closeDiagPreview() {
        if diagPreviewID != nil { backend.send(.closeDiagPreview) }
        diagPreview = nil
        diagPreviewID = nil
    }

    public func selectLayout(_ m: InputMode) { set(.layout(m)) }
    public func setPrediction(_ on: Bool) { set(.bool(.prediction, on)) }
    public func setAbbreviation(_ on: Bool) { set(.bool(.abbreviation, on)) }
    public func setSpacing(_ on: Bool) { set(.bool(.spacing, on)) }
    public func setSimplifiedOutput(_ on: Bool) { set(.bool(.simplifiedOutput, on)) }
    public func setSpeedFirst(_ on: Bool) { set(.bool(.speedFirst, on)) }
    public func setBrowserFirstSyllable(_ on: Bool) { set(.bool(.browserFirstSyllable, on)) }
    public func setEnglish(_ on: Bool) { set(.bool(.english, on)) }
    public func setEnglishRawPreedit(_ on: Bool) { set(.bool(.englishRawPreedit, on)) }
    public func setEnglishLowerFirst(_ on: Bool) { set(.bool(.englishLowerFirst, on)) }
    public func setEnglishOfficialCase(_ on: Bool) { set(.bool(.englishOfficialCase, on)) }
    /// Sends the word typed in the window, or says in a fixed sentence (never the word) why not: the input method closes the connection on one
    /// that is not a word, and leaves out one it has no room for without a word about it.
    public func addEnglishKeepLower(_ typed: String) -> String? {
        let word = typed.trimmingCharacters(in: .whitespaces)
        guard EnglishKeepLower.isWord(word) else { return Self.englishKeepLowerNotAWord }
        guard !englishKeepLower.contains(word.lowercased()) else { return Self.englishKeepLowerRepeated }
        guard EnglishKeepLower.adding(word, to: englishKeepLower) != nil else { return Self.englishKeepLowerFull }
        backend.send(.addEnglishKeepLower(word))
        return nil
    }
    public func removeEnglishKeepLower(_ word: String) { backend.send(.removeEnglishKeepLower(word)) }
    public func clearEnglishKeepLower() { backend.send(.clearEnglishKeepLower) }
    /// One checkbox of 模糊輸入: `bit` is a bit of the flags (0-3 the pairs, 4 the adjacent-key slips, 5 the one-symbol typos).
    public func setFuzzy(bit: Int, _ on: Bool) {
        guard SettingChange.fuzzyBits.contains(bit) else { return }
        set(.fuzzy(bit: bit, on: on))
    }
    public func setTone3(_ on: Bool) { set(.bool(.tone3, on)) }
    public func setEnglishOverwrite(_ on: Bool) { set(.bool(.englishOverwrite, on)) }
    public func setEnglishKeyOrder(_ on: Bool) { set(.bool(.englishKeyOrder, on)) }
    public func setEnglishReversalGuard(_ on: Bool) { set(.bool(.englishReversalGuard, on)) }
    public func setDemote(_ on: Bool) { set(.bool(.demote, on)) }
    public func setRerank(_ on: Bool) { set(.bool(.rerank, on)) }
    public func setRerankLevel(_ level: RerankLevel) { set(.rerankLevel(level)) }
    public func setAcgPack(_ on: Bool) { set(.bool(.acgPack, on)) }
    public func setQuotePack(_ on: Bool) { set(.bool(.quotePack, on)) }
    public func setItPack(_ on: Bool) { set(.bool(.itPack, on)) }
    public func setBeautyPack(_ on: Bool) { set(.bool(.beautyPack, on)) }
    public func setMemePack(_ on: Bool) { set(.bool(.memePack, on)) }
    public func setMedicalPack(_ on: Bool) { set(.bool(.medicalPack, on)) }
    public func setLegalPack(_ on: Bool) { set(.bool(.legalPack, on)) }
    public func setAstroPack(_ on: Bool) { set(.bool(.astroPack, on)) }
    public func setAcgmemePack(_ on: Bool) { set(.bool(.acgmemePack, on)) }
    public func setCompositionBoundaryNavigation(_ on: Bool) { set(.bool(.compositionBoundaryNavigation, on)) }
    public func setShiftEnterCommitOnly(_ on: Bool) { set(.bool(.shiftEnterCommitOnly, on)) }
    public func setShiftToggle(_ on: Bool) { set(.bool(.shiftToggle, on)) }
    public func setShiftSide(_ side: ShiftSide) { set(.shiftSide(side)) }
    public func setPunctLayout(_ layout: PunctLayout) { set(.punctLayout(layout)) }
    public var punctLayoutSupportsPinyin: Bool { layout == .flypy || layout == .pinyin }
    public var displayedPunctLayout: PunctLayout {
        (!punctLayoutSupportsPinyin && punctLayout == .pinyin) ? .apple : punctLayout
    }
    public var punctLayoutPreservedNote: String? {
        (!punctLayoutSupportsPinyin && punctLayout == .pinyin) ? MenuText.punctLayoutPreservedNote : nil
    }
    public func setHalfPunct(_ on: Bool) { set(.bool(.halfPunct, on)) }
    /// One checkbox of 自訂半形符號: `bit` is a bit of the 27-bit mask (`0..<27`).
    public func setHalfPunct(bit: Int, _ on: Bool) {
        guard SettingChange.halfPunctBits.contains(bit) else { return }
        set(.halfPunctBit(bit: bit, on: on))
    }
    public func resetHalfPunctMask() { backend.send(.resetHalfPunctMask) }
    public func setCtrlPunct(_ on: Bool) { set(.bool(.ctrlPunct, on)) }
    public func setBacktickKey(_ k: BacktickKey) { set(.backtickKey(k)) }
    public func setSpaceBehavior(_ b: SpaceBehavior) { set(.spaceBehavior(b)) }
    /// In Eten, `=` (bit 22, ㄦ) and `'` (bit 26, ㄘ) are Zhuyin keys; in Flypy and Pinyin, `=` (bit 22) pages candidates. Those
    /// checkboxes stay greyed while keeping their bits.
    public func isHalfPunctBitDisabled(_ bit: Int) -> Bool {
        (layout == .eten && (bit == 22 || bit == 26)) || ((layout == .flypy || layout == .pinyin) && bit == 22)
    }
    public var showsHalfPunctEtenNote: Bool { layout == .eten }
    public var halfPunctLayoutNote: String? {
        switch layout {
        case .standard: return nil
        case .eten: return MenuText.halfPunctEtenNote
        case .flypy: return MenuText.halfPunctFlypyNote
        case .pinyin: return MenuText.halfPunctPinyinNote
        }
    }
    /// Whether the 雙拼方案 controls are shown (they hide for the other layouts).
    public var showsShuangpinScheme: Bool { layout == .flypy }
    public func selectShuangpinScheme(_ s: ShuangpinScheme) { set(.shuangpinScheme(s)) }
    /// 匯入自訂方案…: the input method opens the file panel (the user-selected-file permission is its own) and reads the file.
    public func importShuangpin() { backend.send(.importShuangpin) }
    public func cancelShuangpinImport() { backend.send(.cancelShuangpinImport) }
    /// The window is closing: neither file panel stays up, and no file or answer is kept.
    public func windowWillClose() {
        cancelShuangpinImport()
        backend.send(.cancelUserWordsImport)
        inspect.close()
    }
    /// 恢復預設.
    public func resetShuangpinScheme() { backend.send(.resetShuangpinScheme) }
    public func setBackupExcluded(_ on: Bool) { backend.send(.setBackupExcluded(on)) }
    public func setGlassTint(_ v: Double) { set(.glassTint(v.isFinite ? min(max(v, 0), 1) : 0)) }
    public func setCandidateVertical(_ on: Bool) { set(.bool(.candidateVertical, on)) }
    public func setCandidateForward(_ on: Bool) { set(.bool(.candidateForward, on)) }
    public func setSelectionKeys(_ k: SelectionKeys) { set(.selectionKeys(k)) }
    public func setUserWordMarking(_ on: Bool) { set(.bool(.userWordMarking, on)) }
    public func setProfileMode(_ m: ProfileMode) { set(.profileMode(m)) }
    public func removeAppProfile(_ bundle: String) { backend.send(.removeAppProfile(bundle)) }
    /// The same confirmation window as the menu's (the input method shows it).
    public func clear() { backend.send(.clearLearning) }

    // MARK: the 關於 page

    public func checkNow() { backend.send(.checkNow) }
    public func setAutoCheck(_ on: Bool) { backend.send(.setAutoCheck(on)) }
    public func setUpdateCheckInterval(_ interval: UpdateCheckInterval) { backend.send(.setUpdateCheckInterval(interval)) }
    public func setNotify(_ on: Bool) { backend.send(.setNotify(on)) }
    public func installUpdate() { backend.send(.install) }
    public func openNotificationSettings() { backend.send(.openNotificationSettings) }
}
