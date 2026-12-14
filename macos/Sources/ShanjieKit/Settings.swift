import AppKit
import Combine

/// One row of the 個別設定的 App list (docs/spec/macos-shell.md §9.3).
public struct AppProfileRow: Equatable, Hashable, Sendable {
    public let bundle: String
    /// True: 聊天; false: 書面.
    public let chat: Bool
}

/// One symbol checkbox in the 自訂半形符號 disclosure group (docs/spec/keys-and-composition.md §8.1).
public struct HalfPunctItem: Equatable, Hashable, Identifiable, Sendable {
    public let bit: Int
    public let label: String
    public var id: Int { bit }

    public init(bit: Int, label: String) {
        self.bit = bit
        self.label = label
    }
}

/// One group of checkboxes in the 自訂半形符號 disclosure group (docs/spec/keys-and-composition.md §8.1).
public struct HalfPunctGroup: Equatable, Hashable, Identifiable, Sendable {
    public let title: String
    public let items: [HalfPunctItem]
    public var id: String { title }

    public init(title: String, items: [HalfPunctItem]) {
        self.title = title
        self.items = items
    }
}

/// The 27 non-Zhuyin symbol keys of 部分符號使用半形, in their three display groups (docs/spec/keys-and-composition.md §8.1).
public enum HalfPunctCatalog: Sendable {
    public static let groups: [HalfPunctGroup] = [
        HalfPunctGroup(title: "程式與指令", items: [
            HalfPunctItem(bit: 21, label: "`（·）"),
            HalfPunctItem(bit: 0, label: "~（Shift+` ～）"),
            HalfPunctItem(bit: 1, label: "!（Shift+1 ！）"),
            HalfPunctItem(bit: 2, label: "@（Shift+2）"),
            HalfPunctItem(bit: 3, label: "#（Shift+3）"),
            HalfPunctItem(bit: 4, label: "$（Shift+4）"),
            HalfPunctItem(bit: 5, label: "%（Shift+5）"),
            HalfPunctItem(bit: 6, label: "^（Shift+6）"),
            HalfPunctItem(bit: 7, label: "&（Shift+7）"),
            HalfPunctItem(bit: 8, label: "*（Shift+8）"),
            HalfPunctItem(bit: 11, label: "_（Shift+-）"),
            HalfPunctItem(bit: 12, label: "+（Shift+= ＋）"),
            HalfPunctItem(bit: 22, label: "=（＝）"),
            HalfPunctItem(bit: 15, label: "|（Shift+\\ ｜）"),
        ]),
        HalfPunctGroup(title: "括號與引號", items: [
            HalfPunctItem(bit: 9, label: "(（Shift+9 （）"),
            HalfPunctItem(bit: 10, label: ")（Shift+0 ））"),
            HalfPunctItem(bit: 23, label: "[（「）"),
            HalfPunctItem(bit: 24, label: "]（」）"),
            HalfPunctItem(bit: 13, label: "{（Shift+[ 『）"),
            HalfPunctItem(bit: 14, label: "}（Shift+] 』）"),
            HalfPunctItem(bit: 26, label: "'（‘／、）"),
            HalfPunctItem(bit: 17, label: "\"（Shift+' “／；／＂）"),
            HalfPunctItem(bit: 25, label: "\\（、／＼）"),
        ]),
        HalfPunctGroup(title: "中文句讀鍵位", items: [
            HalfPunctItem(bit: 18, label: "<（Shift+, ，／《）"),
            HalfPunctItem(bit: 19, label: ">（Shift+. 。／》）"),
            HalfPunctItem(bit: 20, label: "?（Shift+/ ？）"),
            HalfPunctItem(bit: 16, label: ":（Shift+; ：）"),
        ]),
    ]
}

/// The settings window's view model (docs/spec/macos-shell.md §9.3). Every control goes
/// through the same Shell setters and stores as the input method menu, and every value is re-read
/// when the Shell posts `didChangeSettings`, so the window and the menu never disagree. The SwiftUI
/// form in the app target only binds to this.
@MainActor
public final class SettingsModel: ObservableObject {
    private let shell: Shell
    private var observer: NSObjectProtocol?

    @Published public private(set) var layout = InputMode.standard
    @Published public private(set) var prediction = true
    @Published public private(set) var simplifiedOutput = false
    /// 在瀏覽器裡，第一個字不顯示預測 (docs/spec/prediction.md §9.4), greyed while the prediction row is off or in Flypy/Pinyin.
    @Published public private(set) var browserFirstSyllable = false
    @Published public private(set) var browserFirstSyllableEnabled = true
    @Published public private(set) var abbreviation = false
    /// The 中英混打（實驗） toggle (docs/spec/english-mixed.md §1.1, §11), and whether it is enabled: the standard and Flypy layouts, like
    /// the menu item (false in Eten/Pinyin: the toggle is greyed, the setting kept).
    @Published public private(set) var english = false
    @Published public private(set) var englishEnabled = true
    @Published public private(set) var englishSpaceAfterRun = false
    @Published public private(set) var englishSpaceAfterRunEnabled = false
    public static let englishSpaceAfterRunTitle = "空白鍵結束英文段時插入空格"
    @Published public private(set) var englishRawPreedit = false
    @Published public private(set) var englishRawPreeditEnabled = false
    public static let englishRawPreeditTitle = "未完成音節顯示原始按鍵"
    public static let englishRawPreeditNote = "先顯示英文字母，聲調鍵與空白鍵仍照原規則判斷中英文；不改變選字與刪除規則。Enter 或離開輸入欄位時送出畫面上的文字。"
    /// The 模糊輸入 flags (docs/spec/decoder.md §6.1): bits 0-3 the four sound pairs, bit 4 the adjacent-key slips, bit 5 the one-symbol typos, as
    /// `shanjie_engine_set_fuzzy`. `fuzzyAdjacentEnabled` is false in the Eten layout, which greys the adjacent-key checkbox (the
    /// value is kept).
    @Published public private(set) var fuzzyFlags: UInt32 = 0
    @Published public private(set) var fuzzySoundEnabled = true
    @Published public private(set) var candidateForwardEnabled = true
    @Published public private(set) var fuzzyAdjacentEnabled = true
    @Published public private(set) var fuzzyOneSymEnabled = true
    @Published public private(set) var abbreviationEnabled = true
    /// The 變調與口語讀音 checkbox in the same section (docs/spec/decoder.md §6.6: third-tone and colloquial sandhi, one switch), default on.
    @Published public private(set) var tone3 = true
    /// The checkbox's title and the sentence about it in the section's note (the settings window shows both; Tone3ShellTests pins them).
    public static let tone3Title = "變調與口語讀音"
    /// The sentence about the 單一注音打錯 checkbox in the same note (the window shows it; FuzzyShellTests pins it).
    public static let oneSymNote = "單一注音打錯：打出詞庫沒有的讀音時，把聲母、介音或韻母換一個符號來猜（標準與倚天排列皆適用）。單獨開著時，多鍵小寫英文（如 line、steam）維持英文，部分簡短小寫英文（如 go、cp、cpu）會收成中文；同時開啟「鄰鍵打錯」時由鄰鍵規則優先；要英文可按住 Shift 打，或關閉此項。"
    public static let tone3Note = "變調與口語讀音：照實際讀音打的變調（眨眼打 ㄓㄚˊ ㄧㄢˇ、小姐打 ㄒㄧㄠˊ ˙ㄐㄧㄝ）與口語讀音（厲害打 ㄌㄧˋ ˙ㄏㄞ、熱騰騰打 ㄖㄜˋ ㄊㄥ ㄊㄥ）也解得出來。"
    /// The 重複打同一個位置算英文 choice under the 中英混打 toggle (docs/spec/english-mixed.md §11): a key over the symbol already in its column reverts
    /// to the raw keys as English. Default false since docs/spec/english-mixed.md §10.1. Enabled when the toggle is enabled and on.
    @Published public private(set) var englishOverwrite = false
    @Published public private(set) var englishOverwriteEnabled = false
    /// The 依按鍵順序判斷英文 choice (docs/spec/english-mixed.md §11, default true since zhen-revert): a key out of column order, and a tone key
    /// that makes a syllable the lexicon lacks, revert to English. Enabled on the overwrite choice's condition.
    @Published public private(set) var englishKeyOrder = true
    @Published public private(set) var englishKeyOrderEnabled = false
    /// The 快打時鍵序顛倒不當英文 choice (docs/spec/english-mixed.md §1.1, §3.2, default true): while on, a key out of column order is never English.
    @Published public private(set) var englishReversalGuard = true
    @Published public private(set) var englishReversalGuardEnabled = false
    /// 中英文之間自動加空格 (docs/spec/english-mixed.md §9, §11).
    @Published public private(set) var spacing = false
    /// The abbreviation toggle is shown only when the shell offers it (`Shell.showsAbbreviation`).
    public var showsAbbreviation: Bool { shell.showsAbbreviation }
    /// The 關於 page's update state (docs/spec/install-and-update.md §3.4–§3.6); it publishes its own changes.
    public var updates: Updates? { shell.updates }
    @Published public private(set) var demote = true
    /// 語意校正 (docs/spec/semantic-rerank.md §8.2).
    @Published public private(set) var rerank = true
    /// Whether the window's 語意校正 toggle is enabled: the demotion table on and the small model loaded, like the menu item.
    @Published public private(set) var rerankEnabled = true
    /// 語意校正的強度 (docs/spec/semantic-rerank.md §8.2), and whether its control is enabled (`Shell.rerankLevelEnabled`).
    @Published public private(set) var rerankLevel = RerankLevel.standard
    @Published public private(set) var rerankLevelEnabled = false
    @Published public private(set) var acgPack = true
    /// 經典台詞 (docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2): off until chosen.
    @Published public private(set) var quotePack = false
    @Published public private(set) var itPack = true
    /// 美妝與保養詞 (docs/spec/lexicon-and-packs.md §4.2, §8.3): on until chosen otherwise.
    @Published public private(set) var beautyPack = true
    /// 迷因與實況用語 (docs/spec/lexicon-and-packs.md §4.2, §9.3): on until chosen otherwise.
    @Published public private(set) var memePack = true
    /// 醫學與藥品詞 (docs/spec/lexicon-and-packs.md §4.2): off until chosen.
    @Published public private(set) var medicalPack = false
    /// 法律與法規詞 (docs/spec/lexicon-and-packs.md §4.2): off until chosen.
    @Published public private(set) var legalPack = false
    /// 命理與占星詞 (docs/spec/lexicon-and-packs.md §4.2): off until chosen.
    @Published public private(set) var astroPack = false
    /// 單按 Shift 切換中英 (docs/spec/keys-and-composition.md §9.1). Default false since docs/spec/english-mixed.md §10.1.
    @Published public private(set) var shiftToggle = false
    /// 用哪一側的 Shift (docs/spec/keys-and-composition.md §9.1); its control is greyed while the toggle is off (`shiftSideEnabled`).
    @Published public private(set) var shiftSide = ShiftTap.Side.both
    public var shiftSideEnabled: Bool { shiftToggle }
    /// 標點排列 (docs/spec/keys-and-composition.md §8.1).
    @Published public private(set) var punctLayout = PunctLayout.apple
    /// 部分符號使用半形 (docs/spec/keys-and-composition.md §8.1): switch and 27-bit symbol mask (mask kept when off).
    @Published public private(set) var halfPunct = false
    @Published public private(set) var halfPunctMask: UInt32 = CoreEngine.halfPunctDefaultMask
    /// 雙拼方案 (docs/spec/macos-shell.md §9.3), shown only while the layout is 雙拼: the choice, whether 自訂 is offered (a stored, loadable file),
    /// the file's sanitized basename, whether an import is running (one at a time), and the last failure's fixed message.
    @Published public private(set) var shuangpinScheme = ShuangpinScheme.microsoft
    @Published public private(set) var hasCustomShuangpin = false
    @Published public private(set) var shuangpinCustomName: String?
    @Published public private(set) var shuangpinImportBusy = false
    @Published public private(set) var shuangpinError: String?
    /// Bumped by every import and cancel: a read that comes back to another generation is dropped.
    private var shuangpinImportGeneration = 0
    /// The importer's queue: serial, off the main thread (a slow file provider or network volume stalls only it).
    private static let shuangpinImportQueue = DispatchQueue(label: "shanjie.shuangpin-import", qos: .userInitiated)
    /// 用 Ctrl 打全形標點 (docs/spec/keys-and-composition.md §4.1.1).
    @Published public private(set) var ctrlPunct = false
    public static let ctrlPunctTitle = "用 Ctrl 打全形標點"
    public static let ctrlPunctNote = "Ctrl 加 , . ; ' [ ] 打出「，。；、【】」，Ctrl+Shift 加 1 / ; [ ] 打出「！？：｛｝」（同 Windows 版微軟注音按鍵習慣）。開啟後，中文狀態下這些組合鍵不再交給 App，例如終端機的 Ctrl+[ 不再當 Esc。"
    /// 空白鍵 (docs/spec/keys-and-composition.md §4.1.4); greyed in Double Pinyin and Hanyu Pinyin, the value kept.
    @Published public private(set) var spaceBehavior = SpaceBehavior.original
    @Published public private(set) var spaceBehaviorEnabled = true
    public static let spaceBehaviorTitle = "空白鍵"
    public static func spaceBehaviorLabel(_ b: SpaceBehavior) -> String {
        switch b {
        case .original: "選字（原有規則）"
        case .commit: "句尾送出並加空格"
        case .compose: "插入空格"
        }
    }
    public static let spaceBehaviorNote = "組字中按空白鍵時：「插入空格」在游標處打一個空格，留在組字區可再編輯；「句尾送出並加空格」在句尾把整句送出再加一個空格，在句中則插入空格。兩者都改用 ↓ 選字。注音打到一半時空白鍵仍是一聲，候選窗開著時照舊。雙拼與漢語拼音不適用。"
    /// The grey "資料更新至 …" line under the 動漫與遊戲詞 toggle (docs/spec/lexicon-and-packs.md §4.5): the same text as the menu's, `nil` for no line.
    public var acgDataLine: String? { shell.acgDataDate.map(MenuEntry.Text.acgDataDate) }
    @Published public private(set) var backupExcluded = false
    @Published public private(set) var glassTint = 0.0
    /// The 候選窗方向 control (docs/spec/macos-shell.md §8.6.1): true is 直排.
    @Published public private(set) var candidateVertical = false
    /// 從游標右側選字 (docs/spec/keys-and-composition.md §6.1).
    @Published public private(set) var candidateForward = false
    public static let candidateForwardTitle = "從游標右側選字"
    public static let candidateForwardNote = "按空白鍵或 ↓ 選字時，從游標右邊的字開始列候選（同 Windows 版微軟注音按鍵習慣的 ↓）；游標在句尾時選最後一個字。例如「你｜好」會選「好」。"
    /// The 切換方式 picker (docs/spec/macos-shell.md §9.3).
    @Published public private(set) var profileMode = ProfileMode.auto
    /// The 個別設定的 App list, ordered by bundle ID. Names and icons are looked up in the app target, which orders by name;
    /// this model gives only the bundle ID and the setting, so the tests never touch NSWorkspace.
    @Published public private(set) var appProfiles: [AppProfileRow] = []
    /// Status rows (docs/spec/macos-shell.md §9.3). There is no "this app" row: it comes from one session's client and
    /// this window belongs to no session.
    @Published public private(set) var pausedSecure = false
    @Published public private(set) var unavailable = false
    /// 診斷 (docs/spec/macos-shell.md §13.3): the switch, and whether there is anything to copy (the button is greyed when not). The log
    /// announces no change, so `diagLogEmpty` is read with the external state.
    @Published public private(set) var diagLog = true
    @Published public private(set) var diagLogEmpty = true
    /// The text the preview sheet shows (docs/spec/macos-shell.md §13.3), taken once when it opens; `nil` while it is closed.
    @Published public private(set) var diagPreview: String?
    /// `DiagLog.clears` when the preview was taken: an emptying since (the switch changed outside the window) means 複製 copies nothing.
    private var diagPreviewClears = 0

    public init(shell: Shell) {
        self.shell = shell
        refresh()
        observer = NotificationCenter.default.addObserver(forName: Shell.didChangeSettings, object: shell, queue: .main) {
            [weak self] _ in MainActor.assumeIsolated { self?.refreshSettings() }
        }
    }

    isolated deinit {
        if let observer { NotificationCenter.default.removeObserver(observer) }
    }

    public func refresh() {
        refreshSettings()
        refreshExternal()
    }

    /// Shell's cached values only; this runs on every change notification, a slider drag included.
    func refreshSettings() {
        layout = shell.layout
        prediction = shell.predictionOn
        simplifiedOutput = shell.simplifiedOutputOn
        browserFirstSyllable = shell.browserFirstSyllableOn
        browserFirstSyllableEnabled = shell.browserFirstSyllableEnabled
        abbreviation = shell.abbreviationOn
        spacing = shell.spacingOn
        english = shell.englishOn
        englishEnabled = shell.englishEnabled
        englishSpaceAfterRun = shell.englishSpaceAfterRunOn
        englishSpaceAfterRunEnabled = shell.englishSpaceAfterRunEnabled
        englishRawPreedit = shell.englishRawPreeditOn
        englishRawPreeditEnabled = shell.englishRawPreeditEnabled
        fuzzyFlags = shell.fuzzyFlags
        fuzzySoundEnabled = shell.fuzzySoundEnabled
        candidateForwardEnabled = shell.candidateForwardEnabled
        fuzzyAdjacentEnabled = shell.fuzzyAdjacentEnabled
        fuzzyOneSymEnabled = shell.fuzzyOneSymEnabled
        abbreviationEnabled = shell.abbreviationEnabled
        tone3 = shell.tone3On
        englishOverwrite = shell.englishOverwriteOn
        englishOverwriteEnabled = shell.englishOverwriteEnabled
        englishKeyOrder = shell.englishKeyOrderOn
        englishKeyOrderEnabled = shell.englishKeyOrderEnabled
        englishReversalGuard = shell.englishReversalGuardOn
        englishReversalGuardEnabled = shell.englishReversalGuardEnabled
        demote = shell.demoteOn
        rerank = shell.rerankOn
        rerankEnabled = shell.rerankEnabled
        rerankLevel = shell.rerankLevel
        rerankLevelEnabled = shell.rerankLevelEnabled
        acgPack = shell.acgPackOn
        quotePack = shell.quotePackOn
        itPack = shell.itPackOn
        beautyPack = shell.beautyPackOn
        memePack = shell.memePackOn
        medicalPack = shell.medicalPackOn
        legalPack = shell.legalPackOn
        astroPack = shell.astroPackOn
        shiftToggle = shell.shiftToggleOn
        shiftSide = shell.shiftSide
        punctLayout = shell.punctLayout
        halfPunct = shell.halfPunctOn
        halfPunctMask = shell.halfPunctMask
        shuangpinScheme = shell.shuangpinScheme
        hasCustomShuangpin = shell.hasCustomShuangpin
        shuangpinCustomName = shell.shuangpinCustomName
        ctrlPunct = shell.ctrlPunctOn
        spaceBehavior = shell.spaceBehavior
        spaceBehaviorEnabled = shell.spaceBehaviorEnabled
        glassTint = shell.glassTint
        candidateVertical = shell.candidateVertical
        candidateForward = shell.candidateForward
        profileMode = shell.profileMode
        appProfiles = shell.appProfiles.keys.sorted().map { AppProfileRow(bundle: $0, chat: shell.appProfiles[$0] == Shell.chat) }
    }

    /// State the Shell does not announce or caches nowhere: secure input, the backup flag (a
    /// resourceValues read) and the core's write status. Read when the window opens and becomes key.
    public func refreshExternal() {
        backupExcluded = shell.backupExcluded
        pausedSecure = shell.isSecureInput()
        unavailable = shell.learningUnavailable
        diagLog = shell.diag.enabled
        diagLogEmpty = shell.diag.isEmpty
        // docs/spec/install-and-update.md §3.8: the user may have just changed it in System Settings and come back.
        shell.updates?.refreshPermission()
    }

    public func setDiagLog(_ on: Bool) {
        shell.diag.enabled = on
        refreshExternal()
    }

    /// 複製診斷紀錄…: the export, taken now, is what the sheet shows.
    public func openDiagPreview() {
        diagPreviewClears = shell.diag.clears
        diagPreview = shell.diag.export(version: shell.updates?.version ?? "0.0.0")
    }

    /// 複製: the very text the sheet showed (not a new export), then the sheet closes. Nothing is copied when the log was emptied since the
    /// sheet opened (turned off, or off and on, outside the window): those entries are gone.
    public func copyDiagPreview(to pasteboard: DiagPasteboard) {
        if let diagPreview, shell.diag.clears == diagPreviewClears { DiagLog.copy(diagPreview, to: pasteboard) }
        diagPreview = nil
    }

    public func closeDiagPreview() { diagPreview = nil }

    public func selectLayout(_ m: InputMode) { shell.selectLayout(m) }
    public func setPrediction(_ on: Bool) { shell.applyPrediction(on) }
    public func setAbbreviation(_ on: Bool) { shell.applyAbbreviation(on) }
    public func setSpacing(_ on: Bool) { shell.setSpacing(on) }
    public func setSimplifiedOutput(_ on: Bool) { shell.setSimplifiedOutput(on) }
    public func setBrowserFirstSyllable(_ on: Bool) { shell.setBrowserFirstSyllable(on) }
    public func setEnglish(_ on: Bool) { shell.applyEnglish(on) }
    public func setEnglishSpaceAfterRun(_ on: Bool) { shell.applyEnglishSpaceAfterRun(on) }
    public func setEnglishRawPreedit(_ on: Bool) { shell.applyEnglishRawPreedit(on) }
    /// One checkbox of 模糊輸入: `bit` is a bit of the flags (0-3 the pairs, 4 the adjacent-key slips, 5 the one-symbol typos).
    public func setFuzzy(bit: Int, _ on: Bool) {
        precondition((0..<6).contains(bit))
        shell.applyFuzzy(on ? shell.fuzzyFlags | (1 << UInt32(bit)) : shell.fuzzyFlags & ~(1 << UInt32(bit)))
    }
    public func setTone3(_ on: Bool) { shell.applyTone3(on) }
    public func setEnglishOverwrite(_ on: Bool) { shell.applyEnglishOverwrite(on) }
    public func setEnglishKeyOrder(_ on: Bool) { shell.applyEnglishKeyOrder(on) }
    public func setEnglishReversalGuard(_ on: Bool) { shell.applyEnglishReversalGuard(on) }
    public func setDemote(_ on: Bool) { shell.applyDemote(on) }
    public func setRerank(_ on: Bool) { shell.applyRerank(on) }
    public func setRerankLevel(_ level: RerankLevel) { shell.applyRerankLevel(level) }
    public func setAcgPack(_ on: Bool) { shell.setAcgPack(on) }
    public func setQuotePack(_ on: Bool) { shell.setQuotePack(on) }
    public func setItPack(_ on: Bool) { shell.setItPack(on) }
    public func setBeautyPack(_ on: Bool) { shell.setBeautyPack(on) }
    public func setMemePack(_ on: Bool) { shell.setMemePack(on) }
    public func setMedicalPack(_ on: Bool) { shell.setMedicalPack(on) }
    public func setLegalPack(_ on: Bool) { shell.setLegalPack(on) }
    public func setAstroPack(_ on: Bool) { shell.setAstroPack(on) }
    public func setShiftToggle(_ on: Bool) { shell.applyShiftToggle(on) }
    public func setShiftSide(_ side: ShiftTap.Side) { shell.setShiftSide(side) }
    public func setPunctLayout(_ layout: PunctLayout) { shell.applyPunctLayout(layout) }
    public var punctLayoutSupportsPinyin: Bool { layout == .flypy || layout == .pinyin }
    public var displayedPunctLayout: PunctLayout {
        (!punctLayoutSupportsPinyin && punctLayout == .pinyin) ? .apple : punctLayout
    }
    public var punctLayoutPreservedNote: String? {
        (!punctLayoutSupportsPinyin && punctLayout == .pinyin) ? MenuEntry.Text.punctLayoutPreservedNote : nil
    }
    public func setHalfPunct(_ on: Bool) { shell.applyHalfPunct(on) }
    /// One checkbox of 自訂半形符號: `bit` is a bit of the 27-bit mask (`0..<27`).
    public func setHalfPunct(bit: Int, _ on: Bool) {
        precondition((0..<27).contains(bit))
        let bitMask = UInt32(1) << UInt32(bit)
        shell.applyHalfPunctMask(on ? (shell.halfPunctMask | bitMask) : (shell.halfPunctMask & ~bitMask))
    }
    public func resetHalfPunctMask() { shell.applyHalfPunctMask(CoreEngine.halfPunctDefaultMask) }
    public func setCtrlPunct(_ on: Bool) { shell.applyCtrlPunct(on) }
    public func setSpaceBehavior(_ b: SpaceBehavior) { shell.applySpaceBehavior(b) }
    /// In Eten, `=` (bit 22, ㄦ) and `'` (bit 26, ㄘ) are Zhuyin keys; in Flypy and Pinyin, `=` (bit 22) pages candidates. Those checkboxes stay greyed while keeping their bits.
    public func isHalfPunctBitDisabled(_ bit: Int) -> Bool {
        (layout == .eten && (bit == 22 || bit == 26)) || ((layout == .flypy || layout == .pinyin) && bit == 22)
    }
    public var showsHalfPunctEtenNote: Bool { layout == .eten }
    public var halfPunctLayoutNote: String? {
        switch layout {
        case .standard: return nil
        case .eten: return MenuEntry.Text.halfPunctEtenNote
        case .flypy: return MenuEntry.Text.halfPunctFlypyNote
        case .pinyin: return MenuEntry.Text.halfPunctPinyinNote
        }
    }
    /// Whether the 雙拼方案 controls are shown (they hide for the other layouts).
    public var showsShuangpinScheme: Bool { layout == .flypy }
    public func selectShuangpinScheme(_ s: ShuangpinScheme) {
        shuangpinError = nil
        shell.applyShuangpinScheme(s)
    }
    /// 匯入自訂方案…: `url` is what the open panel returned. One import at a time: false (nothing done) while one runs. The file is read and
    /// validated on a background queue; back on the main thread, unless cancelled meanwhile, it is saved and applied (`Shell.importShuangpinCustom`).
    /// `done` gets whether it was imported.
    @discardableResult
    public func importShuangpinCustom(from url: URL, done: (@MainActor @Sendable (Bool) -> Void)? = nil) -> Bool {
        guard !shuangpinImportBusy else { return false }
        shuangpinImportBusy = true
        shuangpinError = nil
        shuangpinImportGeneration &+= 1
        let generation = shuangpinImportGeneration
        let name = ShuangpinNameSanitizer.sanitize(url.lastPathComponent)
        Self.shuangpinImportQueue.async { [weak self] in
            let result = ShuangpinImporter.read(url)
            DispatchQueue.main.async { [weak self] in
                MainActor.assumeIsolated { self?.finishShuangpinImport(generation, result, name: name, done: done) }
            }
        }
        return true
    }
    private func finishShuangpinImport(_ generation: Int, _ result: ShuangpinImportResult, name: String, done: (@MainActor @Sendable (Bool) -> Void)?) {
        guard generation == shuangpinImportGeneration else { return }
        shuangpinImportBusy = false
        let failure: ShuangpinImportFailure?
        switch result {
        case .ok(let data): failure = shell.importShuangpinCustom(data, name: name)
        case .failed(let f): failure = f
        }
        shuangpinError = failure.map(MenuEntry.Text.shuangpinError)
        done?(failure == nil)
    }
    /// The window closed or its sheet was dismissed: a read still running is dropped when it comes back.
    public func cancelShuangpinImport() {
        shuangpinImportGeneration &+= 1
        shuangpinImportBusy = false
    }
    /// 恢復預設.
    public func resetShuangpinScheme() {
        shuangpinError = shell.resetShuangpinScheme() ? nil : MenuEntry.Text.shuangpinError(.save)
    }
    public func setBackupExcluded(_ on: Bool) {
        shell.setBackupExcluded(on)
        refreshExternal()  // not read on the change notification
    }
    public func setGlassTint(_ v: Double) { shell.setGlassTint(v) }
    public func setCandidateVertical(_ on: Bool) { shell.applyCandidateVertical(on) }
    public func setCandidateForward(_ on: Bool) { shell.applyCandidateForward(on) }
    public func setProfileMode(_ m: ProfileMode) { shell.setProfileMode(m) }
    public func removeAppProfile(_ bundle: String) { shell.removeAppProfile(bundle) }
    /// The same confirmation window as the menu's.
    public func clear() {
        shell.confirmAndClear { [weak self] in self?.refreshExternal() }  // the "cannot save" row may change
    }
}

/// The settings window's height (docs/spec/macos-shell.md §9.2): one fixed comfortable size, clamped into the screen so a
/// small display never gets a window taller than its usable area.
public enum SettingsLayout {
    /// Frame height (content plus title bar) in points, a starting value for the device rounds (budget: 3 rounds), not
    /// measured against a reference. Measured on a Mac: the built-in display's usable height is 1074.5 pt
    /// (1710 x 1112) and the external one's 1409 pt, so 620 leaves room above and below on both.
    public static let preferredHeight: CGFloat = 620

    public static func frameHeight(visibleHeight: CGFloat) -> CGFloat {
        min(preferredHeight, visibleHeight)
    }
}

/// docs/spec/macos-shell.md §9.1: ⌘W closes the settings window. Command alone (⌘⇧W, ⌘⌥W, ⌃⌘W do not), matched on the
/// character like a menu key equivalent, so other layouts use the key that types w. The input method has no main menu, so
/// nothing else would catch it; ⌘Q stays unbound on purpose (quitting would stop the input method).
public func isCloseWindowShortcut(flags: NSEvent.ModifierFlags, charactersIgnoringModifiers: String?) -> Bool {
    flags.intersection([.command, .shift, .option, .control]) == .command && charactersIgnoringModifiers?.lowercased() == "w"
}

/// docs/spec/macos-shell.md §9.2: the settings window's frame moved vertically into its screen's usable area, up when it
/// hangs below (the Dock), down when it sticks out above (the menu bar). The window's height is capped to the area's, so
/// both never apply at once.
public func settingsFrame(_ frame: CGRect, clampedInto area: CGRect) -> CGRect {
    var r = frame
    if r.minY < area.minY { r.origin.y = area.minY }
    if r.maxY > area.maxY { r.origin.y = area.maxY - r.height }
    return r
}
