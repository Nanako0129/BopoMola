import AppKit
import Carbon.HIToolbox
import CShanjie
import os

/// R2 (docs/spec/macos-shell.md §6): messages are static strings and C ABI return codes only.
/// No other value is ever interpolated, `.public` is never used, and nothing else logs.
enum Log {
    static let subsystem = "com.nyanako.inputmethod.shanjie"
    static let shell = Logger(subsystem: subsystem, category: "shell")
}

/// The text client of one IMK controller (IMKTextInput in the app, a fake in the tests).
@MainActor
public protocol TextClient: AnyObject {
    var bundleIdentifier: String? { get }
    func insertText(_ text: String, replacementRange: NSRange)
    func setMarkedText(_ text: NSAttributedString, selectionRange: NSRange)
    // S4 left context (docs/spec/learning.md §2). NSTextInputClient documents
    // markedRange as {NSNotFound, 0} without marked text; real clients also report {insertion, 0}.
    func selectedRange() -> NSRange
    /// Move to a document-relative insertion point without replacing any text.
    /// False if the client cannot confirm that it moved.
    func moveCaret(to location: Int) -> Bool
    func markedRange() -> NSRange
    func attributedSubstring(from range: NSRange) -> NSAttributedString?
    /// docs/spec/macos-shell.md §8.3: the line rectangle of the composition (screen coordinates), `nil` if the
    /// client reports none.
    /// `cursor`: the composition cursor in UTF-16 units within the marked text.
    func lineRect(cursor: Int) -> NSRect?
    /// docs/spec/keys-and-composition.md §9.4: the insertion point's line rectangle when nothing is marked (`attributes(forCharacterIndex: 0,
    /// lineHeightRectangle:)` in the app), `nil` if the client reports none.
    func caretRect() -> NSRect?
    /// docs/spec/macos-shell.md §2.3, §8.1: the light or dark appearance of the view being typed into, `nil` if unknown.
    var appearance: NSAppearance? { get }
    /// docs/spec/macos-shell.md §8.1: the window level of the window being typed into (`IMKTextInput.windowLevel()` in the app),
    /// `nil` if unknown.
    var windowLevel: Int? { get }
}

extension TextClient {
    /// A client that cannot tell shows no hint.
    public func caretRect() -> NSRect? { nil }
    public func moveCaret(to location: Int) -> Bool { false }
    /// A client that cannot tell gets the default level.
    public var windowLevel: Int? { nil }
}

/// docs/spec/macos-shell.md §8.1: the window level of the candidate window and the 英/中 hint. At least `popUpMenu + 1` (McBopomofo's
/// value), and one above the client's window when that is higher, so a launcher or overlay that floats its text field at a high level
/// (a Spotlight-like search bar at `.screenSaver`) does not cover them. `IMKCandidates` and macSKK do the same (client + 1).
public enum PanelLevel {
    public static let base = Int(CGWindowLevelForKey(.popUpMenuWindow)) + 1
    /// The highest level a window can have; a client at or near it does not push the panel past it.
    static let maximum = Int(CGWindowLevelForKey(.maximumWindow))

    public static func above(client: Int?) -> Int {
        guard let client, client >= base else { return base }
        // Capped before the + 1: Int.max + 1 traps.
        return client >= maximum ? maximum : client + 1
    }
}

/// The 英/中 hint of the Shift toggle (docs/spec/keys-and-composition.md §9.4): its own small window, display only, never key.
@MainActor
public protocol ShiftHintPanel: AnyObject {
    /// Shows `text` above `lineRect` (screen coordinates), left edges aligned, for `SHIFT_HINT_SECONDS`, then fades it away.
    /// `level`: the window level to draw at (`PanelLevel.above(client:)`).
    func show(_ text: String, lineRect: NSRect, appearance: NSAppearance?, glassTint: Double, level: Int)
    /// Takes it away at once, before its time.
    func hide()
}

/// Where the 單按 Shift 切換中英 switch is kept (docs/spec/keys-and-composition.md §9.1): `nil` means never chosen, which is off
/// (docs/spec/english-mixed.md §10.1; it was on earlier).
@MainActor
public protocol ShiftToggleStore: AnyObject {
    var shiftToggle: Bool? { get set }
    /// The 用哪一側的 Shift choice (docs/spec/keys-and-composition.md §9.1): `both`, `right` or `left` (`ShiftTap.Side`); absent or unknown is `both`.
    var shiftSide: String? { get set }
}

/// The in-memory ShiftToggleStore.
@MainActor
public final class MemoryShiftToggleStore: ShiftToggleStore {
    public var shiftToggle: Bool?
    public var shiftSide: String?
    public init(_ shiftToggle: Bool? = nil, side: String? = nil) {
        self.shiftToggle = shiftToggle
        shiftSide = side
    }
}

/// The explanation window of the English defaults change (docs/spec/english-mixed.md §10.3): its own small
/// panel that never takes the typing app's keyboard focus but whose buttons can be clicked. The app target draws it.
@MainActor
public protocol EnglishNoticePanel: AnyObject {
    /// Whether the window is on screen.
    var isShown: Bool { get }
    /// Shows the window away from `caret` (screen coordinates, `nil` when unknown). `done(true)` is 打開設定, `done(false)` is 知道了
    /// or the close button; the window does not hide itself, the shell does.
    func show(caret: NSRect?, done: @escaping @MainActor (_ openSettings: Bool) -> Void)
    func hide()
}

/// Whether the explanation window is still owed (docs/spec/english-mixed.md §10.2, key `englishDefaultsNoticePending`): written by
/// the one-time reset in main.swift for a person who updated from an earlier version, cleared by a button or the close button.
@MainActor
public protocol EnglishNoticeStore: AnyObject {
    var pending: Bool { get set }
}

/// The in-memory EnglishNoticeStore.
@MainActor
public final class MemoryEnglishNoticeStore: EnglishNoticeStore {
    public var pending: Bool
    public init(_ pending: Bool = false) { self.pending = pending }
}

/// SHIFT_HINT_SECONDS (docs/spec/keys-and-composition.md §9.4): how long the 英/中 hint stays before it fades.
public let SHIFT_HINT_SECONDS: TimeInterval = 1.0

/// A display-only candidate list (an NSPanel in the app). It never receives keys.
@MainActor
public protocol CandidatePanel: AnyObject {
    /// `notes[i]`: the name shown beside `candidates[i]` (s3f), `nil` for none.
    /// `columns`: 0 for the collapsed single row, else the expanded grid's columns (docs/spec/macos-shell.md §8.1).
    /// `first`, `total`: the position of `candidates[0]` in the whole list and the list's length
    /// (the scroll indicator).
    /// `lineRect`: where the composition's line is (docs/spec/macos-shell.md §8.3), `nil` if unknown.
    /// `appearance`: the client's (docs/spec/macos-shell.md §2.3, §8.1), `nil` for the system's.
    /// `glassTint`: the 0...1 slider value (docs/spec/macos-shell.md §8.7), applied on every show, 0 included.
    /// `level`: the window level to draw at (`PanelLevel.above(client:)`), applied on every show.
    /// `vertical`: the core's `candidate_vertical` of this output (docs/spec/macos-shell.md §8.6.2, §8.6.4): 0
    /// horizontal, 1 the vertical candidate window (a single column of up to nine rows), 2 the vertical prediction row;
    /// `columns` is 0 for both. The panel draws what it is told and reads no setting.
    /// `keys`: the core's `candidate_keys` of this output (docs/spec/keys-and-composition.md §4.1.6): the numbered cells are labelled
    /// 1-9 (0) or with the letters that pick them (1).
    func show(_ candidates: [String], notes: [String?], selected: Int, columns: Int, first: Int, total: Int, vertical: Int, keys: Int,
              lineRect: NSRect?, appearance: NSAppearance?, glassTint: Double, level: Int)
    /// docs/spec/english-mixed.md §4.6: a one-line hint in the candidate window's place, drawn like the prediction row (`vertical` 2 when
    /// the vertical orientation is chosen, else 0) but without a number's room, an expand mark or a highlight. It is not a
    /// candidate: the session ignores a click on it. Replaces whatever was on screen without an animation; hidden by `hide()`
    /// like any other content.
    func showHint(_ text: String, vertical: Int, lineRect: NSRect?, appearance: NSAppearance?, glassTint: Double, level: Int)
    func hide()
    /// Re-applies the tint to what is on screen now, without a new `show` (the slider moved while the panel is up).
    func setGlassTint(_ glassTint: Double)
    /// A mouse click on a cell, by position in what `show` last received.
    var onSelect: ((Int) -> Void)? { get set }
}

/// The keyboard layout. Since docs/spec/macos-shell.md §7 it is chosen in the input
/// method's menu and kept in a `LayoutStore` under its raw value; Info.plist has a single input
/// mode, `<bundle ID>.zhuyin`, which maps to no layout.
extension InputMode {
    var layout: UInt32 {
        switch self {
        case .standard: 0
        case .eten: 1
        case .flypy: 2
        case .pinyin: 3
        }
    }
}

/// Where the chosen layout is kept (docs/spec/macos-shell.md §7): the raw value of an `InputMode`. The app keeps
/// it in its own UserDefaults (the Shanjie target); ShanjieKit and the tests only have the
/// in-memory store, so a test can never write the real preference.
@MainActor
public protocol LayoutStore: AnyObject {
    var layout: String? { get set }
    /// The 標點排列 choice (docs/spec/keys-and-composition.md §8.1): `apple`, `mcbopomofo`, or `pinyin` (`PunctLayout`); absent or unknown is `apple`.
    var punctLayout: String? { get set }
    /// Consume Shift+Enter after a commit (§7.1). Absent means off.
    var shiftEnterCommitOnly: Bool? { get set }
    /// Confirm composition and pass on a fresh outward arrow; absent means off.
    var compositionBoundaryNavigation: Bool? { get set }
}

/// The in-memory LayoutStore.
@MainActor
public final class MemoryLayoutStore: LayoutStore {
    public var layout: String?
    public var punctLayout: String?
    public var shiftEnterCommitOnly: Bool?
    public var compositionBoundaryNavigation: Bool?
    public init(_ layout: String? = nil, punctLayout: String? = nil) {
        self.layout = layout
        self.punctLayout = punctLayout
    }
}

/// Where the "avoid ranking sensitive words first" switch is kept (docs/spec/decoder.md §2.4):
/// `nil` means never chosen, which is on. The app keeps it in its own UserDefaults; ShanjieKit
/// and the tests only have the in-memory store, so a test can never write the real preference.
@MainActor
public protocol DemoteStore: AnyObject {
    var demote: Bool? { get set }
}

/// The in-memory DemoteStore.
@MainActor
public final class MemoryDemoteStore: DemoteStore {
    public var demote: Bool?
    public init(_ demote: Bool? = nil) { self.demote = demote }
}

/// Where the "即時預測" switch is kept (docs/spec/prediction.md §7): `nil` means never chosen, which is on.
/// Same arrangement as `DemoteStore`.
@MainActor
public protocol PredictionStore: AnyObject {
    var prediction: Bool? { get set }
    /// docs/spec/prediction.md §9.4: whether browsers hide the row for the first syllable; `nil` is off (it was on before Chrome 157 placed it right).
    var browserFirstSyllable: Bool? { get set }
}

/// The in-memory PredictionStore.
@MainActor
public final class MemoryPredictionStore: PredictionStore {
    public var prediction: Bool?
    public var browserFirstSyllable: Bool?
    public init(_ prediction: Bool? = nil, browserFirstSyllable: Bool? = nil) {
        self.prediction = prediction
        self.browserFirstSyllable = browserFirstSyllable
    }
}

@MainActor
public protocol SimplifiedOutputStore: AnyObject {
    var simplifiedOutput: Bool? { get set }
}

@MainActor
public final class MemorySimplifiedOutputStore: SimplifiedOutputStore {
    public var simplifiedOutput: Bool?
    public init(_ simplifiedOutput: Bool? = nil) { self.simplifiedOutput = simplifiedOutput }
}

/// Where the load mode is kept (docs/spec/c-abi.md §5.6, docs/spec/macos-shell.md §2.1): `"speed"` is speed first; `nil` (never chosen),
/// `"memory"` or anything else is memory first, the product default.
@MainActor
public protocol AssetModeStore: AnyObject {
    var assetMode: String? { get set }
}

@MainActor
public final class MemoryAssetModeStore: AssetModeStore {
    public var assetMode: String?
    public init(_ assetMode: String? = nil) { self.assetMode = assetMode }
}

/// Where the "可省略韻母" switch is kept (docs/spec/prediction.md §6): `nil` means never chosen, which is off.
/// Same arrangement as `PredictionStore`.
@MainActor
public protocol AbbreviationStore: AnyObject {
    var abbreviation: Bool? { get set }
}

/// The in-memory AbbreviationStore.
@MainActor
public final class MemoryAbbreviationStore: AbbreviationStore {
    public var abbreviation: Bool?
    public init(_ abbreviation: Bool? = nil) { self.abbreviation = abbreviation }
}

/// Where the "中英文之間自動加空格" switch is kept (docs/spec/english-mixed.md §9, §11): `nil` means never chosen, which is off.
@MainActor
public protocol SpacingStore: AnyObject {
    var spacing: Bool? { get set }
}

/// The in-memory SpacingStore.
@MainActor
public final class MemorySpacingStore: SpacingStore {
    public var spacing: Bool?
    public init(_ spacing: Bool? = nil) { self.spacing = spacing }
}

/// Where the "中英混打（實驗）" switch is kept (docs/spec/english-mixed.md §1.1, §11): `nil` means never chosen, which is on (docs/spec/english-mixed.md §1.1, §11;
/// it was off before). A saved value, either way, wins.
/// Same arrangement as `AbbreviationStore`.
@MainActor
public protocol EnglishStore: AnyObject {
    var english: Bool? { get set }
    var englishRawPreedit: Bool? { get set }
    /// Whether the letter of the Shift+letter that opens an English run is lower case (docs/spec/english-mixed.md §4.8); `nil` means never chosen, which is false.
    var englishLowerFirst: Bool? { get set }
    /// Whether an English word of the core's table takes its official writing (docs/spec/english-mixed.md §4.9); `nil` means never chosen, which is true.
    var englishOfficialCase: Bool? { get set }
    /// The words that stay as typed all the same: read back raw, exactly as stored, and filtered by `EnglishKeepLower.parse`; written as a whole, an
    /// empty list removing the value. R2: the user's own words.
    var englishKeepLower: Any? { get }
    func setEnglishKeepLower(_ words: [String])
    /// The choice under it (docs/spec/english-mixed.md §11): a key typed over the symbol already in its column is English
    /// (`ok`, `rust`, `gta6`). `nil` means never chosen, which is false (docs/spec/english-mixed.md §10.1; true earlier).
    var englishOverwrite: Bool? { get set }
    /// The choice next to it (docs/spec/english-mixed.md §11, default changed by zhen-revert): keys out of Zhuyin's column order,
    /// and a tone key that makes a syllable the lexicon lacks, are English. `nil` means never chosen, which is true.
    var englishKeyOrder: Bool? { get set }
    /// The choice before it (docs/spec/english-mixed.md §1.1, §3.2): a key in a column before a filled one is never English, so a
    /// hurried reversal stays Zhuyin. `nil` means never chosen, which is true.
    var englishReversalGuard: Bool? { get set }
}

/// The in-memory EnglishStore. `englishKeepLower` is whatever the test put there, so a malformed value can be tried.
@MainActor
public final class MemoryEnglishStore: EnglishStore {
    public var english: Bool?
    public var englishRawPreedit: Bool?
    public var englishLowerFirst: Bool?
    public var englishOfficialCase: Bool?
    public private(set) var englishKeepLower: Any?
    public var englishOverwrite: Bool?
    public var englishKeyOrder: Bool?
    public var englishReversalGuard: Bool?
    public init(_ english: Bool? = nil, overwrite: Bool? = nil, keyOrder: Bool? = nil, reversalGuard: Bool? = nil, rawPreedit: Bool? = nil, lowerFirst: Bool? = nil,
                officialCase: Bool? = nil, keepLower: Any? = nil) {
        self.english = english
        self.englishRawPreedit = rawPreedit
        self.englishLowerFirst = lowerFirst
        self.englishOfficialCase = officialCase
        self.englishKeepLower = keepLower
        self.englishOverwrite = overwrite
        self.englishKeyOrder = keyOrder
        self.englishReversalGuard = reversalGuard
    }
    public func setEnglishKeepLower(_ words: [String]) { englishKeepLower = words.isEmpty ? nil : words }
}

/// Where the 模糊輸入 flags are kept (docs/spec/decoder.md §6.1): bits 0-3 the four sound pairs, bit 4 the adjacent-key
/// slips, as `shanjie_engine_set_fuzzy`; `nil` means never chosen, which is 0 (all off). Same arrangement as `PredictionStore`.
/// The same store keeps the 變調與口語讀音 switch of the same settings section (docs/spec/decoder.md §6.6): `nil` means never chosen, which is on.
@MainActor
public protocol FuzzyStore: AnyObject {
    var fuzzyFlags: UInt32? { get set }
    var tone3Sandhi: Bool? { get set }
}

/// The in-memory FuzzyStore.
@MainActor
public final class MemoryFuzzyStore: FuzzyStore {
    public var fuzzyFlags: UInt32?
    public var tone3Sandhi: Bool?
    public init(_ fuzzyFlags: UInt32? = nil, tone3Sandhi: Bool? = nil) {
        self.fuzzyFlags = fuzzyFlags
        self.tone3Sandhi = tone3Sandhi
    }
}

/// Where the "部分符號使用半形" switch and its 27-bit symbol mask are kept (docs/spec/keys-and-composition.md §8.1):
/// `halfPunct` `nil` means never chosen (off); `halfPunctMask` `nil` means never chosen (`CoreEngine.halfPunctDefaultMask`). It also keeps
/// 用 Ctrl 打全形標點 (docs/spec/keys-and-composition.md §4.1.1): `ctrlPunct` `nil` means never chosen (off). And 空白鍵 (§4.1.4):
/// `spaceBehavior` is a `SpaceBehavior` raw value, `nil` or unknown means the rules as they are. And the ` key (§4.1.5): `backtickKey` is a
/// `BacktickKey` raw value; `nil` or unknown, `symbolMenu` decides, the on/off preference of earlier versions, which is still written for them.
/// And 圈選加詞 (§4.1.7): `userWordMarking` `nil` means never chosen (off).
@MainActor
public protocol HalfPunctStore: AnyObject {
    var halfPunct: Bool? { get set }
    var halfPunctMask: UInt32? { get set }
    var ctrlPunct: Bool? { get set }
    var symbolMenu: Bool? { get set }
    var backtickKey: String? { get set }
    var spaceBehavior: String? { get set }
    var userWordMarking: Bool? { get set }
}

/// The in-memory HalfPunctStore.
@MainActor
public final class MemoryHalfPunctStore: HalfPunctStore {
    public var halfPunct: Bool?
    public var halfPunctMask: UInt32?
    public var ctrlPunct: Bool?
    public var symbolMenu: Bool?
    public var backtickKey: String?
    public var spaceBehavior: String?
    public var userWordMarking: Bool?
    public init(halfPunct: Bool? = nil, halfPunctMask: UInt32? = nil, ctrlPunct: Bool? = nil, symbolMenu: Bool? = nil, backtickKey: String? = nil,
                spaceBehavior: String? = nil, userWordMarking: Bool? = nil) {
        self.halfPunct = halfPunct
        self.halfPunctMask = halfPunctMask
        self.ctrlPunct = ctrlPunct
        self.symbolMenu = symbolMenu
        self.backtickKey = backtickKey
        self.spaceBehavior = spaceBehavior
        self.userWordMarking = userWordMarking
    }
}

/// ` 鍵 (docs/spec/keys-and-composition.md §4.1.5): `code` is `set_backtick_key`'s value; the symbol menu, a setting of its own, comes before it.
extension BacktickKey {
    var code: UInt32 {
        switch self {
        case .symbols: 0
        case .dot: 1
        case .leader: 2
        }
    }
}

/// 空白鍵 (docs/spec/keys-and-composition.md §4.1.4): what a plain Space does on a composition. Stored by raw value; `code` is the C ABI's value.
extension SpaceBehavior {
    var code: UInt32 {
        switch self {
        case .original: 0
        case .commit: 1
        case .compose: 2
        }
    }
}

/// 選字鍵 (docs/spec/keys-and-composition.md §4.1.6): `code` is `set_selection_keys`'s value.
extension SelectionKeys {
    var code: UInt32 {
        switch self {
        case .digits: 0
        case .asdf: 1
        }
    }
}

/// Where the "動漫與遊戲詞" switch is kept (docs/spec/lexicon-and-packs.md §4.1, §4.2): `nil` means never chosen, which is on. Same arrangement as `PredictionStore`.
@MainActor
public protocol AcgPackStore: AnyObject {
    var acgPack: Bool? { get set }
}

/// The in-memory AcgPackStore.
@MainActor
public final class MemoryAcgPackStore: AcgPackStore {
    public var acgPack: Bool?
    public init(_ acgPack: Bool? = nil) { self.acgPack = acgPack }
}

/// Where the "經典台詞" switch is kept (docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2): `nil` means never chosen, which is **off**
/// (the opposite of `AcgPackStore`: the quote pack ships off).
@MainActor
public protocol QuotePackStore: AnyObject {
    var quotePack: Bool? { get set }
}

/// The in-memory QuotePackStore.
@MainActor
public final class MemoryQuotePackStore: QuotePackStore {
    public var quotePack: Bool?
    public init(_ quotePack: Bool? = nil) { self.quotePack = quotePack }
}

/// Where the "資訊與 AI 詞" switch is kept (docs/spec/lexicon-and-packs.md §4.2, §4.3): `nil` means never chosen, which is on. Same arrangement as `AcgPackStore`.
@MainActor
public protocol ItPackStore: AnyObject {
    var itPack: Bool? { get set }
}

/// The in-memory ItPackStore.
@MainActor
public final class MemoryItPackStore: ItPackStore {
    public var itPack: Bool?
    public init(_ itPack: Bool? = nil) { self.itPack = itPack }
}

/// Where the "美妝與保養詞" switch is kept (docs/spec/lexicon-and-packs.md §4.2, §8.3): `nil` means never chosen, which is on. Same arrangement as `ItPackStore`.
@MainActor
public protocol BeautyPackStore: AnyObject {
    var beautyPack: Bool? { get set }
}

/// The in-memory BeautyPackStore.
@MainActor
public final class MemoryBeautyPackStore: BeautyPackStore {
    public var beautyPack: Bool?
    public init(_ beautyPack: Bool? = nil) { self.beautyPack = beautyPack }
}

/// Where the "迷因與實況用語" switch is kept (docs/spec/lexicon-and-packs.md §4.2, §9.3): `nil` means never chosen, which is on. Same arrangement as `BeautyPackStore`.
@MainActor
public protocol MemePackStore: AnyObject {
    var memePack: Bool? { get set }
}

/// The in-memory MemePackStore.
@MainActor
public final class MemoryMemePackStore: MemePackStore {
    public var memePack: Bool?
    public init(_ memePack: Bool? = nil) { self.memePack = memePack }
}

/// Where the "醫學與藥品詞" switch is kept (docs/spec/lexicon-and-packs.md §4.2): `nil` means never chosen, which is **off** (like `QuotePackStore`, unlike the beauty and meme stores).
@MainActor
public protocol MedicalPackStore: AnyObject {
    var medicalPack: Bool? { get set }
}

/// The in-memory MedicalPackStore.
@MainActor
public final class MemoryMedicalPackStore: MedicalPackStore {
    public var medicalPack: Bool?
    public init(_ medicalPack: Bool? = nil) { self.medicalPack = medicalPack }
}

/// Where the "法律與法規詞" switch is kept (docs/spec/lexicon-and-packs.md §4.2): `nil` means never chosen, which is **off**, like `MedicalPackStore`.
@MainActor
public protocol LegalPackStore: AnyObject {
    var legalPack: Bool? { get set }
}

/// The in-memory LegalPackStore.
@MainActor
public final class MemoryLegalPackStore: LegalPackStore {
    public var legalPack: Bool?
    public init(_ legalPack: Bool? = nil) { self.legalPack = legalPack }
}

/// Where the "命理與占星詞" switch is kept (docs/spec/lexicon-and-packs.md §4.2): `nil` means never chosen, which is **off**, like `LegalPackStore`.
@MainActor
public protocol AstroPackStore: AnyObject {
    var astroPack: Bool? { get set }
}

/// The in-memory AstroPackStore.
@MainActor
public final class MemoryAstroPackStore: AstroPackStore {
    public var astroPack: Bool?
    public init(_ astroPack: Bool? = nil) { self.astroPack = astroPack }
}

/// Where the "動畫迷因台詞" switch is kept (docs/spec/lexicon-and-packs.md §4.2): `nil` means never chosen, which is **off**, like `AstroPackStore`.
@MainActor
public protocol AcgmemePackStore: AnyObject {
    var acgmemePack: Bool? { get set }
}

/// The in-memory AcgmemePackStore.
@MainActor
public final class MemoryAcgmemePackStore: AcgmemePackStore {
    public var acgmemePack: Bool?
    public init(_ acgmemePack: Bool? = nil) { self.acgmemePack = acgmemePack }
}

/// Where the candidate glass tint slider is kept (docs/spec/macos-shell.md §8.7): 0...1,
/// `nil` means never set, which is 0 (no tint). Same arrangement as `DemoteStore`.
@MainActor
public protocol GlassTintStore: AnyObject {
    var glassTint: Double? { get set }
}

/// The in-memory GlassTintStore.
@MainActor
public final class MemoryGlassTintStore: GlassTintStore {
    public var glassTint: Double?
    public init(_ glassTint: Double? = nil) { self.glassTint = glassTint }
}

/// Where the "候選窗方向" choice is kept (docs/spec/macos-shell.md §8.6.1): `true` is the vertical window, `nil`
/// means never set, which is horizontal. Same arrangement as `GlassTintStore`. It also keeps 從游標右側選字
/// (docs/spec/keys-and-composition.md §6.1): `nil` means never set, which is off. And 選字鍵 (§4.1.6): `selectionKeys` is a
/// `SelectionKeys` raw value, `nil` or unknown means the digits.
@MainActor
public protocol CandidateOrientationStore: AnyObject {
    var candidateVertical: Bool? { get set }
    var candidateForward: Bool? { get set }
    var selectionKeys: String? { get set }
}

/// The in-memory CandidateOrientationStore.
@MainActor
public final class MemoryCandidateOrientationStore: CandidateOrientationStore {
    public var candidateVertical: Bool?
    public var candidateForward: Bool?
    public var selectionKeys: String?
    public init(_ candidateVertical: Bool? = nil, candidateForward: Bool? = nil, selectionKeys: String? = nil) {
        self.candidateVertical = candidateVertical
        self.candidateForward = candidateForward
        self.selectionKeys = selectionKeys
    }
}

/// Where the "語意校正" switch is kept (docs/spec/semantic-rerank.md §8.2): `nil` means never chosen, which is on
/// (docs/spec/semantic-rerank.md §1.2).
/// Same arrangement as `PredictionStore`. `rerankLevel` is the strength (docs/spec/semantic-rerank.md §8.2): the raw
/// value of a `RerankLevel`; `nil` or any other string is standard, like `ProfileModeStore`.
@MainActor
public protocol RerankStore: AnyObject {
    var rerank: Bool? { get set }
    var rerankLevel: String? { get set }
}

/// The in-memory RerankStore.
@MainActor
public final class MemoryRerankStore: RerankStore {
    public var rerank: Bool?
    public var rerankLevel: String?
    public init(_ rerank: Bool? = nil, level: String? = nil) {
        self.rerank = rerank
        rerankLevel = level
    }
}

/// 標點排列 (docs/spec/keys-and-composition.md §8.1): stored by raw value; `code` is the C ABI's `set_punct_layout` value.
extension PunctLayout {
    var code: UInt32 {
        switch self {
        case .apple: return 0
        case .mcbopomofo: return 1
        case .pinyin: return 3
        }
    }
}

/// 語意校正的強度 (docs/spec/semantic-rerank.md §8.2): stored by raw value; `code` is the C ABI's level, fixed per case.
extension RerankLevel {
    var code: UInt32 {
        switch self {
        case .conservative: return 0
        case .standard: return 1
        case .aggressive: return 2
        }
    }
}

/// One job's token, returned by `RerankRunner.run` (docs/spec/keys-and-composition.md §7.3). The shell keeps it as its running state
/// and hands it back to `wait`; a runner subclasses it to find the job again. Compared with `===`, never by address.
@MainActor
open class RerankHandle {
    public init() {}
}

/// Runs a rerank job off the main thread (docs/spec/semantic-rerank.md §8.1): `job.run()` on another thread, then `done` with its code on the
/// main thread. The app passes `QueueRerankRunner`; the tests pass runners they complete by hand.
@MainActor
public protocol RerankRunner: AnyObject {
    func run(_ job: RerankJob, done: @escaping @MainActor @Sendable (Int32) -> Void) -> RerankHandle

    /// Enter's bounded wait (docs/spec/keys-and-composition.md §7.3): blocks the calling (main) thread until `deadline` for the
    /// job `handle` names, and returns its code only after that job's `run()` returned; `nil` when the deadline came first. The
    /// job's `done` is still called afterwards (the shell makes that late call a no-op).
    func wait(_ handle: RerankHandle, until deadline: DispatchTime) -> Int32?
}

/// The wait object of one job of `QueueRerankRunner`: the queue's block signals it once, after the code is in the box (so a
/// woken waiter always finds the code). One per job, never shared, so a signal left by a job nobody waited for cannot end the
/// next wait early. Holds no pointer, only the semaphore and the code.
private final class RerankWaiter: Sendable {
    let signal = DispatchSemaphore(value: 0)
    /// `OSAllocatedUnfairLock` (macOS 13) rather than Synchronization's `Mutex` (macOS 15), for the macOS 14 port.
    let code = OSAllocatedUnfairLock<Int32?>(initialState: nil)
}

private final class QueueRerankHandle: RerankHandle {
    let waiter: RerankWaiter
    init(_ waiter: RerankWaiter) { self.waiter = waiter }
}

/// The app's runner: one serial `.userInitiated` queue with a fixed label (the user is waiting at the composition for the result:
/// at `.utility`, with every core busy, a job's queueing plus compute grew from about 50 ms to over 2 s and none reached the screen,
/// mac-rerank-latency 2026-11-23). The closure holds the job wrapper (never its
/// pointer) until run returns. Two orderings put the run before the main-thread apply (RerankJob invariant 2): the code comes
/// back through `DispatchQueue.main.async`, or the main thread is woken by this job's semaphore, which is signalled only after
/// `run()` returned (Enter's bounded wait, `wait(_:until:)`, docs/spec/keys-and-composition.md §7.3). The main thread otherwise never waits for the queue.
public final class QueueRerankRunner: RerankRunner {
    private let queue = DispatchQueue(label: "com.nyanako.inputmethod.shanjie.rerank", qos: .userInitiated)

    public init() {}

    public func run(_ job: RerankJob, done: @escaping @MainActor @Sendable (Int32) -> Void) -> RerankHandle {
        let waiter = RerankWaiter()
        queue.async {
#if SHANJIE_TIMING
            Timing.shared.record(4, job.timingSeq)
#endif
            let code = job.run()
#if SHANJIE_TIMING
            Timing.shared.record(5, job.timingSeq, UInt64(UInt32(bitPattern: code)))
#endif
            waiter.code.withLock { $0 = code }  // before the signal
            waiter.signal.signal()
            DispatchQueue.main.async { done(code) }
        }
        return QueueRerankHandle(waiter)
    }

    public func wait(_ handle: RerankHandle, until deadline: DispatchTime) -> Int32? {
        guard let waiter = (handle as? QueueRerankHandle)?.waiter, waiter.signal.wait(timeout: deadline) == .success else { return nil }
        return waiter.code.withLock { $0 }
    }
}

/// Runs a prediction row job off the main thread (docs/spec/macos-shell.md §14.2): `job.run()` on another thread, then `done` with its code on the main thread.
/// The app passes `QueuePredRunner`; the tests pass a runner they complete by hand. One job at a time is the shell's rule (`Shell.enqueuePred`), not the runner's.
@MainActor
public protocol PredRunner: AnyObject {
    func run(_ job: PredJob, done: @escaping @MainActor @Sendable (Int32) -> Void)
}

/// The app's prediction runner: its own serial queue (never behind a rerank job, which takes about 50 ms), `.userInteractive` because the person is looking at
/// the row they typed for. The closure holds the job wrapper, never its pointer, until run returns; the code comes back through `DispatchQueue.main.async`, which orders the
/// background run before the main-thread apply (`PredJob` invariant 2).
public final class QueuePredRunner: PredRunner {
    private let queue = DispatchQueue(label: "com.nyanako.inputmethod.shanjie.prediction", qos: .userInteractive)

    public init() {}

    public func run(_ job: PredJob, done: @escaping @MainActor @Sendable (Int32) -> Void) {
        queue.async {
            let code = job.run()
            DispatchQueue.main.async { done(code) }
        }
    }
}

/// Where the profile mode is kept (docs/spec/macos-shell.md §5.2): the raw value of a `ProfileMode`; `nil` or any other string is
/// `auto`. Same arrangement as `LayoutStore`.
@MainActor
public protocol ProfileModeStore: AnyObject {
    var profileMode: String? { get set }
}

/// The in-memory ProfileModeStore.
@MainActor
public final class MemoryProfileModeStore: ProfileModeStore {
    public var profileMode: String?
    public init(_ profileMode: String? = nil) { self.profileMode = profileMode }
}

/// Where the per-app choices are kept (docs/spec/macos-shell.md §5.2): bundle ID to `chat` or `formal`, only for apps the user
/// switched from the menu. Read back raw, exactly as stored, and filtered entry by entry by `AppProfiles.parse`; written as a
/// whole, an empty dictionary removing the value. Same arrangement as `LayoutStore` otherwise.
@MainActor
public protocol AppProfileStore: AnyObject {
    var appProfiles: Any? { get }
    func setAppProfiles(_ profiles: [String: String])
}

/// The in-memory AppProfileStore. `appProfiles` is whatever the test put there, so a malformed value can be tried.
@MainActor
public final class MemoryAppProfileStore: AppProfileStore {
    public private(set) var appProfiles: Any?
    public init(_ appProfiles: Any? = nil) { self.appProfiles = appProfiles }
    public func setAppProfiles(_ profiles: [String: String]) { appProfiles = profiles.isEmpty ? nil : profiles }
}

/// The stored per-app choices, converted both ways (docs/spec/macos-shell.md §5.2).
@MainActor
public enum AppProfiles {
    /// Entry by entry: a root that is not a dictionary is empty; only a non-empty string key with the string value `chat` or
    /// `formal` (`ProfileMode`'s raw values, the one string table) is kept, and any other entry is skipped without affecting the
    /// valid ones (a whole-dictionary cast would drop them all, and the next write would erase them). A key longer than the window's remove
    /// command may carry is skipped too: it could be shown but never removed. The number of entries has no limit: one left
    /// out here would be gone for good at the next write (`SettingsHost.fitted` limits what the window is sent).
    public static func parse(_ raw: Any?) -> [String: UInt32] {
        guard let dict = raw as? [AnyHashable: Any] else { return [:] }
        var out: [String: UInt32] = [:]
        for (key, value) in dict {
            guard let bundle = key.base as? String, (1...SettingsCommand.maxBundleLength).contains(bundle.utf8.count),
                  let mode = (value as? String).flatMap(ProfileMode.init(rawValue:)) else { continue }
            switch mode {
            case .chat: out[bundle] = Shell.chat
            case .formal: out[bundle] = Shell.formal
            case .auto: continue
            }
        }
        return out
    }

    /// What `parse` reads back.
    static func stored(_ profiles: [String: UInt32]) -> [String: String] {
        profiles.mapValues { ($0 == Shell.chat ? ProfileMode.chat : ProfileMode.formal).rawValue }
    }
}

/// Process-wide state: the single engine (about 240 MB each, so never two at once), the single
/// candidate panel and the page it shows, and which session owns the composition (docs/spec/macos-shell.md §2.2).
/// All calls happen on the main thread.
@MainActor
public final class Shell {
    /// Built-in chat apps (docs/spec/macos-shell.md §6); every other app gets the formal profile, unless the user switched it
    /// (docs/spec/macos-shell.md §5.4). A bundle ID is never passed to the core or logged; it is stored only for an
    /// app the user switched from the menu (`appProfiles`).
    static let chatApps: Set<String> = [
        "com.hnc.Discord", "jp.naver.line.mac", "com.apple.MobileSMS", "com.tinyspeck.slackmacgap",
        "ru.keepcoder.Telegram", "com.tdesktop.Telegram", "net.whatsapp.WhatsApp", "com.facebook.archon",
    ]
    static let chat: UInt32 = 0, formal: UInt32 = 1

    /// Chromium browsers (docs/spec/prediction.md §9.3): on Chrome 156 and earlier Google Docs answers an input method's first
    /// rectangle query with the view's origin, so with `browserFirstSyllableOn` (off by default since Chrome 157 places it right)
    /// the prediction row is not shown for the first syllable there. Crest and Aside were added with bundle IDs read off a machine.
    static let browserApps: Set<String> = [
        "com.google.Chrome", "com.google.Chrome.beta", "com.google.Chrome.dev", "com.google.Chrome.canary",
        "org.chromium.Chromium",
        "com.microsoft.edgemac", "com.microsoft.edgemac.Beta", "com.microsoft.edgemac.Dev", "com.microsoft.edgemac.Canary",
        "com.brave.Browser", "com.brave.Browser.beta", "com.brave.Browser.nightly",
        "company.thebrowser.Browser", "com.vivaldi.Vivaldi", "com.operasoftware.Opera", "com.operasoftware.OperaGX",
        "com.pauldavis.crest", "at.studio.AsideBrowser",
    ]

    /// docs/spec/prediction.md §9.2: at most one syllable on screen, a run of zhuyin symbols and tones counting as one and
    /// every other character as one ("ㄘㄜ", "測" and "" are; "測ㄕ" is not).
    static func singleSyllable(_ preedit: String, unfinished: NSRange? = nil) -> Bool {
        var text = preedit
        if let unfinished, unfinished.length > 0, let range = Range(unfinished, in: text) {
            // A core-reported unfinished unit counts once, even when raw-key display shows several letters.
            text.replaceSubrange(range, with: "字")
        }
        var count = 0
        var inZhuyin = false
        for u in text.unicodeScalars {
            let zhuyin: Bool
            switch u.value {
            case 0x3105...0x3129, 0x02CA, 0x02C7, 0x02CB, 0x02D9: zhuyin = true
            default: zhuyin = false
            }
            if !zhuyin || !inZhuyin { count += 1 }
            if count > 1 { return false }
            inZhuyin = zhuyin
        }
        return true
    }

    /// The one place the profile is decided (docs/spec/macos-shell.md §5.1). `auto`: no bundle ID is formal, as before; then the
    /// user's choice for the app; then `chatApps`.
    static func profile(bundle: String?, mode: ProfileMode, overrides: [String: UInt32]) -> UInt32 {
        switch mode {
        case .chat: return chat
        case .formal: return formal
        case .auto:
            guard let bundle, !bundle.isEmpty else { return formal }
            return overrides[bundle] ?? (chatApps.contains(bundle) ? chat : formal)
        }
    }

    private let resources: URL
    private let simplifiedOutputStore: SimplifiedOutputStore
    private(set) var simplifiedOutputOn: Bool
    /// The 速度優先 switch (docs/spec/c-abi.md §5.6): the load mode every engine built from now on is created with.
    private let assetModeStore: AssetModeStore
    private(set) var speedFirstOn: Bool
    /// `speedFirstOn` as the C ABI's mode value.
    var assetModeCode: UInt32 { speedFirstOn ? 1 : 0 }
    /// Whether the first engine's ASSET-MODE line (site=startup) has been written; later ones say site=rebuild.
    private var assetModeReported = false
    private enum SimplifiedConverterState {
        case unloaded
        case loaded(SimplifiedConverter)
        case failed
    }
    private var simplifiedConverterState: SimplifiedConverterState = .unloaded
    /// Test hook: number of times `SimplifiedConverter(resources:)` was attempted (`SEC-3B-08`).
    private(set) var simplifiedLoadAttempts = 0
    /// Test hooks for `SimplifiedConverterState` transitions (`SEC-3B-08`).
    var isSimplifiedConverterLoaded: Bool {
        if case .loaded = simplifiedConverterState { return true }
        return false
    }
    var isSimplifiedConverterFailed: Bool {
        if case .failed = simplifiedConverterState { return true }
        return false
    }

    private func loadSimplifiedConverter() -> SimplifiedConverter? {
        switch simplifiedConverterState {
        case .loaded(let converter):
            return converter
        case .failed:
            return nil
        case .unloaded:
            simplifiedLoadAttempts += 1
            do {
                let converter = try SimplifiedConverter(resources: resources)
                simplifiedConverterState = .loaded(converter)
                return converter
            } catch {
                Log.shell.error("could not load Simplified Chinese output tables")
                simplifiedConverterState = .failed
                return nil
            }
        }
    }
    /// s3e: the converted system punctuation table, `nil` when unavailable (the core keeps its own).
    private let punctuation: String?
    /// s3f: Apple's punctuation names; empty when unavailable (candidates show without names).
    private let names: [String: String]
    private let layoutStore: LayoutStore
    private let demoteStore: DemoteStore
    /// sw: whether the core's demotion table applies (default on); sent to every engine `build()` makes.
    private(set) var demoteOn = true
    private let predictionStore: PredictionStore
    /// V3: whether the prediction row is computed (default on); sent to every engine `build()` makes.
    private(set) var predictionOn = true
    /// docs/spec/prediction.md §9.4: hide the passive prediction row for the first syllable in `browserApps` (default off; for Chrome 156 and earlier).
    private(set) var browserFirstSyllableOn = false
    private let abbreviationStore: AbbreviationStore
    /// docs/spec/prediction.md §6: the abbreviation composer (default off); sent to every engine `build()` makes, next to the prediction switch.
    private(set) var abbreviationOn = false
    /// Whether the abbreviation switch is offered at all (menu item, settings toggle). The app passes `shipsAbbreviation`. Hidden
    /// means always off; the stored value is neither read nor written.
    public let showsAbbreviation: Bool
    /// What the app passes as `showsAbbreviation`: the switch is offered (default off), with the key-order composer, the fixed R3
    /// cuts and the mixed row of docs/spec/prediction.md §6. The macOS shell never turns the candidate length cap on (§7: iOS only).
    public static let shipsAbbreviation = true
    private let spacingStore: SpacingStore
    /// cjk-spacing: space between Han and ASCII letters or digits in the text the shell commits (default off).
    private(set) var spacingOn = false
    private let englishStore: EnglishStore
    /// zhen-mixed: the experimental English window (default on since docs/spec/english-mixed.md §1.1, §11; absent in the store is on, a saved off stays off); sent to every engine `build()` makes. Unlike the abbreviation
    /// switch it ships (the app shows it).
    private(set) var englishOn = false
    private(set) var englishRawPreeditOn = false
    private(set) var englishLowerFirstOn = false
    /// docs/spec/english-mixed.md §4.9 (default true: `UserDefaults` key `englishOfficialCase`, absent is true); sent to every engine `setUp` gets.
    private(set) var englishOfficialCaseOn = true
    /// In lower case, in order (`UserDefaults` key `englishKeepLower`, absent is none); sent to every engine `setUp` gets. R2: never logged.
    private(set) var englishKeepLower: [String] = []
    /// docs/spec/english-mixed.md §11: whether a key typed over the symbol already in its column is English (default false since
    /// docs/spec/english-mixed.md §10.1: `UserDefaults` key `englishOverwrite`, absent is false); sent to every
    /// engine `build()` makes. Only matters while `englishOn`.
    private(set) var englishOverwriteOn = false
    /// docs/spec/english-mixed.md §11 with zhen-revert's default: whether keys out of Zhuyin's column order, and a tone key that makes a
    /// syllable the lexicon lacks, are English (default true: `UserDefaults` key `englishKeyOrder`, absent is true, a saved false stays
    /// false); sent to every engine `build()` makes. Only matters while `englishOn`.
    private(set) var englishKeyOrderOn = true
    /// docs/spec/english-mixed.md §1.1, §3.2: whether a key in a column before a filled one is never English (default true: `UserDefaults` key
    /// `englishReversalGuard`, absent is true); sent to every engine `build()` makes. Only matters while `englishOn`.
    private(set) var englishReversalGuardOn = true
    private let fuzzyStore: FuzzyStore
    /// docs/spec/decoder.md §6.1: the 模糊輸入 flags (default 0, all off; bits as `shanjie_engine_set_fuzzy`); sent to every engine
    /// `build()` makes. Only the bits the core knows are kept.
    private(set) var fuzzyFlags: UInt32 = 0
    /// What `build()` sent to each engine it made, in order (test hook, like `rerankSent`).
    private(set) var fuzzySent: [UInt32] = []
    /// docs/spec/decoder.md §6.6: the 變調與口語讀音 switch (default true: `UserDefaults` key `tone3Sandhi`, absent is true); sent to every engine `build()` makes.
    private(set) var tone3On = true
    /// What `build()` sent to each engine it made, in order (test hook, like `fuzzySent`).
    private(set) var tone3Sent: [Bool] = []
    private let acgPackStore: AcgPackStore
    /// The ACG word pack (default on): a layer over the always-on lexicon that is fixed when the engine is created, so a change builds another engine
    /// (in the background, sharing the lexicon and the models: only the layer is built).
    private(set) var acgPackOn = true
    /// The pack's source date for the grey menu line (docs/spec/lexicon-and-packs.md §4.5): `latest_source_revision` of `Resources/packs/acg.json`
    /// as a UTC date, read once at init. `nil` (file or field missing or unreadable) means no line.
    let acgDataDate: String?
    private let quotePackStore: QuotePackStore
    /// The classic quote pack (default off, docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2): a bit of the same packs mask as the ACG pack, so a change rebuilds the engine too.
    private(set) var quotePackOn = false
    private let itPackStore: ItPackStore
    /// The IT+AI word pack (default on, docs/spec/lexicon-and-packs.md §4.2, §4.3): a layer over the lexicon like the ACG pack, so a change builds another engine.
    private(set) var itPackOn = true
    private let beautyPackStore: BeautyPackStore
    /// The beauty and skincare word pack (default on, docs/spec/lexicon-and-packs.md §4.2, §8.3): a layer over the lexicon like the IT pack, so a change builds another engine.
    private(set) var beautyPackOn = true
    private let memePackStore: MemePackStore
    /// The meme and livestream slang pack (default on, docs/spec/lexicon-and-packs.md §4.2, §9.3): a layer over the lexicon like the beauty pack, so a change builds another engine.
    private(set) var memePackOn = true
    private let medicalPackStore: MedicalPackStore
    /// The medical and drug-name pack (default off, docs/spec/lexicon-and-packs.md §4.2): a bit of the same packs mask, so a change builds another engine. Before the legal pack in the settings order.
    private(set) var medicalPackOn = false
    private let legalPackStore: LegalPackStore
    /// The law and regulation pack (default off, docs/spec/lexicon-and-packs.md §4.2): a bit of the same packs mask, so a change builds another engine. Before the astro pack in the settings order.
    private(set) var legalPackOn = false
    private let astroPackStore: AstroPackStore
    /// The astrology and divination pack (default off, docs/spec/lexicon-and-packs.md §4.2): a bit of the same packs mask, so a change builds another engine. Before the anime meme quote pack in the settings order.
    private(set) var astroPackOn = false
    private let acgmemePackStore: AcgmemePackStore
    /// The anime meme quote pack (default off, docs/spec/lexicon-and-packs.md §4.2, §13): a bit of the same packs mask, so a change builds another engine. Last in the settings order.
    private(set) var acgmemePackOn = false
    /// The packs in the settings order: mask bit, file in the packs directory, menu title. `packMask`, the missing-file check and the menu line all read this.
    private static let packTable: [(bit: UInt32, file: String, title: String)] = [
        (CoreEngine.packACG, "acg-add.tsv", MenuEntry.Text.acgPack),
        (CoreEngine.packQuotes, "quotes-add.tsv", MenuEntry.Text.quotePack),
        (CoreEngine.packIT, "it-add.tsv", MenuEntry.Text.itPack),
        (CoreEngine.packBeauty, "beauty-add.tsv", MenuEntry.Text.beautyPack),
        (CoreEngine.packMeme, "meme-add.tsv", MenuEntry.Text.memePack),
        (CoreEngine.packMedical, "medical-add.tsv", MenuEntry.Text.medicalPack),
        (CoreEngine.packLegal, "legal-add.tsv", MenuEntry.Text.legalPack),
        (CoreEngine.packAstro, "astro-add.tsv", MenuEntry.Text.astroPack),
        (CoreEngine.packAcgmeme, "acgmeme-add.tsv", MenuEntry.Text.acgmemePack),
    ]
    /// The mask `build()` passes to `shanjie_engine_new_packs`: one bit per switch that is on. The quote switch never chosen is off and the
    /// IT, beauty and meme switches never chosen are on and the medical, legal, astro and anime meme quote ones are off, so an app that never touched any builds with the ACG, IT, meme and beauty bits (29).
    var packMask: UInt32 { (acgPackOn ? CoreEngine.packACG : 0) | (quotePackOn ? CoreEngine.packQuotes : 0) | (itPackOn ? CoreEngine.packIT : 0) | (memePackOn ? CoreEngine.packMeme : 0) | (beautyPackOn ? CoreEngine.packBeauty : 0) | (medicalPackOn ? CoreEngine.packMedical : 0) | (legalPackOn ? CoreEngine.packLegal : 0) | (astroPackOn ? CoreEngine.packAstro : 0) | (acgmemePackOn ? CoreEngine.packAcgmeme : 0) }
    /// The pack bits the current engine was really built with (docs/spec/lexicon-and-packs.md §4.2, §4.3): `packMask` when that build worked, less the bits
    /// whose file is missing (the core loads nothing for them); 0 after the pack-less retry and 0 with no engine. The menu's 已開啟的詞包 section reads this, never the stored choices.
    private(set) var loadedPackMask: UInt32 = 0
    /// The names of the loaded packs in the settings order, one line each in the menu's 已開啟的詞包 section.
    var loadedPackTitles: [String] {
        Shell.packTable.compactMap { loadedPackMask & $0.bit != 0 ? $0.title : nil }
    }
    private let shiftToggleStore: ShiftToggleStore
    /// docs/spec/keys-and-composition.md §9.1: a lone Shift tap switches between Chinese and English (default off since
    /// docs/spec/english-mixed.md §10.1). Off: `flagsChanged` is not handled, the states below are cleared and the
    /// core is back to `set_ascii(0)`.
    private(set) var shiftToggleOn = false
    let shiftHint: ShiftHintPanel?
    let englishNoticeStore: EnglishNoticeStore
    let englishNotice: EnglishNoticePanel?
    /// docs/spec/english-mixed.md §10.3: the next keyDown of any session shows the window. Process-wide, so the order of one app's
    /// deactivate and the next app's activate does not matter. Set by `Session.activate` while the store says pending; cleared when the
    /// window is shown; the window's buttons clear the store itself.
    var englishNoticeArmed = false
    /// Set by the app: opens the settings window on the 選字 page (the notice's 打開設定 button).
    public var onOpenCandidateSettings: (() -> Void)?
    /// Holds the chosen side too (`ShiftTap.side`): read from the store at start, kept when the toggle rebuilds it, changed by `setShiftSide`.
    var shiftTap = ShiftTap()
    /// docs/spec/keys-and-composition.md §9.1: which Shift key's lone tap switches (default both).
    public var shiftSide: ShiftTap.Side { shiftTap.side }
    /// docs/spec/keys-and-composition.md §8.1: the punctuation layout (default Apple Zhuyin's); sent to every engine `build()` makes and on every change.
    public private(set) var punctLayout = PunctLayout.apple
    private let halfPunctStore: HalfPunctStore
    /// docs/spec/keys-and-composition.md §8.1: whether selected symbol keys send half-width characters directly (default off); sent to every engine `setUp` configures.
    public private(set) var halfPunctOn = false
    /// 用 Ctrl 打全形標點 (docs/spec/keys-and-composition.md §4.1.1, default off): sent to every engine `build()` makes and on every change.
    public private(set) var ctrlPunctOn = false
    /// 圈選加詞 (docs/spec/keys-and-composition.md §4.1.7, default off): sent to every engine `build()` makes and on every change.
    public private(set) var userWordMarkingOn = false
    /// 按 ` 時 (docs/spec/keys-and-composition.md §4.1.2, §4.1.5, default `·`): sent to every engine `build()` makes and on every change.
    public private(set) var backtickKey = BacktickKey.dot
    /// 空白鍵 (docs/spec/keys-and-composition.md §4.1.4, default the rules as they are): sent to every engine `build()` makes and on every change.
    public private(set) var spaceBehavior = SpaceBehavior.original
    /// Shift + Enter 只確認組字 (docs/spec/keys-and-composition.md §7.1, default off).
    private(set) var shiftEnterCommitOnly = false
    private(set) var compositionBoundaryNavigation = false
    /// docs/spec/keys-and-composition.md §8.1: the 27-bit symbol mask kept even while `halfPunctOn` is off; unknown bits are masked off on load and write.
    public private(set) var halfPunctMask: UInt32 = CoreEngine.halfPunctDefaultMask
    var effectiveHalfPunctMask: UInt32 { halfPunctOn ? halfPunctMask : 0 }
    /// What `setUp` sent to each engine it configured, in order (test hook, like `fuzzySent`).
    private(set) var halfPunctSent: [UInt32] = []
    private let shuangpinStore: ShuangpinStore
    /// Where the imported scheme file lives (docs/spec/privacy.md §6.1); `nil` (the tests' default) keeps none, so 自訂 never shows.
    private let shuangpinFileStore: ShuangpinFileStore?
    /// docs/spec/macos-shell.md §9.3: the Double Pinyin scheme layout 2 uses (default Microsoft). Falls back to Microsoft, in memory only, when
    /// the custom file is missing or refused (fail closed).
    public private(set) var shuangpinScheme = ShuangpinScheme.microsoft
    /// Whether a custom scheme file is stored and loadable (read from the file, never from the preferences); 自訂 is offered only then.
    public private(set) var hasCustomShuangpin = false
    /// The sanitized basename of the imported file while one is stored, re-sanitized on every read; never a path.
    public var shuangpinCustomName: String? {
        hasCustomShuangpin ? ShuangpinNameSanitizer.sanitize(shuangpinStore.shuangpinCustomName) : nil
    }
    /// docs/spec/macos-shell.md §13: the in-memory diagnostic log of the Shift toggle.
    public let diag: DiagLog
    /// docs/spec/macos-shell.md §13.1 (`flags`): the system's running count of `flagsChanged` events in this login session
    /// (`CGEventSource.counterForEventType`, no permission needed), passed by the app. The default 0 never moves, so a shell built
    /// without it (every test but the `flags` ones) records no `flags` line.
    let flagsCounter: () -> UInt32
    /// docs/spec/keys-and-composition.md §4.1.7: whether a part of the composition is marked, in the last snapshot applied.
    var marking = false
    /// The Return that was pressed on a marked word may still be down: its repeats would send the composition. Until any other key.
    var returnTaken = false
    /// Whether the hint above the cursor line is what came of that Return: it goes with the next key.
    var wordHintShown = false
    /// How many `flagsChanged` events any session's `handle` was given, wrapping. Only ever compared with `flagsCounter` into the
    /// three values of a `flags` line; never logged, printed or exported.
    private(set) var flagsSeen: UInt32 = 0
    /// One entry per session between its `activate` and its `deactivate`: the two counts at the activate, and whether secure input
    /// was seen since (then no `flags` line). The differences are process-wide: overlapping intervals count the same events.
    /// Emptied when the diagnostic log is (`DiagLog.onClear`) or is found off.
    private var flagsIntervals: [FlagsInterval] = []
    private struct FlagsInterval {
        weak var session: Session?
        let system: UInt32
        let seen: UInt32
        var void: Bool
    }

    /// Called first by every `Session.handle`.
    func flagsHandle(_ event: NSEvent?) {
        if event?.type == .flagsChanged { flagsSeen &+= 1 }
        flagsObserve()
    }

    /// One observation point (any session's handle, activate, deactivate): the log off drops every interval; secure input voids every
    /// open one. Asks `isSecureInput` only while an interval is open.
    private func flagsObserve() {
        guard !flagsIntervals.isEmpty else { return }
        guard diag.enabled else { flagsIntervals = []; return }
        if isSecureInput() { for i in flagsIntervals.indices { flagsIntervals[i].void = true } }
    }

    /// `session` was activated: its interval starts here unless it already has one (a second activate keeps the first start).
    func flagsBegin(_ session: Session) {
        flagsIntervals.removeAll { $0.session == nil }  // sessions released without a deactivate
        if diag.enabled, !flagsIntervals.contains(where: { $0.session === session }) {
            flagsIntervals.append(FlagsInterval(session: session, system: flagsCounter(), seen: flagsSeen, void: !shiftToggleOn))
        }
        flagsObserve()
    }

    /// `session` was deactivated: ends its interval, if it has one, and gives what to record: `nil` for no interval, a void one, the
    /// log or the Shift toggle off, or a system count that did not move.
    func flagsEnd(_ session: Session) -> DiagLog.Delivery? {
        flagsObserve()
        guard let i = flagsIntervals.firstIndex(where: { $0.session === session }) else { return nil }
        let start = flagsIntervals.remove(at: i)
        guard !start.void, shiftToggleOn else { return nil }
        return DiagLog.delivery(system: flagsCounter() &- start.system, seen: flagsSeen &- start.seen)
    }
    /// Seconds since the latest mouse-button press (left, right, other) in this login session; a test replaces it. No permission needed.
    var mouseAgo: () -> TimeInterval = {
        [CGEventType.leftMouseDown, .rightMouseDown, .otherMouseDown]
            .map { CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: $0) }.min() ?? .infinity
    }
    /// The system uptime, the clock `NSEvent.timestamp` uses; a test replaces it.
    var uptime: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    /// docs/spec/english-mixed.md §11: CLOCK_MONOTONIC, which `man clock_gettime` says "will continue to increment while the system is
    /// asleep" (`uptime` does not), so a lid closed for an hour counts as a long pause; not observed across a real sleep. A test replaces it.
    var idleClock: () -> TimeInterval = { Double(clock_gettime_nsec_np(CLOCK_MONOTONIC)) / 1_000_000_000 }
    /// docs/spec/english-mixed.md §11: when the last typing key (or a Shift-tap hint) came, on `idleClock`. `nil` means the next typing
    /// key shows the 英/中 hint: set by activation and by an owner change, and before any typing.
    var lastTypingAt: TimeInterval?
    /// docs/spec/keys-and-composition.md §9.4: a pause at least this long before a typing key shows the 英/中 hint again. Picked, not measured; tune it on a device.
    static let modeHintIdleSeconds: TimeInterval = 30
    /// What the latest `build()` sent its engine as `set_ascii` (test hook); `nil` before the first build.
    private(set) var lastBuiltAscii: Bool?
    /// The composition cursor (UTF-16) of the last snapshot applied: where the Shift hint anchors while composing.
    var composingCursor = 0
    /// The composition's length (UTF-16) in the last snapshot applied: with `composingCursor`, whether the cursor is at the end (空白鍵's commit, §4.1.4).
    var composingLength = 0
    /// docs/spec/keys-and-composition.md §9.2: the apps (bundle ID, `""` for a client with none) whose state is English. In memory only: a restart
    /// of the input method puts every app back to Chinese.
    var asciiApps: Set<String> = []
    /// What the current engine was last told by `set_ascii` (the engine is the owner's; `build()` sends it again to a new one).
    var engineAscii = false
    private let glassTintStore: GlassTintStore
    private let candidateOrientationStore: CandidateOrientationStore
    /// The orientation setting (default horizontal); sent to every engine `build()` makes and on every change (candidate-vertical
    /// docs/spec/macos-shell.md §8.6.1). A candidate window already open keeps the orientation it opened with, so a change reaches the
    /// next window. The core also re-renders a prediction row that is on screen in the new orientation (docs/spec/macos-shell.md §8.6.4); with the
    /// setting only in the settings window, where clicking is inferred (not measured) to commit the composition and hide the
    /// panel, that is reachable through the API and the tests but not observable from the window as shipped.
    public private(set) var candidateVertical = false
    /// 從游標右側選字 (docs/spec/keys-and-composition.md §6.1, default off): sent to every engine `build()` makes and on every change.
    /// A candidate window already open keeps the range it opened with, so a change reaches the next window.
    public private(set) var candidateForward = false
    /// 選字鍵 (docs/spec/keys-and-composition.md §4.1.6, default the digits): sent to every engine `build()` makes and on every change.
    public private(set) var selectionKeys = SelectionKeys.digits
    private let rerankStore: RerankStore
    /// docs/spec/semantic-rerank.md §8.2: whether the core makes rerank jobs (default on since S7h: on, with a
    /// break rate <= 0.5%); sent to every engine `build()` makes and on every change.
    private(set) var rerankOn: Bool
    /// The small model's file in Resources (docs/spec/semantic-rerank.md §8.3). The only path it is loaded from: `build()` and the selftest join it to
    /// `resources`; no init parameter, defaults key or environment variable names another.
    static let tinyLMFile = "tinylm.sjtl"
    /// docs/spec/semantic-rerank.md §4.6: the colloquial table (常談 SJ-CL), in Resources next to the other model files.
    static let colloquialFile = "colloquial.sjlm"
    private let rerankRunner: RerankRunner
    /// The job with the runner (docs/spec/semantic-rerank.md §8.1: one at a time), nil when none. Its completion is handled once: by the runner's
    /// `done` or by Enter's bounded wait, whichever comes first; the other finds it no longer here (`rerankFinished`).
    private var rerankRunning: RunningRerank?
    /// docs/spec/keys-and-composition.md §7.3: the longest Enter waits for the rerank (ms), in total. 33 to 84 ms was the last job's
    /// time in PUNCT-0's VM measurement, so the limit is above the largest; on the Mac dev302's per-row p95 is
    /// 12.6 ms. The exception §7.3 makes: only Enter waits, and only while a job of this session runs or is queued.
    static let ENTER_RERANK_WAIT_MS = 100
    /// The limit `Session.handle` uses on Enter; the tests replace it (the real-queue test gives it 10 s, the shipping value is asserted apart).
    var enterRerankWaitMS = Shell.ENTER_RERANK_WAIT_MS
    /// The latest job taken while another ran. A newer one replaces it, and the replaced job is freed as it is dropped here.
    private var rerankPending: PendingRerank?

    // MARK: the prediction row in the background (docs/spec/macos-shell.md §14)

    private let predictionAsyncStore: PredictionAsyncStore
    private let predRunner: PredRunner
    /// Whether the current engine was told `set_pred_async(true)`: the preference as read when it was built (absent means on).
    private(set) var predictionAsyncOn = false
    /// The timing log (not in a shipped build, off unless the diagnostic preference is set) and its counters.
    public let predLog: PredTimingLog
    /// A job taken for `session` from `engine`, with the key it belongs to. Weak, like `PendingRerank`.
    private struct PendingPred {
        let job: PredJob
        weak var session: Session?
        weak var engine: CoreEngine?
        let seq: Int
    }
    /// The job with the runner (compared with ===), and the one job that waits: only the latest waits.
    @MainActor
    private final class RunningPred {
        let job: PredJob
        weak var session: Session?
        weak var engine: CoreEngine?
        let seq: Int
        init(_ p: PendingPred) {
            job = p.job
            session = p.session
            engine = p.engine
            seq = p.seq
        }
    }
    private var predRunning: RunningPred?
    private var predQueued: PendingPred?
    /// docs/spec/macos-shell.md §14.2 (PROP-3AB-RERANK-PRED): the latest job taken while a rerank job of the same session and engine runs or waits, held
    /// back so the row is ordered by the small model once (the row's model step skips while a rerank job is pending). Started when the rerank finishes;
    /// replaced (freed unrun) by a newer job, dropped with the composition, the engine, the owner or the rerank switch.
    private var predDeferred: PendingPred?
    /// Whether the current engine accepted `set_pred_model(true)` (only with the background mode): only then is a job held back for a rerank.
    private(set) var predictionModelOn = false
    /// Jobs handed to the runner so far (test hook, like `rerankTaken`).
    private(set) var predTaken = 0
    /// `CoreEngine.predTake`, `PredJob.apply(on:)` and the free: the tests replace them like `rerankTake`, `rerankApply` and `rerankFree`.
    var predFree: @Sendable (OpaquePointer) -> Void = { shanjie_pred_free($0) }
    var predTake: (CoreEngine, @escaping @Sendable (OpaquePointer) -> Void) -> (PredJob?, Int32) = { $0.predTake(free: $1) }
    var predApply: (PredJob, CoreEngine) -> CoreResult = { $0.apply(on: $1) }
    /// docs/spec/macos-shell.md §14.3: how long a row waits for its job (ms) before it is hidden, and how the timer is made. The tests replace the second one
    /// to fire it by hand; a timer that fires after the wait ended (or after another one began) finds `predWaitGen` changed and does nothing.
    var predWaitMS = 100
    var predSchedule: (Int, @escaping @MainActor @Sendable () -> Void) -> Void = { ms, fire in
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(ms)) { MainActor.assumeIsolated { fire() } }
    }
    /// Idle trim delay (ms) after composition ends or a session deactivates (`SEC-3B-08`), and its injectable timer.
    var idleTrimMS = 60_000
    var idleTrimSchedule: (Int, @escaping @MainActor @Sendable () -> Void) -> Void = { ms, fire in
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(ms)) { MainActor.assumeIsolated { fire() } }
    }
    private var idleTrimGen: Int = 0
    private var idleTrimArmed = false
    /// Whether any background rerank, async prediction, or pack-switch build is active or awaiting install (`SEC-3B-08`).
    private var hasActiveBackgroundWork: Bool {
        rerankRunning != nil || rerankPending != nil || predJobComing || predWaiting || buildInFlight || ready != nil
    }

    func armIdleTrim() {
        idleTrimGen &+= 1
        idleTrimArmed = true
        let gen = idleTrimGen
        idleTrimSchedule(idleTrimMS) { [weak self] in
            guard let self, self.idleTrimGen == gen else { return }
            self.idleTrimArmed = false
            guard !self.composing else { return }  // the composition's end arms it again
            // Background work that blocks the trim ends with no arming of its own (a pack build's install, a rerank or prediction apply):
            // wait another delay instead of dropping this trim.
            guard !self.hasActiveBackgroundWork else { return self.armIdleTrim() }
            // Failed: the next minute, as `armOpenIdle` does.
            if !self.trimMemory() { self.armIdleTrim() }
        }
    }

    func ensureIdleTrimArmed() {
        guard !idleTrimArmed, !composing else { return }
        armIdleTrim()
    }

    func cancelIdleTrim() {
        idleTrimGen &+= 1
        idleTrimArmed = false
    }

    /// docs/spec/privacy.md §5.2: the prefix the core keeps of an open composition for its next prediction row goes this long after the last key or pick (ms).
    /// The idle trim above never runs while a composition is open. Its injectable timer, and the core's call, which `trimMemory` shares (the tests replace both).
    var openIdleMS = 60_000
    var openIdleSchedule: (Int, @escaping @MainActor @Sendable () -> Void) -> Void = { ms, fire in
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(ms)) { MainActor.assumeIsolated { fire() } }
    }
    var openIdleTrim: (CoreEngine) -> Int32 = { $0.trimMemory() }
    /// What came after that minute (a job's result, a changed setting) can leave a prefix again: cleared this much later (ms), once a row job it planned is over.
    var openIdleLateMS = 1_000
    /// One timer at a time: it finds a composition that got another key meanwhile and waits for the rest of that key's minute.
    private var openIdleArmed = false
    private var lastInputAt: TimeInterval = 0
    private var openIdleLeft: Int { Int((Double(openIdleMS) - (idleClock() - lastInputAt) * 1_000).rounded(.up)) }

    /// The core gave a session an output (`Session.apply`, after `composing` is set). `input`: for a key or a pick, which starts the minute again. A finished
    /// job and a setting do not: the user can be gone by then.
    func noteOutput(input: Bool) {
        if input { lastInputAt = idleClock() }
        if composing && !openIdleArmed { armOpenIdle(max(openIdleLeft, openIdleLateMS)) }
    }

    /// Only the core's trim, which leaves the composition, the panel and every job as they are: not `trimMemory()`. It looks at nothing but the time:
    /// a finished pack build waits for the composition to end, and an owed pressure trim for the user to be quiet with none open.
    private func armOpenIdle(_ ms: Int) {
        openIdleArmed = true
        openIdleSchedule(ms) { [weak self] in
            guard let self else { return }
            self.openIdleArmed = false
            guard self.composing, let engine = self.engine else { return }
            let left = self.openIdleLeft
            guard left <= 0 else { return self.armOpenIdle(left) }
            let code = self.openIdleTrim(engine)
            if code != 0 {
                Log.shell.error("shanjie_engine_trim_memory failed, code \(code)")
                self.armOpenIdle(self.openIdleMS)
            }
        }
    }

    /// Calls `clearKept`; made at the end of `init`.
    private var pause: PauseObserver?

    /// docs/spec/macos-shell.md §2.1: the user is about to be away (`PauseObserver`), and neither timer above runs while the Mac sleeps. The core's trim alone,
    /// here and now, with a composition open or not: the marked text, the panel, the jobs and the timers stay as they are, so typing goes on afterwards.
    func clearKept() {
        guard let engine else { return }
        let code = openIdleTrim(engine)
        if code == 0 { Log.shell.debug("kept text cleared before a pause") } else { Log.shell.error("shanjie_engine_trim_memory failed, code \(code)") }
    }

    /// LOWMEM-DEFER-1: a memory-pressure trim waits while the user is typing: composing, or the last typing key (`lastTypingAt`, on `idleClock`)
    /// less than this many seconds ago. Same 5 s as the Windows host's `LOW_MEM_QUIET_SECS`; not tuned for macOS.
    static let pressureTrimQuietSeconds: TimeInterval = 5
    /// How often an owed pressure trim checks again (ms), and its injectable timer.
    var pressureTrimPollMS = 1_000
    var pressureTrimSchedule: (Int, @escaping @MainActor @Sendable () -> Void) -> Void = { ms, fire in
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(ms)) { MainActor.assumeIsolated { fire() } }
    }
    /// A pressure event came while typing and its trim has not run yet. Further events while owed add nothing; any trim clears it.
    private(set) var pressureTrimOwed = false
    #if SHANJIE_TIMING
    private var pressureOwedAt: UInt64 = 0
    #endif

    private var typingNow: Bool {
        composing || lastTypingAt.map { idleClock() - $0 < Self.pressureTrimQuietSeconds } ?? false
    }

    /// The memory-pressure entry (`main.swift`'s `DispatchSource`): trims now when the user is not typing, else owes one trim that runs at the
    /// first 1 s check that finds them quiet and not composing (docs/spec/macos-shell.md, LOWMEM-DEFER-1).
    public func memoryPressureTrim() {
        guard !pressureTrimOwed else { return }
        guard typingNow else { return trimForPressure() }
        pressureTrimOwed = true
        #if SHANJIE_TIMING
        pressureOwedAt = Timing.now()
        #endif
        schedulePressureCheck()
    }

    private func schedulePressureCheck() {
        pressureTrimSchedule(pressureTrimPollMS) { [weak self] in
            guard let self, self.pressureTrimOwed else { return }  // an idle trim ran meanwhile
            guard !self.typingNow else { return self.schedulePressureCheck() }
            #if SHANJIE_TIMING
            Timing.pressureDeferred(since: self.pressureOwedAt, trimStart: Timing.now())
            #endif
            self.trimForPressure()
        }
    }

    private func trimForPressure() {
        #if SHANJIE_TIMING
        Timing.trimCause = 1
        #endif
        // Failed: the idle trim, which this one cancelled, comes in its place.
        if !trimMemory() { ensureIdleTrimArmed() }
    }
    /// The waiting state: set when an output took a new job, ended by a row (or window, or hint) in an output, by an output that took none while nothing is owed
    /// any more, by the timer, and by anything that draws or hides the panel. While it is set the row on screen is the previous one and clicks on it send nothing.
    private(set) var predWaitGen = 0
    private(set) var predWaiting = false
    private var predWaitSeq = 0
    /// Whether the panel shows a passive prediction row now (no window, no entered row, no hint).
    private(set) var rowShown = false
    /// docs/spec/macos-shell.md §14.5: set when an output hid the row while a job was still coming, so that the job's apply that draws it again is counted a flicker.
    var flickerArmed = false
    /// Jobs taken from the core; the tests compare it with the frees.
    fileprivate(set) var rerankTaken = 0
    /// Frees a job; every wrapper calls it once from its deinit. The tests count here.
    var rerankFree: @Sendable (OpaquePointer) -> Void = { shanjie_rerank_free($0) }
    /// `CoreEngine.rerankTake`; the tests replace it to see a non-zero take handled.
    var rerankTake: (CoreEngine, @escaping @Sendable (OpaquePointer) -> Void) -> (RerankJob?, Int32) = { $0.rerankTake(free: $1) }
    /// `RerankJob.apply(on:)`; the tests replace it to see apply's non-zero codes other than 5 handled.
    var rerankApply: (RerankJob, CoreEngine) -> CoreResult = { $0.apply(on: $1) }
    /// Every value `build()` passed to `setRerank`, in order (the tests read it: a nil store must send true, not nothing).
    private(set) var rerankSent: [Bool] = []
    /// How many engines the builds have tried to make (test hook, like `rerankSent`): the fall-back order is asserted by counting them.
    private(set) var engineBuilds = 0
    /// docs/spec/macos-shell.md §2.1, docs/spec/lexicon-and-packs.md §4.1: where a pack switch builds its engine, off the main thread. The app passes `QueuePackBuilder`, the tests
    /// builders they complete by hand.
    private let packBuilder: PackBuilder
    /// A build is with the builder (at most one at a time).
    private var buildInFlight = false
    /// A finished build waiting for the composition to end (docs/spec/macos-shell.md §2.1); another switch frees it.
    private var ready: PackBuildResult?
    /// Whether a finished build waits for the composition to end (test hook).
    var hasReady: Bool { ready != nil }
    /// The pack mask the current engine was asked for when it was built, not what it loaded: a pack whose file is missing or broken makes the two differ,
    /// and the stale check and the decision to build again compare the asked-for masks only. The layout is not part of it: any engine is switched in
    /// place (`setLayout`). `nil` with no engine.
    private var engineRequestedMask: UInt32?
    /// `CoreEngine.setLayout`; the tests replace it to see a failed switch handled.
    var layoutSwitch: (CoreEngine, UInt32) -> CoreResult = { $0.setLayout($1) }
    /// Whether the current engine has the model, the small model and the colloquial table loaded: only then does a pack switch share them (`shanjie_engine_share`).
    private var engineAllLoaded = false
    /// Test hooks (like `rerankFree`): each engine's free and each shared-parts handle's free, and the core call that builds from the shared parts. Read when a build starts.
    var engineFree: @Sendable (OpaquePointer) -> Void = { shanjie_engine_free($0) }
    var sharedFree: @Sendable (OpaquePointer) -> Void = { shanjie_shared_free($0) }
    var packBuildOps = PackBuildOps()
    /// Engines made and freed so far, whichever thread did it; the tests assert that at most two live.
    let engineCounter = EngineCounter()
    /// For each finished build in order, whether it used the shared parts (test hook).
    private(set) var packBuildShared: [Bool] = []
    /// How long each swap took on the main thread, from its start to the new engine being the current one (nanoseconds; the benchmark and the tests read it).
    private(set) var installNanos: [UInt64] = []
    /// Rerank strength (docs/spec/semantic-rerank.md §8.2): the stored level, sent to every engine `build()` makes and on every change.
    private(set) var rerankLevel: RerankLevel
    /// Every level code sent to an engine, by `build()` and by `setRerankLevel`, in order (the tests read it, as `rerankSent`).
    private(set) var rerankLevelSent: [UInt32] = []
    /// `shanjie_engine_rerank_levels` of the current engine after `build()` loaded the small model (0 without one).
    private(set) var rerankLevels: UInt32 = 0
    /// Whether the current engine has the small model (set by every `build()`): false when there is no engine, when load_lm
    /// failed (load_tinylm is then skipped) or when load_tinylm returned non-zero. Without it no job is ever made.
    private(set) var rerankAvailable = false
    /// The 語意校正 menu item and settings toggle are enabled only when the switch can do something: the demotion table on (the
    /// core makes no job without it, F11) and the small model loaded. The checkmark still shows the stored choice.
    var rerankEnabled: Bool { demoteOn && rerankAvailable }
    /// The settings window's 強度 control (docs/spec/semantic-rerank.md §8.2) is enabled only when the switch is on and can do something, and the loaded
    /// model offers the conservative and the aggressive set (a version 3 file); otherwise it shows greyed with the stored choice.
    var rerankLevelEnabled: Bool { rerankOn && rerankEnabled && rerankLevels & 0b101 == 0b101 }
    /// The 中英混打（實驗） menu item and settings toggle: available on Standard Zhuyin and Flypy (in Eten and Pinyin
    /// English mixing does nothing, so the switch is greyed while the checkmark/toggle still shows the stored choice).
    var englishEnabled: Bool { mode == .standard || mode == .flypy }
    /// docs/spec/english-mixed.md §17: raw-key display is a Zhuyin shadow feature (standard layout, English mixing on, abbreviation off).
    var englishRawPreeditEnabled: Bool { mode == .standard && englishOn && !abbreviationOn }
    /// docs/spec/english-mixed.md §4.8: wherever Shift+letter opens an English run (Flypy ignores the abbreviation switch).
    var englishLowerFirstEnabled: Bool { englishOn && (mode == .flypy || (mode == .standard && !abbreviationOn)) }
    /// docs/spec/english-mixed.md §4.9: wherever the composition has English runs, the same places.
    var englishOfficialCaseEnabled: Bool { englishLowerFirstEnabled }
    /// The list only says what the switch above it leaves alone.
    var englishKeepLowerEnabled: Bool { englishOfficialCaseEnabled && englishOfficialCaseOn }
    /// The four fuzzy sound-pair checkboxes: disabled in Pinyin, which has built-in tolerant fuzzy matching (`effective_fuzzy_for` == 0).
    var fuzzySoundEnabled: Bool { mode != .pinyin }
    /// 從游標右側選字 changes Zhuyin composition only (`standard` / `eten`); Flypy and Pinyin keep their own candidate rows,
    /// so the toggle is greyed there (the value is kept; docs/spec/keys-and-composition.md §6.1).
    var candidateForwardEnabled: Bool { mode != .flypy && mode != .pinyin }
    /// 空白鍵 (docs/spec/keys-and-composition.md §4.1.4): Double Pinyin and Hanyu Pinyin keep Space as their choosing key, so the picker is greyed there (the value is kept).
    var spaceBehaviorEnabled: Bool { mode != .flypy && mode != .pinyin }
    /// 選字鍵 (docs/spec/keys-and-composition.md §4.1.6): Double Pinyin and Hanyu Pinyin show their row while the letters are still typed, so the
    /// core ignores the setting there and the picker is greyed (the value is kept).
    var selectionKeysEnabled: Bool { mode != .flypy && mode != .pinyin }
    /// 圈選加詞 (docs/spec/keys-and-composition.md §4.1.7): Double Pinyin and Hanyu Pinyin have no cursor in the composition, so the core ignores
    /// the setting there and the toggle is greyed (the value is kept).
    var userWordMarkingEnabled: Bool { mode != .flypy && mode != .pinyin }
    /// The adjacent-key checkbox of 模糊輸入: the core's neighbour table is the standard layout's keyboard, so bit 4 does nothing
    /// in Eten, Flypy, or Pinyin and the checkbox is greyed there (the value is kept; docs/spec/decoder.md §6.1).
    var fuzzyAdjacentEnabled: Bool { mode == .standard }
    /// The one-symbol typo checkbox and abbreviation composer only apply to Zhuyin layouts (`standard` / `eten`).
    var fuzzyOneSymEnabled: Bool { mode != .flypy && mode != .pinyin }
    var abbreviationEnabled: Bool { mode != .flypy && mode != .pinyin && predictionOn }
    /// The browser first-syllable passive prediction row hiding only applies to Zhuyin layouts (`standard` / `eten`),
    /// so in Flypy and Pinyin (always-open candidate bar) the toggle is greyed while keeping its stored value.
    var browserFirstSyllableEnabled: Bool { mode != .flypy && mode != .pinyin && predictionOn }
    /// The 重複打同一個位置算英文 choice (Zhuyin-only): enabled in the standard layout while 中英混打 is on.
    var englishOverwriteEnabled: Bool { mode == .standard && englishOn }
    /// The 依按鍵順序判斷英文 choice is greyed on the same condition as the overwrite choice.
    var englishKeyOrderEnabled: Bool { englishOverwriteEnabled }
    /// The 快打時鍵序顛倒不當英文 choice is greyed unless the key-order choice is enabled and on (the setting is kept). Trigger (b) and the tone
    /// moved up need the key-order choice on; the digit layer's reading of a hurried syllable (docs/spec/english-mixed.md §7.4) does not, and goes by
    /// the kept setting while the choice is greyed.
    var englishReversalGuardEnabled: Bool { englishKeyOrderEnabled && englishKeyOrderOn }

    /// A job waiting for the runner, with the session and engine it was taken for. Weak: a waiting job keeps neither alive,
    /// and an identity is never compared by address.
    private struct PendingRerank {
        let job: RerankJob
        weak var session: Session?
        weak var engine: CoreEngine?
    }
    /// The job with the runner: the same three, and the runner's handle. Compared with ===, so a new job on an old one's address is
    /// still another job.
    @MainActor
    private final class RunningRerank {
        let job: RerankJob
        weak var session: Session?
        weak var engine: CoreEngine?
        var handle: RerankHandle?
        init(_ p: PendingRerank) {
            job = p.job
            session = p.session
            engine = p.engine
        }
    }
    private let profileModeStore: ProfileModeStore
    private let appProfileStore: AppProfileStore
    /// docs/spec/macos-shell.md §5.2: both read once at init, then changed only through the setters below.
    public private(set) var profileMode = ProfileMode.auto
    /// Bundle ID to profile, only where it differs from `chatApps` (docs/spec/macos-shell.md §5.3).
    public private(set) var appProfiles: [String: UInt32] = [:]
    /// The `vertical` value (0, 1 or 2) of what the panel shows now; 0 once it hid. Page Up / Down go to the core only while
    /// it is 1, the vertical candidate window (docs/spec/macos-shell.md §8.6.2); the vertical prediction row, 2, does not count.
    private(set) var shownVertical = 0
    /// The `keys` value (0 or 1) of what the panel shows now; 0 once it hid.
    private(set) var shownKeys = 0
    /// The `selected` of what the panel shows now (-1: no candidate window and no entered prediction row, also after it hid).
    /// Enter does not wait for a rerank while it is >= 0: the core applies none then (docs/spec/keys-and-composition.md §7.3).
    /// The index of the selected candidate (`-1` when no candidate window or entered prediction row is open).
    /// Closing an S0 menu while `!composing` also lets a finished background engine build install (`scheduleInstall`).
    private(set) var candidateSelected = -1 {
        didSet {
            if candidateSelected < 0 && oldValue >= 0 && !composing {
                scheduleInstall()
            }
        }
    }
    private(set) var candidateFirst = 0
    private(set) var candidateColumns = 0
    var verticalOpen: Bool { shownVertical == VerticalLayout.candidates }
    /// Posted (object: this shell) after any setting changes, from the menu or the settings window;
    /// the window's model re-reads on it (docs/spec/macos-shell.md §9.3).
    public static let didChangeSettings = Notification.Name("ShanjieShellDidChangeSettings")
    let panel: CandidatePanel
    let isSecureInput: () -> Bool
    private(set) var engine: CoreEngine?
    private(set) var mode: InputMode = .standard
    private(set) var profile: UInt32 = Shell.chat
    /// S4: the learning directory (docs/spec/learning.md §10), `nil` for none (no file is opened or written).
    let learningDirectory: URL?
    /// The last `shanjie_engine_learning_open` of the current engine failed.
    var learningOpenFailed = false
    /// docs/spec/learning.md §10.6: whether Time Machine skips the learning directory (default: backed up), as last read or set. The menu and the settings
    /// window show this value; neither waits for the system (`BackupFlag`).
    var backupExcluded = false
    var backupFlagReading = false
    /// The `uptime` at which `backupExcluded` was last read or set; a menu has it read again once that is `backupFlagFresh` ago.
    var backupFlagAnswered = -TimeInterval.infinity
    static let backupFlagFresh: TimeInterval = 60
    /// Changes not answered yet, and all of them so far.
    var backupFlagWrites = 0
    var backupFlagChanges = 0
    /// The `uptime` from which the flag is read again after a change: right after one the system can still give the old answer. The time is well over the longest
    /// seen (`LearningTests`).
    var backupFlagSettled: TimeInterval = 0
    static let backupFlagSettling: TimeInterval = 10
    /// The settings window's side: a read changed `backupExcluded`, or a change was answered, set or not.
    var onBackupExcluded: (() -> Void)?
    let backupFlag: BackupFlag
    /// The clear's confirmation and failure windows (docs/spec/learning.md §10).
    let dialogs: LearningDialogs

    /// The owning session. "Still valid" means this weak reference is not nil; an address
    /// (ObjectIdentifier) is never used, as a freed controller's address can be reused.
    weak var owner: Session?
    /// Monotonically incremented on `Session.apply`, `fail`, `discardOrphan`, and ownership changes so an
    /// outer `apply` whose synchronous `insertText`/`setMarkedText` IPC re-entered IMK (`commitComposition`,
    /// `deactivate`, `activate`/`claim`, or another `apply`) returns immediately instead of clobbering newer state.
    var applyGeneration: UInt64 = 0
    func nextApplyGeneration() -> UInt64 {
        applyGeneration &+= 1
        return applyGeneration
    }
    /// Whether the composition (as last applied to a client) is non-empty. Its end lets a finished pack build take over (`scheduleInstall`)
    /// and arms the idle memory trim timer (`SEC-3B-08`).
    var composing = false {
        didSet {
            if !composing { marking = false }
            if !composing && oldValue {
                scheduleInstall()
                armIdleTrim()
            } else if composing {
                cancelIdleTrim()
            }
        }
    }
    /// The last `lineRect` answer and the preedit and cursor it was asked for. Asking the client is a
    /// synchronous IPC on the key path, so a pure selection move (same preedit and cursor) reuses it.
    /// Cleared whenever the panel hides: commit, reset, owner change.
    var lineCache: (preedit: String, cursor: Int, rect: NSRect?)?
    /// The panel level for the owner's client (`PanelLevel.above(client:)`), asked once while the panel stays up for the same
    /// reason as `lineCache`; cleared with it when the panel hides, and when another session claims ownership.
    var levelCache: Int?
    /// docs/spec/english-mixed.md §4.6: the hint is anchored at the start of the open English run, and the `lineRect` answer for that
    /// start is kept for the run's lifetime, so only a run's first key asks the client. Cleared when the hint goes.
    var hintAnchor: (start: Int, rect: NSRect?)?
    /// Whether the hint is what the panel shows now. A click on it is not a candidate pick (`Session.candidateSelected`).
    private(set) var hintShown = false

    /// `latest_source_revision` ("2026-10-06T00:08:14Z") of the manifest at `url` as a UTC "yyyy-MM-dd"; `nil` for anything else.
    static func readAcgDataDate(_ url: URL) -> String? {
        guard let data = try? Data(contentsOf: url),
              let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let stamp = json["latest_source_revision"] as? String,
              let date = ISO8601DateFormatter().date(from: stamp) else { return nil }
        let utc = DateFormatter()
        utc.locale = Locale(identifier: "en_US_POSIX")
        utc.timeZone = TimeZone(identifier: "UTC")
        utc.dateFormat = "yyyy-MM-dd"
        return utc.string(from: date)
    }

    /// `resources`: the absolute Resources directory holding the lexicon files and bigram.sjlm.
    /// `panel`: the one candidate panel (an NSPanel in the app).
    /// `isSecureInput`: IsSecureEventInputEnabled in the app (Carbon lives in the executable only);
    /// tests pass a fake.
    /// `layoutStore`: the chosen layout. Required, with no default, so the app cannot silently
    /// start without its preference (docs/spec/macos-shell.md §7); a missing or unknown value is the standard
    /// layout.
    /// `learningDirectory`: where the core keeps learning.tsv (docs/spec/learning.md §10), `Shell.learningURL()`
    /// in the app; tests pass a temporary directory or nil. Required, with no default, so no caller
    /// can reach the real Application Support by omission.
    /// `dialogs`: the clear's windows (`AlertDialogs` in the app; tests answer for the user). Required,
    /// so a build cannot ship a clear that silently does nothing.
    /// `demoteStore`: the demotion switch (sw). Required, with no default, like `layoutStore`: the app passes
    /// its UserDefaults-backed store, tests the in-memory one.
    /// `predictionStore`: the prediction switch (docs/spec/prediction.md §7). Required, like `demoteStore`.
    /// `abbreviationStore`: the abbreviation switch (docs/spec/prediction.md §6). Required, like `predictionStore`.
    /// `englishStore`: the 中英混打 switch (docs/spec/english-mixed.md §1.1, §11). Required, like `abbreviationStore`.
    /// `acgPackStore`: the ACG word pack switch (docs/spec/lexicon-and-packs.md §4.1). Required, like `demoteStore`.
    /// `quotePackStore`: the classic quote pack switch (docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2). Required, like `acgPackStore`.
    /// `itPackStore`: the IT+AI word pack switch (docs/spec/lexicon-and-packs.md §4.2, §4.3). Defaults to an in-memory store so the many test rigs need not name it; the app passes its own.
    /// `beautyPackStore`: the beauty and skincare word pack switch (docs/spec/lexicon-and-packs.md §4.2, §8.3). Defaults to an in-memory store like `itPackStore`; the app passes its own.
    /// `memePackStore`: the meme and livestream slang pack switch (docs/spec/lexicon-and-packs.md §4.2, §9.3). Defaults to an in-memory store like `beautyPackStore`; the app passes its own.
    /// `medicalPackStore`: the medical and drug-name pack switch (docs/spec/lexicon-and-packs.md §4.2). Defaults to an in-memory store like `memePackStore`; the app passes its own.
    /// `legalPackStore`: the law and regulation pack switch (docs/spec/lexicon-and-packs.md §4.2). Defaults to an in-memory store like `medicalPackStore`; the app passes its own.
    /// `astroPackStore`: the astrology and divination pack switch (docs/spec/lexicon-and-packs.md §4.2). Defaults to an in-memory store like `legalPackStore`; the app passes its own.
    /// `acgmemePackStore`: the anime meme quote pack switch (docs/spec/lexicon-and-packs.md §4.2, §13). Defaults to an in-memory store like `astroPackStore`; the app passes its own.
    /// `glassTintStore`: the candidate glass tint (docs/spec/macos-shell.md §8.7). Required, like `demoteStore`.
    /// `candidateOrientationStore`: the candidate window's orientation (docs/spec/macos-shell.md §8.6.1). Required, like `glassTintStore`.
    /// `rerankStore`: the 語意校正 switch (docs/spec/semantic-rerank.md §8.2). Required, like `predictionStore`.
    /// `rerankRunner`: runs rerank jobs off the main thread (docs/spec/semantic-rerank.md §8.1). Required, with no default: the app passes
    /// `QueueRerankRunner`, the tests a runner they complete by hand.
    /// `profileModeStore`, `appProfileStore`: how chat or formal is chosen and the per-app choices (docs/spec/macos-shell.md §5.2).
    /// Required, like `glassTintStore`.
    /// `packBuilder`: builds the engine of a pack switch off the main thread (docs/spec/macos-shell.md §2.1). The default builds on the calling thread, for the
    /// rigs that do not test it; the app passes `QueuePackBuilder`, the pack tests builders they complete by hand.
    /// `fuzzyStore`: the 模糊輸入 flags (docs/spec/decoder.md §6.1). The default (in memory, all off) is for the tests; the app passes its
    /// UserDefaults-backed store.
    /// `punctuationTable`: Apple's punctuation candidate table (s3e); tests pass another path.
    /// `punctuationNames`: Apple's punctuation names (s3f); tests pass another path.
    /// `spacingStore`: the 中英文之間自動加空格 switch (docs/spec/english-mixed.md §9, §11). Required, with no default, like the other stores.
    /// `shiftToggleStore`, `shiftHint`: the 單按 Shift 切換中英 switch and its 英/中 hint window (docs/spec/keys-and-composition.md §9.1, §9.4). The defaults (in
    /// memory, no window) are for the tests; the app passes its own.
    /// `diagLogStore`: the 記錄偶發問題的診斷資料 switch (docs/spec/macos-shell.md §13); the default (in memory, on) is for the tests.
    /// `flagsCounter`: the system's count of `flagsChanged` events (docs/spec/macos-shell.md §13.1); the default (always 0) is for the tests.
    /// `englishNoticeStore`, `englishNotice`: the one-time explanation window of the English defaults change and whether it is still owed
    /// (docs/spec/english-mixed.md §10.3). The defaults (in memory, not owed, no window) are for the tests; the app passes its own.
    /// `showsAbbreviation`: whether the abbreviation switch is offered. The default `true` is for the tests; the app passes
    /// `Shell.shipsAbbreviation`, which the tests read.
    /// `halfPunctStore`: the 部分符號使用半形 switch and its 27-bit symbol mask (docs/spec/keys-and-composition.md §8.1). The default (in
    /// memory, off) is for the tests; the app passes its own.
    /// `shuangpinStore`, `shuangpinFileStore`: the Double Pinyin scheme choice and the imported file (docs/spec/macos-shell.md §9.3). The defaults (in memory,
    /// no file store) are for the tests; the app passes its UserDefaults-backed store and `DiskShuangpinFileStore(directory: Shell.shuangpinSchemesURL())`.
    /// `predictionAsyncStore`, `predRunner`: the diagnostic preferences of the prediction row's background mode and the timing log, and the runner of its jobs
    /// (docs/spec/macos-shell.md §14). The defaults (in memory with the background mode off, so the synchronous behaviour every other test rig expects; the
    /// app's queue runner) are for the tests; the app passes the `defaults`-backed store (absent means on) and `QueuePredRunner`.
    public init(resources: URL, panel: CandidatePanel, isSecureInput: @escaping () -> Bool,
                layoutStore: LayoutStore, learningDirectory: URL?, dialogs: LearningDialogs,
                demoteStore: DemoteStore, predictionStore: PredictionStore, abbreviationStore: AbbreviationStore, englishStore: EnglishStore, acgPackStore: AcgPackStore, quotePackStore: QuotePackStore,
                glassTintStore: GlassTintStore, candidateOrientationStore: CandidateOrientationStore,
                rerankStore: RerankStore, rerankRunner: RerankRunner,
                profileModeStore: ProfileModeStore, appProfileStore: AppProfileStore,
                packBuilder: PackBuilder = ImmediatePackBuilder(),
                fuzzyStore: FuzzyStore = MemoryFuzzyStore(),
                punctuationTable: URL = PunctuationTable.systemURL,
                punctuationNames: URL = PunctuationNames.systemURL,
                showsAbbreviation: Bool = true,
                spacingStore: SpacingStore,
                itPackStore: ItPackStore = MemoryItPackStore(),
                beautyPackStore: BeautyPackStore = MemoryBeautyPackStore(),
                memePackStore: MemePackStore = MemoryMemePackStore(),
                medicalPackStore: MedicalPackStore = MemoryMedicalPackStore(),
                legalPackStore: LegalPackStore = MemoryLegalPackStore(),
                astroPackStore: AstroPackStore = MemoryAstroPackStore(),
                acgmemePackStore: AcgmemePackStore = MemoryAcgmemePackStore(),
                shiftToggleStore: ShiftToggleStore = MemoryShiftToggleStore(),
                shiftHint: ShiftHintPanel? = nil,
                englishNoticeStore: EnglishNoticeStore = MemoryEnglishNoticeStore(),
                englishNotice: EnglishNoticePanel? = nil,
                diagLogStore: DiagLogStore = MemoryDiagLogStore(),
                flagsCounter: @escaping () -> UInt32 = { 0 },
                halfPunctStore: HalfPunctStore = MemoryHalfPunctStore(),
                predictionAsyncStore: PredictionAsyncStore = MemoryPredictionAsyncStore(),
                predRunner: PredRunner = QueuePredRunner(),
                shuangpinStore: ShuangpinStore = MemoryShuangpinStore(),
                shuangpinFileStore: ShuangpinFileStore? = nil,
                simplifiedOutputStore: SimplifiedOutputStore = MemorySimplifiedOutputStore(),
                assetModeStore: AssetModeStore = MemoryAssetModeStore(),
                backupFlag: BackupFlag = QueueBackupFlag(),
                pauseCenter: NotificationCenter = NSWorkspace.shared.notificationCenter) {
        self.resources = resources
        self.shuangpinStore = shuangpinStore
        self.shuangpinFileStore = shuangpinFileStore
        shuangpinScheme = shuangpinStore.shuangpinScheme.flatMap(ShuangpinScheme.init(rawValue:)) ?? .microsoft
        self.simplifiedOutputStore = simplifiedOutputStore
        simplifiedOutputOn = simplifiedOutputStore.simplifiedOutput ?? false
        self.assetModeStore = assetModeStore
        speedFirstOn = assetModeStore.assetMode == "speed"
        self.predictionAsyncStore = predictionAsyncStore
        self.predRunner = predRunner
        diag = DiagLog(store: diagLogStore)
        self.flagsCounter = flagsCounter
        self.shiftToggleStore = shiftToggleStore
        shiftToggleOn = shiftToggleStore.shiftToggle ?? false // docs/spec/english-mixed.md §10.1: was true
        shiftTap.side = ShiftTap.Side(stored: shiftToggleStore.shiftSide)
        punctLayout = PunctLayout(stored: layoutStore.punctLayout)
        shiftEnterCommitOnly = layoutStore.shiftEnterCommitOnly ?? false
        compositionBoundaryNavigation = layoutStore.compositionBoundaryNavigation ?? false
        self.halfPunctStore = halfPunctStore
        halfPunctOn = halfPunctStore.halfPunct ?? false
        ctrlPunctOn = halfPunctStore.ctrlPunct ?? false
        userWordMarkingOn = halfPunctStore.userWordMarking ?? false
        backtickKey = BacktickKey(stored: halfPunctStore.backtickKey, symbolMenu: halfPunctStore.symbolMenu)
        spaceBehavior = SpaceBehavior(stored: halfPunctStore.spaceBehavior)
        halfPunctMask = (halfPunctStore.halfPunctMask ?? CoreEngine.halfPunctDefaultMask) & CoreEngine.halfPunctAllMask
        self.shiftHint = shiftHint
        self.englishNoticeStore = englishNoticeStore
        self.englishNotice = englishNotice
        self.learningDirectory = learningDirectory
        self.backupFlag = backupFlag
        self.dialogs = dialogs
        // Read once: the converted table never changes while the process runs.
        punctuation = PunctuationTable.load(from: punctuationTable)
        if punctuation == nil {
            Log.shell.notice("punctuation candidates: system table unavailable, using the built-in list")
        }
        names = PunctuationNames.load(from: punctuationNames)
        if names.isEmpty {
            Log.shell.notice("punctuation names: system table unavailable, candidates show without names")
        }
        self.panel = panel
        self.isSecureInput = isSecureInput
        predLog = PredTimingLog(isSecureInput: isSecureInput)
        self.layoutStore = layoutStore
        self.demoteStore = demoteStore
        demoteOn = demoteStore.demote ?? true
        self.predictionStore = predictionStore
        predictionOn = predictionStore.prediction ?? true
        browserFirstSyllableOn = predictionStore.browserFirstSyllable ?? false
        self.abbreviationStore = abbreviationStore
        self.showsAbbreviation = showsAbbreviation
        abbreviationOn = showsAbbreviation && abbreviationStore.abbreviation == true
        self.spacingStore = spacingStore
        spacingOn = spacingStore.spacing == true
        self.englishStore = englishStore
        englishRawPreeditOn = englishStore.englishRawPreedit ?? false
        englishLowerFirstOn = englishStore.englishLowerFirst ?? false
        englishOfficialCaseOn = englishStore.englishOfficialCase ?? true
        englishKeepLower = EnglishKeepLower.parse(englishStore.englishKeepLower)
        englishOn = englishStore.english ?? true // docs/spec/english-mixed.md §1.1, §11: on unless the person turned it off (a saved value wins)
        englishOverwriteOn = englishStore.englishOverwrite ?? false // docs/spec/english-mixed.md §10.1: was true
        englishKeyOrderOn = englishStore.englishKeyOrder ?? true // zhen-revert: was false; a saved false stays false
        englishReversalGuardOn = englishStore.englishReversalGuard ?? true
        self.fuzzyStore = fuzzyStore
        fuzzyFlags = (fuzzyStore.fuzzyFlags ?? 0) & CoreEngine.fuzzyAllMask
        tone3On = fuzzyStore.tone3Sandhi ?? true
        self.acgPackStore = acgPackStore
        acgDataDate = Shell.readAcgDataDate(resources.appendingPathComponent("packs/acg.json"))
        self.quotePackStore = quotePackStore
        self.glassTintStore = glassTintStore
        glassTint = glassTintStore.glassTint ?? 0
        self.candidateOrientationStore = candidateOrientationStore
        candidateVertical = candidateOrientationStore.candidateVertical ?? false
        candidateForward = candidateOrientationStore.candidateForward ?? false
        selectionKeys = SelectionKeys(stored: candidateOrientationStore.selectionKeys)
        self.rerankStore = rerankStore
        rerankOn = rerankStore.rerank ?? true
        rerankLevel = rerankStore.rerankLevel.flatMap(RerankLevel.init(rawValue:)) ?? .standard
        self.rerankRunner = rerankRunner
        self.packBuilder = packBuilder
        self.profileModeStore = profileModeStore
        profileMode = profileModeStore.profileMode.flatMap(ProfileMode.init(rawValue:)) ?? .auto
        self.appProfileStore = appProfileStore
        appProfiles = AppProfiles.parse(appProfileStore.appProfiles)
        acgPackOn = acgPackStore.acgPack ?? true
        quotePackOn = quotePackStore.quotePack ?? false
        self.itPackStore = itPackStore
        itPackOn = itPackStore.itPack ?? true
        self.beautyPackStore = beautyPackStore
        beautyPackOn = beautyPackStore.beautyPack ?? true
        self.memePackStore = memePackStore
        memePackOn = memePackStore.memePack ?? true
        self.medicalPackStore = medicalPackStore
        medicalPackOn = medicalPackStore.medicalPack ?? false
        self.legalPackStore = legalPackStore
        legalPackOn = legalPackStore.legalPack ?? false
        self.astroPackStore = astroPackStore
        astroPackOn = astroPackStore.astroPack ?? false
        self.acgmemePackStore = acgmemePackStore
        acgmemePackOn = acgmemePackStore.acgmemePack ?? false
        // The preference is read before the one engine is built (about 240 MB): building first
        // and switching after would build twice.
        mode = layoutStore.layout.flatMap(InputMode.init(rawValue:)) ?? .standard
        build()
        panel.onSelect = { [weak self] i in self?.owner?.candidateSelected(at: i) }
        diag.onClear = { [weak self] in self?.flagsIntervals = [] }
        pause = PauseObserver(center: pauseCenter) { [weak self] in self?.clearKept() }
        readBackupExcluded()  // after build(): the core has made the directory
    }

    /// The current layout (the menu's checkmark).
    public var layout: InputMode { mode }

    /// The choice of the input menu or the settings window (docs/spec/macos-shell.md §2.1, §7): the composition is committed to its owner (or an
    /// orphan dropped), the choice is stored, and the engine is switched in place.
    public func selectLayout(_ newMode: InputMode) {
        defer { changed() }
        guard newMode != mode else {
            layoutStore.layout = newMode.rawValue
            return
        }
        if composing || candidateSelected >= 0 {
            if let o = owner { o.finish(mode: composing ? 0 : 1) } else { discardOrphan() }
        }
        mode = newMode
        layoutStore.layout = newMode.rawValue
        switchEngineLayout()
        ensureIdleTrimArmed()  // no key may follow to arm it; the new layout's table is not built through the block cache, so there is little to give back
        Log.shell.debug("input mode switched")
    }

    /// The current engine takes `mode`; without one, or when the switch fails (the engine's layout is then unknown), an engine is built here and now.
    private func switchEngineLayout() {
        if let engine {
            // The scheme first: the core builds the first-key table once, for the scheme it will be used with.
            if mode == .flypy {
                readHasCustomShuangpin()
                applyStoredShuangpin(to: engine)
            }
            switch layoutSwitch(engine, mode.layout) {
            case .ok(let o): return showEngineSwitch(o)
            case .failed(let c): Log.shell.error("shanjie_engine_set_layout failed, code \(c); building an engine")
            }
        }
        hideCandidates()  // a passive prediction row of the engine that goes
        build()
    }

    /// docs/spec/macos-shell.md §9.3: whether 自訂 is offered comes from the file. Read when the layout becomes Double Pinyin (start, layout change) only;
    /// with the custom scheme chosen, `applyStoredShuangpin` reads it anyway.
    private func readHasCustomShuangpin() {
        if mode == .flypy, shuangpinScheme != .custom { hasCustomShuangpin = shuangpinFileStore?.load() != nil }
    }

    /// Set by the app to show the settings window; the menu's 善解設定… calls it.
    public var onOpenSettings: (() -> Void)?
    /// The same with the list of the user's words open in it; the menu's 自訂詞… calls it.
    public var onOpenUserWords: (() -> Void)?
    /// Set by the app (docs/spec/install-and-update.md): the update state the menu and the 關於 page read; `nil` in the tests
    /// that do not set it.
    public var updates: Updates?
    func openSettings() { onOpenSettings?() }
    func openUserWords() { onOpenUserWords?() }

    /// docs/spec/english-mixed.md §10.3: any session's activation, or a keyDown that changes the owner with no activation (right
    /// after the process starts), arms the window while it is still owed. A Shift tap or menu item that changes the owner does not.
    func armEnglishNotice() {
        if englishNotice != nil && englishNoticeStore.pending { englishNoticeArmed = true }
    }

    /// Shows the window if armed and not already on screen. A button or the close button clears the owed flag, hides the window and
    /// (打開設定) opens the settings on the 選字 page.
    func showEnglishNoticeIfArmed(caret: @autoclosure () -> NSRect?) {
        guard englishNoticeArmed, let panel = englishNotice, !panel.isShown else { return }
        englishNoticeArmed = false
        panel.show(caret: caret()) { [weak self] openSettings in
            guard let self else { return }
            self.englishNoticeStore.pending = false
            self.englishNoticeArmed = false   // an activate while it was on screen re-armed it; after a button nothing shows again
            self.englishNotice?.hide()
            if openSettings { self.onOpenCandidateSettings?() }
        }
    }

    /// Any session's deactivation only hides the window; the owed flag and `englishNoticeArmed` stay.
    func hideEnglishNotice() { englishNotice?.hide() }

    /// The menu's switches, for a caller with no session (the settings window): the owner of the
    /// composition, if any, shows the re-ranked snapshot exactly as for the menu; otherwise just the setter.
    func applyDemote(_ on: Bool) {
        if let o = owner { o.applyDemote(on) } else { dropOnFailure(setDemote(on)) }
    }

    func applyPrediction(_ on: Bool) {
        if let o = owner { o.applyPrediction(on) } else { dropOnFailure(setPrediction(on)) }
    }

    func applyAbbreviation(_ on: Bool) {
        if let o = owner { o.applyAbbreviation(on) } else { dropOnFailure(setAbbreviation(on)) }
    }

    func applyEnglishRawPreedit(_ on: Bool) {
        if let o = owner { o.applyEnglishRawPreedit(on) } else { dropOnFailure(setEnglishRawPreedit(on)) }
    }

    func applyEnglishLowerFirst(_ on: Bool) {
        if let o = owner { o.applyEnglishLowerFirst(on) } else { dropOnFailure(setEnglishLowerFirst(on)) }
    }

    func applyEnglishOfficialCase(_ on: Bool) {
        if let o = owner { o.applyEnglishOfficialCase(on) } else { dropOnFailure(setEnglishOfficialCase(on)) }
    }

    /// One word more, one less, or none left (docs/spec/english-mixed.md §4.9). A word that is there already, has no room or is not there changes
    /// nothing, and nothing is stored or sent.
    func addEnglishKeepLower(_ word: String) {
        if let words = EnglishKeepLower.adding(word, to: englishKeepLower) { applyEnglishKeepLower(words) }
    }

    func removeEnglishKeepLower(_ word: String) {
        let gone = word.lowercased()
        applyEnglishKeepLower(englishKeepLower.filter { $0 != gone })
    }

    func clearEnglishKeepLower() { applyEnglishKeepLower([]) }

    private func applyEnglishKeepLower(_ words: [String]) {
        guard words != englishKeepLower else { return }
        if let o = owner { o.applyEnglishKeepLower(words) } else { dropOnFailure(setEnglishKeepLower(words)) }
    }

    func applyEnglish(_ on: Bool) {
        if let o = owner { o.applyEnglish(on) } else { dropOnFailure(setEnglish(on)) }
    }

    func applyFuzzy(_ flags: UInt32) {
        if let o = owner { o.applyFuzzy(flags) } else { dropOnFailure(setFuzzy(flags)) }
    }

    func applyTone3(_ on: Bool) {
        if let o = owner { o.applyTone3(on) } else { dropOnFailure(setTone3(on)) }
    }

    func applyCandidateVertical(_ on: Bool) {
        if let o = owner { o.applyCandidateVertical(on) } else { dropOnFailure(setCandidateVertical(on)) }
    }

    func applyCandidateForward(_ on: Bool) {
        if let o = owner { o.applyCandidateForward(on) } else { dropOnFailure(setCandidateForward(on)) }
    }

    func applySelectionKeys(_ k: SelectionKeys) {
        if let o = owner { o.applySelectionKeys(k) } else { dropOnFailure(setSelectionKeys(k)) }
    }

    func applyPunctLayout(_ layout: PunctLayout) {
        if let o = owner { o.applyPunctLayout(layout) } else { dropOnFailure(setPunctLayout(layout)) }
    }

    func applyHalfPunct(_ on: Bool) {
        if let o = owner { o.applyHalfPunct(on) } else { dropOnFailure(setHalfPunct(on)) }
    }

    func applyHalfPunctMask(_ mask: UInt32) {
        if let o = owner { o.applyHalfPunctMask(mask) } else { dropOnFailure(setHalfPunctMask(mask)) }
    }

    func applyUserWordMarking(_ on: Bool) {
        if let o = owner { o.applyUserWordMarking(on) } else { dropOnFailure(setUserWordMarking(on)) }
    }

    func applyCtrlPunct(_ on: Bool) {
        if let o = owner { o.applyCtrlPunct(on) } else { dropOnFailure(setCtrlPunct(on)) }
    }

    func applyBacktickKey(_ k: BacktickKey) {
        if let o = owner {
            o.applyBacktickKey(k)
        } else {
            dropOnFailure(setBacktickKey(k))
            if k != .symbols { hideCandidates() }
        }
    }

    func applySpaceBehavior(_ b: SpaceBehavior) {
        if let o = owner { o.applySpaceBehavior(b) } else { dropOnFailure(setSpaceBehavior(b)) }
    }

    func applyEnglishOverwrite(_ on: Bool) {
        if let o = owner { o.applyEnglishOverwrite(on) } else { dropOnFailure(setEnglishOverwrite(on)) }
    }

    func applyEnglishKeyOrder(_ on: Bool) {
        if let o = owner { o.applyEnglishKeyOrder(on) } else { dropOnFailure(setEnglishKeyOrder(on)) }
    }

    func applyEnglishReversalGuard(_ on: Bool) {
        if let o = owner { o.applyEnglishReversalGuard(on) } else { dropOnFailure(setEnglishReversalGuard(on)) }
    }

    func applyRerank(_ on: Bool) {
        if let o = owner { o.applyRerank(on) } else { dropOnFailure(setRerank(on)) }
    }

    func applyRerankLevel(_ level: RerankLevel) {
        if let o = owner { o.applyRerankLevel(level) } else { dropOnFailure(setRerankLevel(level)) }
    }

    /// No session to ask: a failed core call is logged and the composition dropped, as `Session.fail` does.
    private func dropOnFailure(_ r: CoreResult?) {
        guard case .failed(let c)? = r else { return }
        Log.shell.error("core call failed, code \(c)")
        discardOrphan()
    }

    /// Set by the app to reclaim shell-level caches and closed windows at the end of `trimMemory()` (`SEC-3B-02`, `SEC-3B-08`).
    public var onTrimMemory: (() -> Void)?

    /// Reclaim cached working memory and rebuildable caches under OS memory pressure or idle trim
    /// (`docs/spec/c-abi.md` §4.3, §5.4, `SEC-3A-07`, `SEC-3B-08`). Non-destructive: preserves active
    /// composition, user context, candidate/prediction windows, learner, and pending jobs.
    /// False when the core's call failed.
    @discardableResult
    public func trimMemory() -> Bool {
        #if SHANJIE_TIMING
        let trimStart = Timing.now()
        defer { Timing.trimmed(since: trimStart) }
        #endif
        cancelIdleTrim()
        pressureTrimOwed = false
        var trimmed = true
        if let engine {
            let code = openIdleTrim(engine)
            if code != 0 {
                Log.shell.error("shanjie_engine_trim_memory failed, code \(code)")
                trimmed = false
            }
        }
        if !composing {
            lineCache = nil
            levelCache = nil
            hintAnchor = nil
        }
        if !simplifiedOutputOn, case .loaded = simplifiedConverterState {
            simplifiedConverterState = .unloaded
        }
        predLog.trim()
        onTrimMemory?()
        return trimmed
    }

    /// The clear with its confirmation window (docs/spec/learning.md §10), for the menu and the settings window.
    /// `done` runs after the answer, cleared or not.
    func confirmAndClear(done: (@MainActor () -> Void)? = nil) {
        dialogs.confirmClear { [weak self] clear in
            if clear { self?.clearLearning() }
            done?()
        }
    }

    func setShiftEnterCommitOnly(_ on: Bool) {
        shiftEnterCommitOnly = on
        layoutStore.shiftEnterCommitOnly = on
        changed()
    }

    func setCompositionBoundaryNavigation(_ on: Bool) {
        compositionBoundaryNavigation = on
        layoutStore.compositionBoundaryNavigation = on
        changed()
    }

    func changed() { NotificationCenter.default.post(name: Shell.didChangeSettings, object: self) }

    /// The slider value 0...1 (docs/spec/macos-shell.md §8.7); unset is 0. Cached like the other settings.
    public private(set) var glassTint: Double = 0

    public func setGlassTint(_ value: Double) {
        glassTint = value
        glassTintStore.glassTint = value
        panel.setGlassTint(value)  // docs/spec/macos-shell.md §8.7: a panel that is up changes at once
        changed()
    }

    /// The settings window's 切換方式 (docs/spec/macos-shell.md §5.1): stored, posted, then re-applied to the owner of the
    /// composition, if any, so what Enter commits matches the menu's checkmark at once.
    public func setProfileMode(_ m: ProfileMode) {
        profileMode = m
        profileModeStore.profileMode = m.rawValue
        changed()
        reapplyProfileToOwner()
    }

    /// The settings window's remove button: the app goes back to `chatApps`; re-applied like `setProfileMode`.
    public func removeAppProfile(_ bundle: String) {
        appProfiles[bundle] = nil
        appProfileStore.setAppProfiles(AppProfiles.stored(appProfiles))
        changed()
        reapplyProfileToOwner()
    }

    /// docs/spec/macos-shell.md §5.3: no claim, the owner already owns the composition (as the window's other switches go through the owner).
    private func reapplyProfileToOwner() {
        guard let o = owner else { return }
        o.applyProfile(bundle: o.client.bundleIdentifier)
    }

    /// The menu's choice for one app (docs/spec/macos-shell.md §5.3): a value equal to `chatApps`' removes the entry, so the list keeps only the
    /// apps that differ. The caller re-applies the profile and posts the change.
    func setAppProfile(_ bundle: String, _ p: UInt32) {
        appProfiles[bundle] = p == (Shell.chatApps.contains(bundle) ? Shell.chat : Shell.formal) ? nil : p
        appProfileStore.setAppProfiles(AppProfiles.stored(appProfiles))
    }

    /// The menu's choice (sw): stored, and sent to the engine, which recomputes the composition; the
    /// snapshot is for the caller to show (like `setProfile`).
    func setDemote(_ on: Bool) -> CoreResult? {
        demoteOn = on
        demoteStore.demote = on
        defer { changed() }
        return engine?.setDemote(on)
    }

    /// The menu's choice (docs/spec/prediction.md §7): stored, and sent to the engine; the snapshot is for the caller to show.
    func setPrediction(_ on: Bool) -> CoreResult? {
        predictionOn = on
        predictionStore.prediction = on
        defer { changed() }
        return engine?.setPrediction(on)
    }

    /// The settings window's browser switch (docs/spec/prediction.md §9.4): the shell's own switch, nothing goes to the core.
    func setBrowserFirstSyllable(_ on: Bool) {
        browserFirstSyllableOn = on
        predictionStore.browserFirstSyllable = on
        changed()
    }

    /// The settings window's 中英文之間自動加空格 (docs/spec/english-mixed.md §9, §11): the shell's own switch, nothing goes to the core.
    func setSpacing(_ on: Bool) {
        spacingOn = on
        spacingStore.spacing = on
        changed()
    }

    /// The 速度優先 switch (docs/spec/c-abi.md §5.6): stored at once; the engine is built again in the background with the new mode and swapped in
    /// once the composition is empty (`reconcile`, `installIfReady`), as a pack switch is. Until then the current engine keeps serving.
    func setSpeedFirst(_ on: Bool) {
        guard on != speedFirstOn else { return }
        speedFirstOn = on
        assetModeStore.assetMode = on ? "speed" : "memory"
        discardReady()  // a finished build waiting for the composition to end has the old mode
        reconcile()
        changed()
    }

    func setSimplifiedOutput(_ on: Bool) {
        if on { _ = loadSimplifiedConverter() }
        let turnedOff = simplifiedOutputOn && !on
        simplifiedOutputOn = on
        simplifiedOutputStore.simplifiedOutput = on
        changed()
        // An idle trim that ran while it was on kept the converter; arm the next one so it unloads without waiting for typing.
        // While composing, the composition's end arms it.
        if turnedOff { ensureIdleTrimArmed() }
    }

    func convertCommit(_ text: String) -> String {
        guard simplifiedOutputOn else { return text }
        return loadSimplifiedConverter()?.convert(text) ?? text
    }

    /// The menu's choice (docs/spec/prediction.md §6): stored, and sent to the engine; the snapshot is for the caller to show.
    func setAbbreviation(_ on: Bool) -> CoreResult? {
        guard showsAbbreviation else { return nil }
        abbreviationOn = on
        abbreviationStore.abbreviation = on
        defer { changed() }
        return engine?.setAbbreviation(on)
    }

    /// Display-only preference; update the current owner without settling the composition.
    func setEnglishRawPreedit(_ on: Bool) -> CoreResult? {
        englishRawPreeditOn = on
        englishStore.englishRawPreedit = on
        defer { changed() }
        return engine?.setEnglishRawPreedit(on)
    }

    /// Stored, and sent to the engine: it holds from the next English run on, so the snapshot is what is shown already.
    func setEnglishLowerFirst(_ on: Bool) -> CoreResult? {
        englishLowerFirstOn = on
        englishStore.englishLowerFirst = on
        defer { changed() }
        return engine?.setEnglishLowerFirst(on)
    }

    /// Stored, and sent to the engine; the snapshot is for the caller to show (an open run's row and Double Pinyin's unconfirmed keys follow at once).
    func setEnglishOfficialCase(_ on: Bool) -> CoreResult? {
        englishOfficialCaseOn = on
        englishStore.englishOfficialCase = on
        defer { changed() }
        return engine?.setEnglishOfficialCase(on)
    }

    /// The same for the whole list, as `EnglishKeepLower` gives it.
    func setEnglishKeepLower(_ words: [String]) -> CoreResult? {
        englishKeepLower = words
        englishStore.setEnglishKeepLower(words)
        defer { changed() }
        return engine?.setEnglishKeepLower(words)
    }

    /// The menu's choice (docs/spec/english-mixed.md §1.1, §11): stored, and sent to the engine; the snapshot is for the caller to show (turning
    /// it off closes an open English window).
    func setEnglish(_ on: Bool) -> CoreResult? {
        englishOn = on
        englishStore.english = on
        defer { changed() }
        return engine?.setEnglish(on)
    }

    /// The settings window's 模糊輸入 flags (docs/spec/decoder.md §6.1): stored, and sent to the engine, which recomputes the composition
    /// (an accepted syllable keeps decoding whatever the flags are); the snapshot is for the caller to show.
    func setFuzzy(_ flags: UInt32) -> CoreResult? {
        fuzzyFlags = flags & CoreEngine.fuzzyAllMask
        fuzzyStore.fuzzyFlags = fuzzyFlags
        defer { changed() }
        return engine?.setFuzzy(fuzzyFlags)
    }

    /// The settings window's 變調與口語讀音 switch (docs/spec/decoder.md §6.6): stored, and sent to the engine, which recomputes the composition (turned off, the
    /// syllables it accepted are stored as their third tone); the snapshot is for the caller to show.
    func setTone3(_ on: Bool) -> CoreResult? {
        tone3On = on
        fuzzyStore.tone3Sandhi = on
        defer { changed() }
        return engine?.setTone3(on)
    }

    /// The settings window's 重複打同一個位置算英文 choice (docs/spec/english-mixed.md §11): stored, and sent to the engine; the snapshot is for the
    /// caller to show (nothing on screen changes: an English run is text).
    func setEnglishOverwrite(_ on: Bool) -> CoreResult? {
        englishOverwriteOn = on
        englishStore.englishOverwrite = on
        defer { changed() }
        return engine?.setEnglishOverwrite(on)
    }

    /// The settings window's 依按鍵順序判斷英文 choice (docs/spec/english-mixed.md §11): stored, and sent to the engine; the snapshot is for the
    /// caller to show (nothing on screen changes).
    func setEnglishKeyOrder(_ on: Bool) -> CoreResult? {
        englishKeyOrderOn = on
        englishStore.englishKeyOrder = on
        defer { changed() }
        return engine?.setEnglishKeyOrder(on)
    }

    /// The settings window's 快打時鍵序顛倒不當英文 choice (docs/spec/english-mixed.md §1.1, §3.2): stored, and sent to the engine; the snapshot is for
    /// the caller to show (nothing on screen changes).
    func setEnglishReversalGuard(_ on: Bool) -> CoreResult? {
        englishReversalGuardOn = on
        englishStore.englishReversalGuard = on
        defer { changed() }
        return engine?.setEnglishReversalGuard(on)
    }

    /// The settings window's choice (docs/spec/macos-shell.md §8.6.1): stored, and sent to the engine, which applies it
    /// to the next window that opens. An open candidate window keeps its orientation; a prediction row on screen is re-rendered
    /// in the snapshot, for the caller to show. In the app only the settings window calls this, and a click there is inferred
    /// (not measured) to commit the composition and hide the panel, so the row case is reachable through the API and the tests
    /// but not observable from the window as shipped.
    func setCandidateVertical(_ on: Bool) -> CoreResult? {
        candidateVertical = on
        candidateOrientationStore.candidateVertical = on
        defer { changed() }
        return engine?.setCandidateVertical(on)
    }

    /// 從游標右側選字 (docs/spec/keys-and-composition.md §6.1): an open window keeps its range (what is shown changes only with a mark, `Session.settle`).
    func setCandidateForward(_ on: Bool) -> CoreResult? {
        candidateForward = on
        candidateOrientationStore.candidateForward = on
        defer { changed() }
        return engine?.setCandidateForward(on)
    }

    /// The settings window's 選字鍵 (docs/spec/keys-and-composition.md §4.1.6): stored, and sent to the engine, whose next key reads it. An open
    /// window stays; its labels change in the returned snapshot.
    func setSelectionKeys(_ k: SelectionKeys) -> CoreResult? {
        selectionKeys = k
        candidateOrientationStore.selectionKeys = k.rawValue
        defer { changed() }
        return engine?.setSelectionKeys(k)
    }

    /// The settings window's 標點排列 (docs/spec/keys-and-composition.md §8.1): stored, and sent to the engine, whose next key reads it.
    /// What is shown changes only with a mark (`Session.settle`).
    func setPunctLayout(_ layout: PunctLayout) -> CoreResult? {
        punctLayout = layout
        layoutStore.punctLayout = layout.rawValue
        defer { changed() }
        return engine?.setPunctLayout(layout.code)
    }

    /// The settings window's 部分符號使用半形 switch (docs/spec/keys-and-composition.md §8.1): stored (keeping `halfPunctMask` untouched),
    /// and sent to the engine (`0` when off), whose next key reads it. What is shown changes only with a mark (`Session.settle`).
    func setHalfPunct(_ on: Bool) -> CoreResult? {
        halfPunctOn = on
        halfPunctStore.halfPunct = on
        defer { changed() }
        return engine?.setHalfPunct(effectiveHalfPunctMask)
    }

    /// The settings window's 自訂半形符號 mask (docs/spec/keys-and-composition.md §8.1): unknown bits stripped, stored, and sent to the engine
    /// while `halfPunctOn` is true (`0` when off). What is shown changes only with a mark (`Session.settle`).
    func setHalfPunctMask(_ mask: UInt32) -> CoreResult? {
        let clean = mask & CoreEngine.halfPunctAllMask
        halfPunctMask = clean
        halfPunctStore.halfPunctMask = clean
        defer { changed() }
        return engine?.setHalfPunct(effectiveHalfPunctMask)
    }

    /// The settings window's 用 Ctrl 打全形標點 (docs/spec/keys-and-composition.md §4.1.1): stored, and sent to the engine, whose next key reads it.
    /// What is shown changes only with a mark (`Session.settle`).
    func setCtrlPunct(_ on: Bool) -> CoreResult? {
        ctrlPunctOn = on
        halfPunctStore.ctrlPunct = on
        defer { changed() }
        return engine?.setCtrlPunct(on)
    }

    /// The settings window's 圈選加詞 (docs/spec/keys-and-composition.md §4.1.7): stored, and sent to the engine, which takes a mark away.
    func setUserWordMarking(_ on: Bool) -> CoreResult? {
        userWordMarkingOn = on
        halfPunctStore.userWordMarking = on
        defer { changed() }
        return engine?.setUserWordMarking(on)
    }

    /// The settings window's ` 鍵 (docs/spec/keys-and-composition.md §4.1.2, §4.1.5): stored and sent to the engine; an open symbol menu
    /// or leader that the choice no longer has closes in the returned snapshot.
    func setBacktickKey(_ k: BacktickKey) -> CoreResult? {
        backtickKey = k
        halfPunctStore.backtickKey = k.rawValue
        halfPunctStore.symbolMenu = k == .symbols
        defer { changed() }
        return engine.map { Self.send(k, to: $0) }
    }

    /// The core keeps the key in two settings, the symbol menu first (docs/spec/keys-and-composition.md §4.1.5). The second one's snapshot shows both.
    private static func send(_ k: BacktickKey, to e: CoreEngine) -> CoreResult {
        if case .failed(let c) = e.setSymbolMenu(k == .symbols) { return .failed(c) }
        return e.setBacktickKey(k.code)
    }

    /// The settings window's 空白鍵 (docs/spec/keys-and-composition.md §4.1.4): stored, and sent to the engine, whose next Space reads it.
    /// What is shown changes only with a mark (`Session.settle`).
    func setSpaceBehavior(_ b: SpaceBehavior) -> CoreResult? {
        spaceBehavior = b
        halfPunctStore.spaceBehavior = b.rawValue
        defer { changed() }
        return engine?.setSpaceBehavior(b)
    }

    /// The menu's choice (docs/spec/semantic-rerank.md §8.2): stored, and sent to the engine, which recomputes the composition (off: the n-gram
    /// result at once); the snapshot is for the caller to show. A job waiting for the runner is dropped; one running is not applied.
    func setRerank(_ on: Bool) -> CoreResult? {
        rerankOn = on
        rerankStore.rerank = on
#if SHANJIE_TIMING
        if !on, let dropped = rerankPending { Timing.end(dropped.job.timingSeq, 5) }
#endif
        if !on {
            rerankPending = nil
            predDeferred = nil  // stale: the core clears the row and computes it again for the switch
        }
        defer { changed() }
        return engine?.setRerank(on)
    }

    /// The settings window's 強度 (docs/spec/semantic-rerank.md §8.2): stored, and sent to the engine, which recomputes the composition;
    /// the snapshot is for the caller to show (its job uses the new level; one already taken is stale in the core).
    func setRerankLevel(_ level: RerankLevel) -> CoreResult? {
        rerankLevel = level
        rerankStore.rerankLevel = level.rawValue
        defer { changed() }
        guard let engine else { return nil }
        rerankLevelSent.append(level.code)
        return engine.setRerankLevel(level.code)
    }

    /// docs/spec/semantic-rerank.md §8.1: a job taken for `session` from `engine` runs now, or waits if another is running (only the latest waits).
    func enqueueRerank(_ job: RerankJob, session: Session, engine: CoreEngine) {
        let pending = PendingRerank(job: job, session: session, engine: engine)
#if SHANJIE_TIMING
        if rerankRunning != nil, let replaced = rerankPending { Timing.end(replaced.job.timingSeq, 3) }
#endif
        if rerankRunning != nil { rerankPending = pending } else { startRerank(pending) }
    }

    private func startRerank(_ p: PendingRerank) {
        let slot = RunningRerank(p)
        rerankRunning = slot
        slot.handle = rerankRunner.run(slot.job) { [weak self, slot] code in
            self?.rerankFinished(slot, code: code)
        }
    }

    /// On the main thread once run returned: from the runner's `done`, or from Enter's bounded wait. Applied only while the switch
    /// is on, the session still owns the composition and the engine is still the current one (weak references compared with ===);
    /// the core's generation check is the second line.
    private func rerankFinished(_ slot: RunningRerank, code: Int32) {
        // A job is finished once. The second call (the main.async one after Enter's wait got the code, or one from an engine
        // rebuilt meanwhile) finds another job or none here and does nothing: no apply, no flag clear, no second start.
        guard rerankRunning === slot else { return }
        // whatever is returned below, the running state is cleared and a waiting job starts.
        defer {
            rerankRunning = nil
            if let next = rerankPending {
                rerankPending = nil
                startRerank(next)
            }
            flushDeferredPredIfReady()
        }
        guard code == 0 else {
#if SHANJIE_TIMING
            Timing.end(slot.job.timingSeq, 6)
#endif
            Log.shell.error("shanjie_rerank_run failed, code \(code)")
            return
        }
#if SHANJIE_TIMING
        if !rerankOn {
            Timing.end(slot.job.timingSeq, 5)
        } else if slot.session.map({ $0 === owner }) != true || slot.engine.map({ $0 === self.engine }) != true {
            Timing.end(slot.job.timingSeq, 4)
        }
#endif
        guard rerankOn, let session = slot.session, session === owner, let engine = slot.engine, engine === self.engine else { return }
        session.applyRerankJob(slot.job, on: engine)
    }

    /// Enter's bounded wait (docs/spec/keys-and-composition.md §7.3): while a job of `session` for the current engine runs or waits, block
    /// the main thread on the runner until it is done and apply it (`rerankFinished`, the same path as the async completion), all
    /// within one deadline of `enterRerankWaitMS` taken now. No nested run loop and no unbounded wait: after the deadline the jobs
    /// are left as they are and Enter commits what is shown. Not when the core would not apply (a selection is open, or a part is
    /// marked: §4.1.7, where Enter adds what is shown).
    func waitForRerank(session: Session) {
        func mine(_ s: Session?, _ e: CoreEngine?) -> Bool { s === session && e != nil && e === engine }
        func relevant() -> Bool {
            rerankOn && composing && !marking && ((mode == .flypy || mode == .pinyin) ? (candidateSelected == 0 && candidateFirst == 0 && candidateColumns == 0) : candidateSelected < 0)
                && (rerankRunning.map { mine($0.session, $0.engine) } ?? false || rerankPending.map { mine($0.session, $0.engine) } ?? false)
        }
#if SHANJIE_TIMING
        if !relevant() { Timing.enterWait(micros: 0, jobs: 0, timedOut: false) }
#endif
        guard relevant() else { return }
        let deadline = DispatchTime.now() + .milliseconds(enterRerankWaitMS)
#if SHANJIE_TIMING
        let timingStart = Timing.now()
        var timingJobs: UInt64 = 0
        defer { Timing.enterWait(micros: Timing.now() - timingStart, jobs: timingJobs, timedOut: relevant()) }
#endif
        while relevant(), let slot = rerankRunning, let handle = slot.handle, let code = rerankRunner.wait(handle, until: deadline) {
#if SHANJIE_TIMING
            timingJobs += 1
#endif
            rerankFinished(slot, code: code)
        }
    }

    // MARK: the prediction row's jobs (docs/spec/macos-shell.md §14)

    /// A job taken for `session` from `engine` runs now, or waits if another is running (only the latest waits), like `enqueueRerank`. With the model ordering
    /// the row, a job taken while a rerank job of this session and engine is coming (`deferForRerank`: just taken, not yet enqueued) or running is held back
    /// (`predDeferred`) until the rerank finishes; an older queued job is superseded.
    func enqueuePred(_ job: PredJob, session: Session, engine: CoreEngine, seq: Int, deferForRerank: Bool = false) {
        predTaken += 1
        let pending = PendingPred(job: job, session: session, engine: engine, seq: seq)
        if rerankOn && predictionModelOn && (deferForRerank || hasActiveRerank(session: session, engine: engine)) {
            predDeferred = pending
            predQueued = nil
        } else {
            predDeferred = nil
            dispatchPred(pending)
        }
    }

    /// Whether a rerank job of `session` for `engine` runs or waits for the runner.
    func hasActiveRerank(session: Session, engine: CoreEngine) -> Bool {
        func mine(_ s: Session?, _ e: CoreEngine?) -> Bool { s === session && e === engine }
        return rerankRunning.map { mine($0.session, $0.engine) } ?? false || rerankPending.map { mine($0.session, $0.engine) } ?? false
    }

    private func dispatchPred(_ pending: PendingPred) {
        if predRunning != nil { predQueued = pending } else { startPred(pending) }
    }

    func clearDeferredPred() { predDeferred = nil }

    /// The held-back job goes to the runner once no rerank of its session and engine is coming; dropped when its session no longer owns the composition or its
    /// engine is not the current one.
    private func flushDeferredPredIfReady() {
        guard let deferred = predDeferred else { return }
        guard let session = deferred.session, session === owner, let engine = deferred.engine, engine === self.engine else {
            predDeferred = nil
            return
        }
        guard !(rerankOn && predictionModelOn && hasActiveRerank(session: session, engine: engine)) else { return }
        predDeferred = nil
        dispatchPred(deferred)
    }

    private func startPred(_ p: PendingPred) {
        let slot = RunningPred(p)
        predRunning = slot
        predRunner.run(slot.job) { [weak self, slot] code in
            self?.predFinished(slot, code: code)
        }
    }

    /// On the main thread once run returned. Applied only while the session still owns the composition and the engine is still the current one (weak references compared
    /// with ===); the core's generation and owed flag are the second line (code 5).
    private func predFinished(_ slot: RunningPred, code: Int32) {
        guard predRunning === slot else { return }
        defer {
            predRunning = nil
            if let next = predQueued {
                predQueued = nil
                startPred(next)
            }
        }
        guard code == 0 else {
            Log.shell.error("shanjie_pred_run failed, code \(code)")
            return
        }
        guard let session = slot.session, session === owner, let engine = slot.engine, engine === self.engine else { return }
        session.applyPredJob(slot.job, seq: slot.seq, on: engine)
    }

    /// The engine was rebuilt, swapped or switched in place: the one waiting job is stale and goes; one running is not applied (`predFinished` finds another
    /// engine, or the core answers 5).
    private func dropPredJobs() {
        predQueued = nil
        predDeferred = nil
        predWaiting = false
        predWaitGen += 1
    }

    /// Whether any job of the prediction row is with the runner, waiting for it or held back for a rerank (`flicker` is defined on it).
    var predJobComing: Bool { predRunning != nil || predQueued != nil || predDeferred != nil }

    /// An output took a new job: the wait (re)starts for `seq`, with a timer of `predWaitMS`. The previous row stays drawn meanwhile (`Session.apply`).
    func beginPredWait(seq: Int) {
        predWaitGen += 1
        predWaiting = true
        predWaitSeq = seq
        let gen = predWaitGen
        predSchedule(predWaitMS) { [weak self] in self?.predWaitFired(gen) }
    }

    func endPredWait() {
        guard predWaiting else { return }
        predWaiting = false
        predWaitGen += 1
    }

    /// The timer: still the wait it was made for (nothing ended it, no newer job restarted it), so the row is hidden. A later apply that draws it is not a flicker.
    private func predWaitFired(_ gen: Int) {
        guard predWaiting, predWaitGen == gen else { return }
        let hid = rowShown
        let seq = predWaitSeq
        predWaiting = false
        predWaitGen += 1
        guard hid else { return }
        hideCandidates()
        predLog.timeoutHide(seq)
        predLog.row(seq, drawn: false)
    }

    /// The settings switch (docs/spec/lexicon-and-packs.md §4.2; it is not in the menu): the pack is part of the lexicon, so the engine is built again, in the
    /// background (`packsChanged`); the choice is stored at once, the composition is left alone and the new engine takes over when it ends. Same value: nothing happens.
    func setAcgPack(_ on: Bool) {
        guard on != acgPackOn else { return }
        acgPackOn = on
        acgPackStore.acgPack = on
        packsChanged()
        changed()
        Log.shell.debug("word pack switched")
    }

    /// The 經典台詞 switch (docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2): like `setAcgPack`, the pack is part of the lexicon, so the engine is
    /// built again in the background and takes over when the composition ends; the choice is stored at once. Same value: nothing happens.
    func setQuotePack(_ on: Bool) {
        guard on != quotePackOn else { return }
        quotePackOn = on
        quotePackStore.quotePack = on
        packsChanged()
        changed()
        Log.shell.debug("quote pack switched")
    }

    /// The settings switch (docs/spec/lexicon-and-packs.md §4.2, §4.3): the same as `setAcgPack` for the IT+AI pack.
    func setItPack(_ on: Bool) {
        guard on != itPackOn else { return }
        itPackOn = on
        itPackStore.itPack = on
        packsChanged()
        changed()
        Log.shell.debug("it pack switched")
    }

    /// The settings switch (docs/spec/lexicon-and-packs.md §4.2, §8.3): the same as `setItPack` for the beauty and skincare pack.
    func setBeautyPack(_ on: Bool) {
        guard on != beautyPackOn else { return }
        beautyPackOn = on
        beautyPackStore.beautyPack = on
        packsChanged()
        changed()
        Log.shell.debug("beauty pack switched")
    }

    /// The settings switch (docs/spec/lexicon-and-packs.md §4.2, §9.3): the same as `setBeautyPack` for the meme and livestream slang pack.
    func setMemePack(_ on: Bool) {
        guard on != memePackOn else { return }
        memePackOn = on
        memePackStore.memePack = on
        packsChanged()
        changed()
        Log.shell.debug("meme pack switched")
    }

    /// The settings switch (docs/spec/lexicon-and-packs.md §4.2): the same as `setMemePack` for the medical and drug-name pack.
    func setMedicalPack(_ on: Bool) {
        guard on != medicalPackOn else { return }
        medicalPackOn = on
        medicalPackStore.medicalPack = on
        packsChanged()
        changed()
        Log.shell.debug("medical pack switched")
    }

    /// The settings switch (docs/spec/lexicon-and-packs.md §4.2): the same as `setMedicalPack` for the law and regulation pack.
    func setLegalPack(_ on: Bool) {
        guard on != legalPackOn else { return }
        legalPackOn = on
        legalPackStore.legalPack = on
        packsChanged()
        changed()
        Log.shell.debug("legal pack switched")
    }

    /// The settings switch (docs/spec/lexicon-and-packs.md §4.2): the same as `setLegalPack` for the astrology and divination pack.
    func setAstroPack(_ on: Bool) {
        guard on != astroPackOn else { return }
        astroPackOn = on
        astroPackStore.astroPack = on
        packsChanged()
        changed()
        Log.shell.debug("astro pack switched")
    }

    /// The settings switch (docs/spec/lexicon-and-packs.md §4.2): the same as `setAstroPack` for the anime meme quote pack.
    func setAcgmemePack(_ on: Bool) {
        guard on != acgmemePackOn else { return }
        acgmemePackOn = on
        acgmemePackStore.acgmemePack = on
        packsChanged()
        changed()
        Log.shell.debug("acgmeme pack switched")
    }

    /// Whether the core's ASCII state is available, so that it keeps a composition through a switch to English (its `ascii_on()`): the
    /// standard layout with the abbreviation composer off, or Flypy (`mode == .flypy`), whatever the English mixing switch says. Without it a switch to English first sends the
    /// composition (docs/spec/keys-and-composition.md §9.2).
    var asciiOn: Bool { (mode == .standard && !abbreviationOn) || mode == .flypy }

    /// The settings window's 單按 Shift 切換中英: stored; off clears every app's state and the core's (docs/spec/keys-and-composition.md §9.1). The snapshot is shown by the owner.
    func applyShiftToggle(_ on: Bool) {
        shiftToggleOn = on
        shiftToggleStore.shiftToggle = on
        if !on {
            asciiApps.removeAll()
            shiftTap = ShiftTap(side: shiftTap.side)
            if let o = owner { o.pushAscii(false) } else if engineAscii {
                engineAscii = false
                diag.record(.ascii(bundle: "-", english: false))
                dropOnFailure(engine?.setAscii(false))
            }
        }
        changed()
    }

    /// The settings window's 用哪一側的 Shift (docs/spec/keys-and-composition.md §9.1): stored, and the running `ShiftTap` judges the next release by it.
    func setShiftSide(_ side: ShiftTap.Side) {
        shiftTap.side = side
        shiftToggleStore.shiftSide = side.rawValue
        changed()
    }

    /// Creates the engine for the current mode on this thread, from the files, then loads the LM and the current profile (docs/spec/macos-shell.md §2.1: the first build, and a layout
    /// change with no engine to switch or a failed switch). A failure leaves an engine without the LM (still usable) or no engine (every key passes).
    private func build() {
        discardReady()  // this build has the settings of now
        engine = nil  // free the old engine first
        rerankAvailable = false
        rerankLevels = 0
#if SHANJIE_TIMING
        if let dropped = rerankPending { Timing.end(dropped.job.timingSeq, 4) }
#endif
        rerankPending = nil  // the old engine's; one still running is not applied (its engine is gone)
        dropPredJobs()
        predictionModelOn = false
        loadedPackMask = 0
        engineRequestedMask = nil
        engineAllLoaded = false
        // docs/spec/c-abi.md §5.6: the engine takes the process-wide mode when it is created.
        _ = shanjie_set_asset_mode(assetModeCode)
        let result = PackBuild.run(makePlan(shared: nil))
        engineBuilds += result.attempts
        packBuildShared.append(false)
        Shell.log(result.notes)
        readHasCustomShuangpin()
        guard let e = CoreEngine.adopt(result.takeEngine()) else { return }
        _ = setUp(e, result)  // built with the layout of now: nothing to switch
    }

    private func makePlan(shared: SharedParts?) -> PackBuildPlan {
        let counter = engineCounter, free = engineFree
        return PackBuildPlan(
            dataDir: resources.path, packsDir: resources.appendingPathComponent("packs").path, layout: mode.layout, mask: packMask,
            packs: Shell.packTable.map { ($0.bit, $0.file) },
            modelPath: resources.appendingPathComponent("bigram.sjlm").path, tinyPath: resources.appendingPathComponent(Shell.tinyLMFile).path,
            colloquialPath: resources.appendingPathComponent(Shell.colloquialFile).path,
            shared: shared, ops: packBuildOps, counter: counter, engineFree: { counter.freed(); free($0) })
    }

    private static func log(_ notes: [PackBuildNote]) {
        for note in notes {
            switch note {
            case .packsFailed(let code, let kept): Log.shell.error("shanjie_engine_new_packs failed, code \(code); built with packs mask \(kept)")
            case .noPackBuildFailedToo(let code): Log.shell.error("shanjie_engine_new_packs failed, code \(code); the build without packs failed too")
            case .newFailed(let code): Log.shell.error("shanjie_engine_new failed, code \(code)")
            case .rebuiltAfterLM(let code): Log.shell.error("shanjie_engine_load_lm failed, code \(code); building the engine again")
            case .loadLMFailed(let code): Log.shell.error("shanjie_engine_load_lm failed, code \(code)")
            case .loadTinyFailed(let code): Log.shell.error("shanjie_engine_load_tinylm failed, code \(code); no rerank")
            case .loadColloquialFailed(let code): Log.shell.error("shanjie_engine_load_colloquial failed, code \(code); rerank without the colloquial term")
            }
        }
    }

    /// Makes `e` (built by `result`) the current engine: what the build loaded, then every setting the shell holds, with the values of now (docs/spec/macos-shell.md §2.1),
    /// then the layout, when it changed while the engine was being built. False when that switch failed: `e` is not installed and the caller lets it go.
    private func setUp(_ e: CoreEngine, _ result: PackBuildResult) -> Bool {
        loadedPackMask = result.loadedMask
        rerankAvailable = result.tinyLoaded
        engineAllLoaded = result.allLoaded
        engineRequestedMask = result.requestedMask
        if case .failed(let c) = e.setDemote(demoteOn) {
            Log.shell.error("shanjie_engine_set_demote failed, code \(c)")
        }
        if case .failed(let c) = e.setPrediction(predictionOn) {
            Log.shell.error("shanjie_engine_set_prediction failed, code \(c)")
        }
        // docs/spec/macos-shell.md §14.1: the row in the background, from the diagnostic preference as it reads now (absent means on), every engine: the core starts
        // synchronous. The timing log's switch is read here too, and its first line says which of the three ways this engine computes the row.
        let asyncOn = predictionAsyncStore.predictionAsync ?? true
        predictionModelOn = false
        predictionAsyncOn = asyncOn
        let asyncCode = e.setPredAsync(asyncOn)
        if asyncCode != 0 {
            predictionAsyncOn = false
            Log.shell.error("shanjie_engine_set_pred_async failed, code \(asyncCode)")
        }
        // docs/spec/prediction.md §3.3 step 8: the small model orders the background row only when the diagnostic preference `predictionModel` is true
        // (absent means off, docs/spec/macos-shell.md §14.1); never without the background mode.
        let modelWanted = predictionAsyncOn && predictionAsyncStore.predictionModel == true
        if modelWanted {
            let modelCode = e.setPredModel(modelWanted)
            predictionModelOn = modelCode == 0
            if modelCode != 0 {
                Log.shell.error("shanjie_engine_set_pred_model failed, code \(modelCode)")
            }
        }
        predLog.configure(enabled: predictionAsyncStore.predictionTimingLog == true, file: predictionAsyncStore.predictionTimingLogFile)
        predLog.mode(!predictionOn ? "off" : predictionAsyncOn ? "background" : "sync")
        // A rebuilt engine (word pack, load mode) starts with the core's default, so this is sent every time (docs/spec/prediction.md §6).
        if case .failed(let c) = e.setAbbreviation(abbreviationOn) {
            Log.shell.error("shanjie_engine_set_abbreviation failed, code \(c)")
        }
        // And the English mixing switch, every time: a rebuilt engine (word pack, load mode) starts with the core's default, off.
        if case .failed(let c) = e.setEnglish(englishOn) {
            Log.shell.error("shanjie_engine_set_english failed, code \(c)")
        }
        if case .failed(let c) = e.setEnglishRawPreedit(englishRawPreeditOn) {
            Log.shell.error("shanjie_engine_set_english_raw_preedit failed, code \(c)")
        }
        if case .failed(let c) = e.setEnglishLowerFirst(englishLowerFirstOn) {
            Log.shell.error("shanjie_engine_set_english_lower_first failed, code \(c)")
        }
        // And both of docs/spec/english-mixed.md §4.9, every time: an engine starts with the official writings on and without the user's words.
        if case .failed(let c) = e.setEnglishOfficialCase(englishOfficialCaseOn) {
            Log.shell.error("shanjie_engine_set_english_official_case failed, code \(c)")
        }
        if case .failed(let c) = e.setEnglishKeepLower(englishKeepLower) {
            Log.shell.error("shanjie_engine_set_english_keep_lower failed, code \(c)")
        }
        // And the overwrite choice (docs/spec/english-mixed.md §11), every time for the same reason.
        if case .failed(let c) = e.setEnglishOverwrite(englishOverwriteOn) {
            Log.shell.error("shanjie_engine_set_english_overwrite failed, code \(c)")
        }
        // And the ASCII state of the app being served (docs/spec/keys-and-composition.md §9.2): a rebuilt engine starts with it off.
        lastBuiltAscii = engineAscii
        if case .failed(let c) = e.setAscii(engineAscii) {
            Log.shell.error("shanjie_engine_set_ascii failed, code \(c)")
        }
        // And the key-order choice (docs/spec/english-mixed.md §11), every time.
        if case .failed(let c) = e.setEnglishKeyOrder(englishKeyOrderOn) {
            Log.shell.error("shanjie_engine_set_english_key_order failed, code \(c)")
        }
        // And the reversal guard (docs/spec/english-mixed.md §1.1, §3.2), every time.
        if case .failed(let c) = e.setEnglishReversalGuard(englishReversalGuardOn) {
            Log.shell.error("shanjie_engine_set_english_reversal_guard failed, code \(c)")
        }
        // And the 模糊輸入 flags (docs/spec/decoder.md §6.1), every time: the core's default is 0.
        fuzzySent.append(fuzzyFlags)
        if case .failed(let c) = e.setFuzzy(fuzzyFlags) {
            Log.shell.error("shanjie_engine_set_fuzzy failed, code \(c)")
        }
        // And the 變調與口語讀音 switch (docs/spec/decoder.md §6.6), every time.
        tone3Sent.append(tone3On)
        if case .failed(let c) = e.setTone3(tone3On) {
            Log.shell.error("shanjie_engine_set_tone3 failed, code \(c)")
        }
        // Same for the candidate window's orientation (docs/spec/macos-shell.md §8.6.2).
        if case .failed(let c) = e.setCandidateVertical(candidateVertical) {
            Log.shell.error("shanjie_engine_set_candidate_vertical failed, code \(c)")
        }
        // And the candidate range of Space and Down (docs/spec/keys-and-composition.md §6.1).
        if case .failed(let c) = e.setCandidateForward(candidateForward) {
            Log.shell.error("shanjie_engine_set_candidate_forward failed, code \(c)")
        }
        // And the keys that pick a candidate (docs/spec/keys-and-composition.md §4.1.6), every time: the core's default is the digits alone.
        if case .failed(let c) = e.setSelectionKeys(selectionKeys) {
            Log.shell.error("shanjie_engine_set_selection_keys failed, code \(c)")
        }
        // And the punctuation layout (docs/spec/keys-and-composition.md §8.1), every time: the core's default is Apple Zhuyin's.
        if case .failed(let c) = e.setPunctLayout(punctLayout.code) {
            Log.shell.error("shanjie_engine_set_punct_layout failed, code \(c)")
        }
        // And the 27-bit half-width punctuation mask (docs/spec/keys-and-composition.md §8.1), every time: the core's default is 0.
        let halfPunct = effectiveHalfPunctMask
        halfPunctSent.append(halfPunct)
        if case .failed(let c) = e.setHalfPunct(halfPunct) {
            Log.shell.error("shanjie_engine_set_half_punct failed, code \(c)")
        }
        // And rule 1m's Ctrl keys (docs/spec/keys-and-composition.md §4.1.1), every time: the core's default is off.
        if case .failed(let c) = e.setCtrlPunct(ctrlPunctOn) {
            Log.shell.error("shanjie_engine_set_ctrl_punct failed, code \(c)")
        }
        // And 圈選加詞 (docs/spec/keys-and-composition.md §4.1.7), every time: the core's default is off.
        if case .failed(let c) = e.setUserWordMarking(userWordMarkingOn) {
            Log.shell.error("shanjie_engine_set_user_word_marking failed, code \(c)")
        }
        // And the ` key (docs/spec/keys-and-composition.md §4.1.2, §4.1.5), every time: `·` by default on macOS.
        if case .failed(let c) = Self.send(backtickKey, to: e) {
            Log.shell.error("shanjie_engine_set_symbol_menu or set_backtick_key failed, code \(c)")
        }
        // And the Space preference (§4.1.4), every time: the core's default is the rules as they are.
        if case .failed(let c) = e.setSpaceBehavior(spaceBehavior) {
            Log.shell.error("shanjie_engine_set_space_behavior failed, code \(c)")
        }
        // A rebuilt engine starts with the core's default (off since S7c-2c), and load_tinylm leaves the switch alone: the shell's
        // own value is sent every time, so the core's default never decides.
        rerankSent.append(rerankOn)
        if case .failed(let c) = e.setRerank(rerankOn) {
            Log.shell.error("shanjie_engine_set_rerank failed, code \(c)")
        }
        // Rerank strength (docs/spec/semantic-rerank.md §8.2): after load_tinylm and before `engine = e`, the stored level, every build (the core
        // starts at standard); then what the loaded model offers, for the settings window.
        rerankLevelSent.append(rerankLevel.code)
        if case .failed(let c) = e.setRerankLevel(rerankLevel.code) {
            Log.shell.error("shanjie_engine_set_rerank_level failed, code \(c)")
        }
        rerankLevels = e.rerankLevels()
        if case .failed(let c) = e.setProfile(profile) {
            Log.shell.error("shanjie_engine_set_profile failed, code \(c)")
        }
        // s3e: the system's punctuation candidates; without them the core's built-in list stays.
        if let table = punctuation {
            let code = e.setPunctuation(table)
            if code != 0 { Log.shell.error("punctuation candidates: core rejected the system table, code \(code)") }
        }
        // S4: learning stays off (the core's default) until send() or finish() samples the gate.
        if let dir = learningDirectory {
            let code = e.learningOpen(dir: dir.path)
            learningOpenFailed = code != 0
            if code != 0 { Log.shell.error("shanjie_engine_learning_open failed, code \(code)") }
            // Whatever is wrong with the one file, the other is used.
            let words = e.userWordsOpen(dir: dir.path)
            if words != 0 { Log.shell.error("shanjie_engine_user_words_open failed, code \(words)") }
        }
        // The Double Pinyin scheme (docs/spec/keys-and-composition.md §2.3): only a layout 2 engine gets it, and only the custom scheme reads the
        // disk, so a pack swap of a built-in scheme or of another layout does no file I/O here.
        if mode == .flypy { applyStoredShuangpin(to: e) }
        if result.layout != mode.layout, case .failed(let c) = layoutSwitch(e, mode.layout) {
            Log.shell.error("shanjie_engine_set_layout failed, code \(c); building an engine")
            return false
        }
        // MEM-MODE-SWITCH-1: the ASSET-MODE line, as on Windows and Linux, so a measurement can check the mode the engine was built
        // with. R2 (§6) allows static strings only, so each of the eight lines is its own literal; the engine's mode is read here, on the
        // main thread that owns it now.
        switch (e.assetMode == 1, speedFirstOn, assetModeReported) {
        case (false, false, false): Log.shell.notice("ASSET-MODE engine=0 setting=0 site=startup")
        case (false, true, false): Log.shell.notice("ASSET-MODE engine=0 setting=1 site=startup")
        case (true, false, false): Log.shell.notice("ASSET-MODE engine=1 setting=0 site=startup")
        case (true, true, false): Log.shell.notice("ASSET-MODE engine=1 setting=1 site=startup")
        case (false, false, true): Log.shell.notice("ASSET-MODE engine=0 setting=0 site=rebuild")
        case (false, true, true): Log.shell.notice("ASSET-MODE engine=0 setting=1 site=rebuild")
        case (true, false, true): Log.shell.notice("ASSET-MODE engine=1 setting=0 site=rebuild")
        case (true, true, true): Log.shell.notice("ASSET-MODE engine=1 setting=1 site=rebuild")
        }
        assetModeReported = true
        engine = e
        return true
    }

    /// Sends the stored scheme. Microsoft is sent too: an engine switched back to Double Pinyin may still have another one. A custom file that is
    /// missing or refused falls back to Microsoft, in memory only (the caller posts the change: `installIfReady`, `selectLayout`; nothing in `init`).
    private func applyStoredShuangpin(to e: CoreEngine) {
        switch shuangpinScheme {
        case .microsoft:
            break
        case .gb:
            if case .failed(let c) = e.setShuangpinScheme(CoreEngine.shuangpinGB) {
                Log.shell.error("shanjie_engine_set_shuangpin_scheme failed, code \(c)")
            }
            return
        case .custom:
            if let data = shuangpinFileStore?.load() {
                switch e.setShuangpinCustom(data) {
                case .ok:
                    hasCustomShuangpin = true
                    return
                case .failed(let c):
                    Log.shell.error("shanjie_engine_set_shuangpin_custom failed, code \(c)")
                }
            } else {
                Log.shell.error("custom Double Pinyin scheme unavailable, using the default")
            }
            shuangpinScheme = .microsoft
            hasCustomShuangpin = false
        }
        if case .failed(let c) = e.setShuangpinScheme(CoreEngine.shuangpinMicrosoft) {
            Log.shell.error("shanjie_engine_set_shuangpin_scheme failed, code \(c)")
        }
    }

    // MARK: the Double Pinyin scheme (docs/spec/macos-shell.md §9.3)

    /// The settings window's 雙拼方案: stored, and sent to the current engine when it is layout 2 (another layout gets it on the change to layout 2).
    /// 自訂 loads the stored file; a missing or refused one falls back to Microsoft (in memory, explicitly sent) and the choice is not stored.
    func applyShuangpinScheme(_ s: ShuangpinScheme) {
        defer { changed() }
        let live = mode == .flypy ? engine : nil
        switch s {
        case .microsoft, .gb:
            shuangpinScheme = s
            shuangpinStore.shuangpinScheme = s.rawValue
            if let live { finishShuangpinSwitch(live.setShuangpinScheme(s == .gb ? CoreEngine.shuangpinGB : CoreEngine.shuangpinMicrosoft)) }
        case .custom:
            var took = false
            if let data = shuangpinFileStore?.load() {
                took = live.map { finishShuangpinSwitch($0.setShuangpinCustom(data)) } ?? (CoreEngine.validateShuangpin(data) == 0)
            }
            if took {
                shuangpinScheme = .custom
                hasCustomShuangpin = true
                shuangpinStore.shuangpinScheme = s.rawValue
            } else {
                Log.shell.error("custom Double Pinyin scheme unavailable, using the default")
                shuangpinFallback()
            }
        }
    }

    /// An imported scheme, read and validated off the main thread (`ShuangpinImporter`): saved atomically first, then sent to the live layout 2
    /// engine, then the choice and the sanitized name are stored. `nil` on success.
    func importShuangpinCustom(_ data: ShuangpinSchemeData, name: String) -> ShuangpinImportFailure? {
        defer { changed() }
        guard let fileStore = shuangpinFileStore, fileStore.save(data) else {
            Log.shell.error("custom Double Pinyin scheme: saving failed")
            return .save
        }
        if mode == .flypy, let engine, !finishShuangpinSwitch(engine.setShuangpinCustom(data)) {
            _ = fileStore.delete()
            shuangpinStore.shuangpinCustomName = nil
            shuangpinStore.shuangpinScheme = nil
            shuangpinFallback()
            return .invalid
        }
        shuangpinStore.shuangpinCustomName = ShuangpinNameSanitizer.sanitize(name)
        shuangpinStore.shuangpinScheme = ShuangpinScheme.custom.rawValue
        shuangpinScheme = .custom
        hasCustomShuangpin = true
        return nil
    }

    /// 恢復預設: the file (and a stale temporary file) deleted, the name and the choice cleared, Microsoft sent. False when the delete failed.
    func resetShuangpinScheme() -> Bool {
        defer { changed() }
        let deleted = shuangpinFileStore?.delete() ?? true
        if !deleted { Log.shell.error("custom Double Pinyin scheme: deleting failed") }
        shuangpinStore.shuangpinCustomName = nil
        shuangpinStore.shuangpinScheme = nil
        shuangpinFallback()
        hasCustomShuangpin = !deleted && shuangpinFileStore?.load() != nil
        return deleted
    }

    /// Microsoft, in memory, sent to a live layout 2 engine.
    private func shuangpinFallback() {
        shuangpinScheme = .microsoft
        hasCustomShuangpin = false
        if mode == .flypy, let engine { finishShuangpinSwitch(engine.setShuangpinScheme(CoreEngine.shuangpinMicrosoft)) }
    }

    /// A live scheme switch's result. 0: `showEngineSwitch`. 2: refused, state unchanged, nothing reset. Anything else (4: the engine reset itself):
    /// the waiting jobs go and it is handled like a failed key. Returns whether the switch took.
    @discardableResult
    private func finishShuangpinSwitch(_ r: CoreResult) -> Bool {
        if case .failed(let c) = r, c == 2 {
            Log.shell.error("Double Pinyin scheme refused, code \(c)")
            return false
        }
        switch r {
        case .ok(let o):
            showEngineSwitch(o)
            return true
        case .failed(let c):
            dropWaitingJobs()
            if let o2 = owner { o2.failShuangpin(c) } else { dropOnFailure(r) }
            return false
        }
    }

    /// The current engine took another scheme or layout in place: the core cleared the composition and made its jobs stale, so the waiting ones go (one
    /// running gets 5 from the core) and the cleared snapshot is shown by the owner (or the panel hidden).
    private func showEngineSwitch(_ o: CoreOutput) {
        dropWaitingJobs()
        if let o2 = owner { o2.applyEngineSwitch(o) } else {
            hideCandidates()
            composing = false
        }
    }

    private func dropWaitingJobs() {
#if SHANJIE_TIMING
        if let dropped = rerankPending { Timing.end(dropped.job.timingSeq, 4) }
#endif
        rerankPending = nil
        dropPredJobs()
    }

    /// Test hooks: whether a rerank job waits for the runner, and whether a prediction job is queued behind the running one.
    var hasPendingRerank: Bool { rerankPending != nil }
    var hasQueuedPred: Bool { predQueued != nil }
    var hasDeferredPred: Bool { predDeferred != nil }

    // MARK: pack switches (docs/spec/macos-shell.md §2.1, docs/spec/lexicon-and-packs.md §4.1–§4.3)

    /// A pack switch changed `packMask`: a finished build waiting for the composition to end is stale, and an engine is built for the new mask unless one is being built
    /// (then it is built when that one is back) or the current engine was already asked for exactly this.
    private func packsChanged() {
        discardReady()
        reconcile()
    }

    /// Gives a finished build nobody will use to the builder to free (`PackBuilder.dispose`): the main thread never pays for `shanjie_engine_free` here.
    private func discardReady() {
        guard let r = ready else { return }
        ready = nil
        if let e = r.takeEngine() { packBuilder.dispose(consume e) }
    }

    /// Builds the engine for what is wanted now (mask and load mode) when the current one was asked for something else and no build is running.
    private func reconcile() {
        guard !buildInFlight else { return }
        // docs/spec/c-abi.md §5.6, the shell rule: the engine's own load mode is compared with the setting, here and wherever the shell
        // chooses between a rebuild and new_shared; a different mode is a full rebuild (new_shared would keep the old engine's mode).
        let sameMode = engine?.assetMode == assetModeCode
        if engineRequestedMask == packMask, sameMode { return }
        // The shared parts are taken here, on the engine's own thread (a few reference copies); the build owns them from now on.
        var shared: SharedParts?
        if let engine, engineAllLoaded, sameMode {
            let free = sharedFree
            shared = engine.share(free: free).0
        }
        _ = shanjie_set_asset_mode(assetModeCode)
        buildInFlight = true
        let plan = makePlan(shared: shared)
        packBuilder.run({ PackBuild.run(plan) }, done: { [weak self] result in self?.buildDone(result) })
    }

    /// On the main thread, from the builder. A result asked for something other than what is wanted now is dropped (its engine freed by the builder), and the newest wish is built.
    /// Another layout is no reason to drop it: `setUp` switches the engine in place.
    /// A build that made no engine changes nothing: the current engine stays, the stored choices stay, and nothing tries again until the next switch.
    private func buildDone(_ result: PackBuildResult) {
        buildInFlight = false
        engineBuilds += result.attempts
        packBuildShared.append(result.usedShared)
        Shell.log(result.notes)
        guard result.requestedMask == packMask, !result.hasEngine || result.assetMode == assetModeCode else {
            if let e = result.takeEngine() { packBuilder.dispose(consume e) }
            return reconcile()
        }
        guard result.hasEngine else { return }
        ready = result
        installIfReady()
    }

    /// Hops to the main queue so the swap never runs inside the key or menu call that ended the composition.
    private func scheduleInstall() {
        guard ready != nil else { return }
        DispatchQueue.main.async { [weak self] in MainActor.assumeIsolated { self?.installIfReady() } }
    }

    /// The swap: only while the composition is empty and no candidate window or entered prediction row is open (nothing the person is typing is sent for it).
    /// Hide the passive prediction row, free the old engine, send the settings, open the learning file, make the new engine the current one, tell the settings window.
    func installIfReady() {
        guard let result = ready, !composing, candidateSelected < 0 else { return }
        ready = nil
        let start = DispatchTime.now().uptimeNanoseconds
        hideCandidates()
        engine = nil
        rerankAvailable = false
#if SHANJIE_TIMING
        if let dropped = rerankPending { Timing.end(dropped.job.timingSeq, 4) }
#endif
        rerankLevels = 0
        rerankPending = nil
        dropPredJobs()
        predictionModelOn = false
        // Mapped, so that an engine that could not take the layout is freed before `build()` makes another.
        guard let installed = CoreEngine.adopt(result.takeEngine()).map({ setUp($0, result) }) else { return }
        if installed { installNanos.append(DispatchTime.now().uptimeNanoseconds - start) } else { build() }
        changed()
    }

    func setProfile(_ p: UInt32) -> CoreResult? {
        profile = p
        return engine?.setProfile(p)
    }

    func showCandidates(_ list: [String], selected: Int, columns: Int, first: Int, total: Int, vertical: Int, keys: Int, lineRect: NSRect?,
                        appearance: NSAppearance?, level: Int) {
        // Only an exact punctuation mark has a name: a word candidate is never a key of the table.
        let notes = list.map { names[$0] }
        shownVertical = vertical
        shownKeys = keys
        candidateSelected = selected
        candidateFirst = first
        candidateColumns = columns
        hintShown = false
        rowShown = selected < 0 && !list.isEmpty
        endPredWait()
        panel.show(list, notes: notes, selected: selected, columns: columns, first: first, total: total, vertical: vertical, keys: keys,
                   lineRect: lineRect, appearance: appearance, glassTint: glassTint, level: level)
    }

    /// The hint shown while an English run is open (docs/spec/english-mixed.md §4.6).
    static let englishRunHint = "空白：英文斷開"
    /// The hint while a part of the composition is marked (docs/spec/keys-and-composition.md §4.1.7): nothing else tells that Return adds the word
    /// then and does not send the text. Not the word itself (R2).
    static let markingHint = "Return：加入自訂詞"

    /// The hint in the candidate window's place, in the prediction row's orientation. It is not a candidate list, so Page Up /
    /// Down see no vertical window (`verticalOpen` is false for the prediction row).
    func showHint(_ text: String, lineRect: NSRect?, appearance: NSAppearance?, level: Int) {
        shownVertical = candidateVertical ? VerticalLayout.predictions : 0
        shownKeys = 0
        candidateSelected = -1
        candidateFirst = 0
        candidateColumns = 0
        hintShown = true
        rowShown = false
        endPredWait()
        panel.showHint(text, vertical: shownVertical, lineRect: lineRect, appearance: appearance, glassTint: glassTint,
                        level: level)
    }

    func hideCandidates() {
        lineCache = nil
        levelCache = nil
        hintAnchor = nil
        hintShown = false
        shownVertical = 0
        shownKeys = 0
        candidateSelected = -1
        candidateFirst = 0
        candidateColumns = 0
        rowShown = false
        endPredWait()
        panel.hide()
    }

    /// Discards a composition whose owner is gone; there is no client left to clear.
    func discardOrphan() {
        _ = nextApplyGeneration()
        if case .failed(let c) = engine?.reset(mode: 1) {
            Log.shell.error("shanjie_engine_reset failed, code \(c)")
        }
        composing = false
        hideCandidates()
        dropPredJobs()  // the gone owner's jobs hold its text (docs/spec/privacy.md §5.2)
    }
}

/// One IMK controller's view of the shell: its client. The app's IMKInputController forwards
/// every callback here; tests drive it with fake clients, and releasing a Session is IMK
/// releasing the controller.
@MainActor
public final class Session {
    let shell: Shell
    let client: TextClient
    /// docs/spec/english-mixed.md §9: the character before the cursor as far as this session knows it; `nil` when unknown. Cleared when
    /// a composition may start, read from the client by the key that may start it, set to the last character of every commit,
    /// cleared by a pass-through key, a deactivation and an owner change. In the English state with nothing composed (`asciiSpacing`) a
    /// printable key sets it to its character and any other key clears it. Never logged.
    private var spacingPrev: Character?
    /// docs/spec/prediction.md §9.4: this client's bundle ID as last read by `keyBundle` or passed to `applyProfile`; never read
    /// for this rule alone.
    private var bundle: String?
    /// docs/spec/macos-shell.md §2.2: whether a key may use `bundle` without asking the client (a synchronous IPC) again. True only while
    /// `bundle` is a non-empty ID read since this session was last activated or became the owner.
    private var bundleIsCurrent = false
    /// docs/spec/keys-and-composition.md §9.2: the last non-empty bundle ID `activate`, an owner change in `handle` or `toggleAscii` read. Only the key of
    /// the English state (`asciiApp`, and the menu's line `englishState`) falls back to it when a read gives nil; nothing else (profile,
    /// learning) uses it.
    private var knownBundle: String?
    /// Monotonically incremented in `deactivate()` so post-IPC continuations and `handle()` defers can detect
    /// synchronous re-entrant deactivation even when `shell.owner` still points to `self`.
    private var deactivateCount: UInt64 = 0

    public init(shell: Shell, client: TextClient) {
        self.shell = shell
        self.client = client
    }

    /// docs/spec/macos-shell.md §2.2: weak references already read nil here, so an owner that reads nil while the
    /// composition is non-empty means this session (or an earlier owner) is gone: discard.
    isolated deinit {
        if shell.owner == nil && (shell.composing || shell.candidateSelected >= 0) { shell.discardOrphan() }
    }

    // MARK: IMK callbacks

    /// Returns whether the key was consumed. `event` is nil when IMK passes nil.
    public func handle(_ event: NSEvent?) -> Bool {
        shell.flagsHandle(event)  // docs/spec/macos-shell.md §13.1: counted before anything can return, with no engine and with the Shift toggle off too
        guard shell.engine != nil else { return false }
        if let event, event.type == .keyDown, event.keyCode == UInt16(kVK_ANSI_G),
           event.modifierFlags.intersection([.control, .command, .option, .shift]) == [.control, .command] {
            if !event.isARepeat {
                perform(.toggleSimplifiedOutput)
                showCaretHint(shell.simplifiedOutputOn ? "簡體中文輸出：開" : "簡體中文輸出：關")
            }
            return true
        }
        if let event, event.type == .flagsChanged { return handleFlags(event) }
        guard event == nil || event?.type == .keyDown else { return false }
        let deactivates = deactivateCount
        // docs/spec/english-mixed.md §10.3: the key is handled as usual first; the window (when armed) shows after it.
        defer {
            if shell.owner === self && deactivateCount == deactivates {
                shell.showEnglishNoticeIfArmed(caret: currentLineRect())
            }
        }
        shell.shiftTap.keyDown(shiftHeld: event?.modifierFlags.contains(.shift) ?? false)  // docs/spec/keys-and-composition.md §9.1: a key between Shift's press and release spoils the tap
        // docs/spec/keys-and-composition.md §4.1.7: the word was added and the composition is still there, so the repeats of that Return would send it.
        if shell.returnTaken {
            if let event, event.isARepeat, KeyMap.specials[event.keyCode] == KeyMap.enter { return true }
            shell.returnTaken = false
        }
        if shell.wordHintShown {
            shell.wordHintShown = false
            shell.shiftHint?.hide()
        }
        if claim() {
            let bundle = client.bundleIdentifier  // a synchronous IPC: read once for both
            shell.diag.record(.owner(bundle: DiagLog.clean(bundle)))
            applyProfile(bundle: bundle)
            syncAscii(bundle: bundle)
            shell.lastTypingAt = nil  // docs/spec/english-mixed.md §11: an owner change without activateServer counts too
            // docs/spec/english-mixed.md §10.3: for the notice too. Measured in a tart VM (2026-11-05): right after the process
            // starts, the app being typed in gets its keys with no activateServer, so arming only on activate never showed it.
            shell.armEnglishNotice()
        }
        guard shell.owner === self else { return false }
        // docs/spec/english-mixed.md §11: the first typing key after the input method was activated shows which mode is on, after the key
        // is handled (so a key that starts a composition anchors the hint to the marked text), only while the toggle is still on.
        // Due after an activation or owner change (nil) or a pause of at least `modeHintIdleSeconds` (docs/spec/keys-and-composition.md §9.4), and only when
        // typing starts (nothing composed: a candidate pick after a long look is not the start of typing).
        var showModeHint = false
        if let event, Self.isTypingKey(event) {
            let now = shell.idleClock()
            let due = shell.lastTypingAt.map { now - $0 >= Shell.modeHintIdleSeconds } ?? true
            shell.lastTypingAt = now
            showModeHint = due && !shell.composing && shell.candidateSelected < 0 && shell.shiftToggleOn
        }
        defer {
            if showModeHint && shell.owner === self && deactivateCount == deactivates && (shell.composing || shell.candidateSelected < 0) {
                showCaretHint(shell.engineAscii ? "英" : "中")
            }
        }
        // docs/spec/keys-and-composition.md §9.2: English state with nothing composed: keys go to the app, not through the core, except the first letter
        // or digit after a Han character when cjk-spacing is on (`asciiSpacing`, docs/spec/english-mixed.md §9).
        // Rule 1o there (docs/spec/keys-and-composition.md §9.2): Option with a key of the main block types the character the key gives without Option, as Apple
        // Zhuyin's half-width mode does (measured 2026-11-20); the shell sends it itself and eats the key.
        if shell.engineAscii && !shell.composing {
            if let event, !event.modifierFlags.contains(.option) { return asciiSpacing(event) }
            guard let event, event.modifierFlags.contains(.option), let key = Self.asciiKey(event), let c = UnicodeScalar(key.ch) else {
                spacingPrev = nil  // an Option key that passes on (Option+Backspace, Option+arrow) may change the text before the cursor
                return false
            }
            // p is the character the shell typed, as after any commit: an app that updates its text late cannot make the next letter read a Han
            // character and get a space.
            insertCommit(String(c))
            return true
        }
        // The same key with a composition where the core's ASCII state is not available (`asciiOn` false; reached only when the setting or the app changed under an
        // open composition): eaten, nothing typed, the composition stays. Not measured: Apple Zhuyin has no such state.
        if let event, shell.engineAscii, !shell.asciiOn, event.modifierFlags.contains(.option), Self.asciiKey(event) != nil { return true }
        // docs/spec/macos-shell.md §8.6.2: Page Up / Down reach the core only while the vertical window is on screen
        // and no modifier (Shift, Control, Option, Command, Caps Lock) is held; otherwise they are keys outside the tables.
        if let event, shell.verticalOpen, KeyMap.modifiers(event.modifierFlags) == 0, let kind = KeyMap.pageKeys[event.keyCode] {
            return send(ShanjieKey(kind: kind, ch: 0, modifiers: 0))
        }
        guard let event,
              let key = (KeyMap.keypadChars[event.keyCode] != nil
                  ? KeyMap.translate(keyCode: event.keyCode, flags: event.modifierFlags)
                  : (shell.engineAscii && shell.asciiOn ? Self.asciiKey(event) : nil) ?? KeyMap.translate(keyCode: event.keyCode, flags: event.modifierFlags))
        else {
            // nil, or a key outside the tables: never sent to the core.
            if shell.composing {
                finish(mode: 0)
            } else if shell.candidateSelected >= 0 {
                finish(mode: 1)
            }
            return false
        }
        // docs/spec/keys-and-composition.md §7.3: after claim/applyProfile/syncAscii (a profile change would stale the job), right before
        // the commit key (unmodified Space in Flypy/Pinyin, Enter otherwise, and the unmodified Space that commits under 空白鍵's commit mode, §4.1.4)
        // reaches the core, the shown composition catches up with the rerank that is running for it, within the limit.
        if (shell.mode == .flypy || shell.mode == .pinyin) ? (key.kind == KeyMap.space && key.modifiers == 0) : (key.kind == KeyMap.enter || spaceCommits(key)) {
            shell.waitForRerank(session: self)
        }
        return send(key, repeated: event.isARepeat)
    }

    /// docs/spec/keys-and-composition.md §9.2: with a composition open in the English state, a printable key is sent as the character the keyboard
    /// layout made of it (`event.characters`: Shift+1 is `!`), with no modifier bits. With Option held (rule 1o, docs/spec/keys-and-composition.md §9.2), for the keys
    /// of the main block (`KeyMap.ansi`), the character is the one the layout gives with Shift alone applied (`characters(byApplyingModifiers:)` with
    /// the event's Shift bit: Option+Shift+; is `:`). Not `charactersIgnoringModifiers`: measured in a VM with HID-level events (2026-11-21), with Option and
    /// Shift held it carries no Shift either (`;`). `nil` for anything else (Control, Command and Caps Lock keys, Option with any other key, a non-ASCII or multi-character
    /// result, the space bar): those take the usual table.
    static func asciiKey(_ event: NSEvent) -> ShanjieKey? {
        let flags = event.modifierFlags
        let option = flags.contains(.option)
        guard flags.isDisjoint(with: [.control, .command, .capsLock]), !option || KeyMap.ansi[event.keyCode] != nil,
              let chars = option ? event.characters(byApplyingModifiers: flags.intersection(.shift)) : event.characters, chars.unicodeScalars.count == 1, let c = chars.unicodeScalars.first,
              (0x21...0x7E).contains(c.value) else { return nil }
        return ShanjieKey(kind: KeyMap.char, ch: c.value, modifiers: 0)
    }

    /// docs/spec/english-mixed.md §9 (英數狀態): a key in the English state with nothing composed and no Option. With 中英文之間自動加空格 on, a letter or
    /// digit typed right after a Han character goes in as " " + the character, inserted by the shell (the key is eaten); every other key passes on
    /// as before. p: known and not Han -> used as is (no read, so a run of English typed fast in an app that updates its text late gets one space);
    /// unknown or Han -> read again from the client (a click may have moved the cursor), unless learning is paused. A printable key that passes on
    /// sets p to its character; any other key makes p unknown. Terminals and code editors with a Vim mode (`CJKSpacing.asciiExcluded`) always pass on,
    /// as does a client whose bundle ID reads nil or empty (learning is paused for it, so p could never be read). Off: nothing changes.
    private func asciiSpacing(_ event: NSEvent) -> Bool {
        guard shell.spacingOn else { return false }
        guard let key = Self.asciiKey(event), let scalar = UnicodeScalar(key.ch) else { spacingPrev = nil; return false }
        guard let bundle = keyBundle(), !bundle.isEmpty, !CJKSpacing.asciiExcluded(bundle) else { spacingPrev = nil; return false }
        let c = Character(scalar)
        var p = spacingPrev
        if p.map(CJKSpacing.isHan) ?? true {
            p = shell.learningPause(bundle: bundle) != nil ? nil : leftContext(bundle: bundle).last
        }
        spacingPrev = c
        let text = CJKSpacing.apply(previous: p, text: String(c))
        guard text.count > 1 else { return false }
        insertCommit(text)
        return true
    }

    /// docs/spec/keys-and-composition.md §9.1: a `flagsChanged` event is never consumed (the app sees Shift as always); a lone tap switches.
    private func handleFlags(_ event: NSEvent) -> Bool {
        guard shell.shiftToggleOn else { return false }
        let flags = event.modifierFlags
        let others = !flags.isDisjoint(with: [.control, .option, .command, .function])
        // The state of this Shift key from the flags: the device bits (NX_DEVICELSHIFTKEYMASK 0x2, NX_DEVICERSHIFTKEYMASK 0x4), or the
        // generic bit for an event that carries none.
        let raw = flags.rawValue
        let generic = flags.contains(.shift)
        let hasDevice = raw & 0x6 != 0
        let leftDown = hasDevice ? raw & 0x2 != 0 : generic && event.keyCode == 56
        let rightDown = hasDevice ? raw & 0x4 != 0 : generic && event.keyCode == 60
        let outcome = shell.shiftTap.event(keyCode: event.keyCode, leftDown: leftDown, rightDown: rightDown, others: others,
                                           capsLock: flags.contains(.capsLock), now: event.timestamp, processedAt: shell.uptime(),
                                           mouseAgo: shell.mouseAgo)
        // docs/spec/macos-shell.md §13.1: never during secure input (each Shift would tell how many characters of a password needed it).
        if let outcome, shell.diag.enabled, !shell.isSecureInput() {
            shell.diag.record(.shift(right: event.keyCode == 60, outcome: outcome))
        }
        if outcome == .toggled { toggleAscii() }
        return false
    }

    /// docs/spec/keys-and-composition.md §9.2: this app goes to English or back to Chinese. Where the core's ASCII state is not available (`asciiOn` false: Eten,
    /// the abbreviation composer) the composition is sent first, without its unfinished syllable (reset mode 2). The hint shows which one
    /// (docs/spec/keys-and-composition.md §9.4).
    private func toggleAscii() {
        let bundle = liveBundle()  // a synchronous IPC: read once
        if claim() {
            shell.diag.record(.owner(bundle: DiagLog.clean(bundle)))
            applyProfile(bundle: bundle)
        }
        guard shell.owner === self else { return }
        let app = asciiApp(bundle)
        let on = !shell.asciiApps.contains(app)
        if on && shell.composing && !shell.asciiOn {
            finish(mode: 2)
        } else if on && !shell.composing && shell.candidateSelected >= 0 {
            finish(mode: 1)
        }
        if on { shell.asciiApps.insert(app) } else { shell.asciiApps.remove(app) }
        pushAscii(on)
        shell.lastTypingAt = shell.idleClock()  // docs/spec/english-mixed.md §11: this hint already shows the mode
        let shown = showCaretHint(on ? "英" : "中")
        shell.diag.record(.toggle(bundle: DiagLog.clean(bundle), english: on, hintShown: shown))
    }

    /// docs/spec/english-mixed.md §11: a key that types: what `asciiKey` takes without Option (no Control, Option, Command or Caps Lock, one character
    /// `!` to `~`; arrow and function keys carry private-use characters, so they do not count), or a plain space.
    static func isTypingKey(_ event: NSEvent) -> Bool {
        let flags = event.modifierFlags
        return !flags.contains(.option) && asciiKey(event) != nil || (event.characters == " " && flags.isDisjoint(with: [.control, .option, .command]))
    }

    /// Hands the state of the app being typed into to the core (activate, owner change, switch, setting off).
    func syncAscii(bundle: String?) {
        // The key first: `&&` would skip it while the toggle is off, and a session activated then would never learn its `knownBundle`.
        let app = asciiApp(bundle)
        pushAscii(shell.shiftToggleOn && shell.asciiApps.contains(app))
    }

    /// docs/spec/keys-and-composition.md §9.2: the `asciiApps` key for a bundle ID as the caller read it. A nil or empty read (a controller whose client
    /// cannot answer just now) takes this session's `knownBundle`, so a toggle does not land on the shared `""` entry; `""` only for a session
    /// that never read one (docs/spec/keys-and-composition.md §9.2).
    private func asciiApp(_ bundle: String?) -> String {
        if let bundle, !bundle.isEmpty {
            knownBundle = bundle
            return bundle
        }
        return knownBundle ?? ""
    }

    func pushAscii(_ on: Bool) {
        guard on != shell.engineAscii, let engine = shell.engine else { return }
        shell.engineAscii = on
        shell.diag.record(.ascii(bundle: DiagLog.clean(knownBundle), english: on))
        switch engine.setAscii(on) {
        case .ok(let o): apply(o)
        case .failed(let c): _ = fail(c)
        }
    }

    /// docs/spec/keys-and-composition.md §9.4: the hint above the cursor line: the marked text's rectangle while composing, the insertion point's otherwise. No
    /// rectangle, no hint (not the screen corner, not the last place). Returns whether it was shown (docs/spec/macos-shell.md §13.1).
    @discardableResult
    private func showCaretHint(_ text: String) -> Bool {
        guard let panel = shell.shiftHint else { return false }
        guard let rect = shell.owner === self ? currentLineRect() : client.caretRect() else { return false }
        panel.show(text, lineRect: rect, appearance: client.appearance, glassTint: shell.glassTint,
                   level: PanelLevel.above(client: client.windowLevel))
        shell.wordHintShown = false  // the panel shows this one now
        return true
    }

    /// The panel level for this client, from `levelCache` when it holds one.
    /// Does not write `levelCache` here so `apply()` can cache it only after verifying ownership and `applyGeneration`.
    private func panelLevel() -> Int {
        shell.levelCache ?? PanelLevel.above(client: client.windowLevel)
    }

    /// The marked text's rectangle while composing, the insertion point's otherwise; `nil` when the client gives none.
    private func currentLineRect() -> NSRect? {
        shell.composing ? client.lineRect(cursor: shell.composingCursor) : client.caretRect()
    }

    /// docs/spec/macos-shell.md §2.2 order: ownership first, then the profile for this client's app.
    public func activate() {
        let claimed = claim()
        guard shell.owner === self else { return }
        let bundle = client.bundleIdentifier
        if claimed { shell.diag.record(.owner(bundle: DiagLog.clean(bundle))) }
        applyProfile(bundle: bundle)
        syncAscii(bundle: bundle)
        shell.diag.record(.activate(bundle: DiagLog.clean(bundle), owner: shell.owner === self, english: shell.engineAscii))
        shell.flagsBegin(self)
        shell.lastTypingAt = nil  // docs/spec/english-mixed.md §11: the next typing key shows the mode (only while the toggle is on)
        shell.armEnglishNotice()  // docs/spec/english-mixed.md §10.3
    }

    /// Only the owner acts; a late call from any other controller does nothing at all.
    public func deactivate() {
        deactivateCount &+= 1
        spacingPrev = nil
        bundleIsCurrent = false  // the next one that needs the ID asks the client again
        shell.hideEnglishNotice()  // docs/spec/english-mixed.md §10.3: any deactivate, owner or not, only hides the window
        // docs/spec/macos-shell.md §13.1: no bundle read here; the one this session last read.
        let left = DiagLog.Event.deactivate(bundle: DiagLog.clean(bundle), owner: shell.owner === self, english: shell.engineAscii)
        // `flags` right after the deactivate line, at the same moment and with the same bundle; any session, owner or not.
        if let delivery = shell.flagsEnd(self) {
            shell.diag.record(left, .flags(bundle: DiagLog.clean(bundle), delivery: delivery))
        } else {
            shell.diag.record(left)
        }
        guard shell.owner === self else {
            if sentMarked != nil { clearMarkedText() }
            return
        }
        _ = shell.nextApplyGeneration()
        // Never send the composition into a field that has just turned secure.
        if shell.composing {
            finish(mode: shell.isSecureInput() ? 1 : 0)
        } else if shell.candidateSelected >= 0 {
            finish(mode: 1)
        }
        if sentMarked != nil { clearMarkedText() }
        guard shell.owner === self else { return }
        shell.hideCandidates()
        if !shell.composing { shell.ensureIdleTrimArmed() }
    }

    public func commitComposition() {
        guard shell.owner === self else {
            if sentMarked != nil { clearMarkedText() }
            return
        }
        _ = shell.nextApplyGeneration()
        if shell.composing {
            finish(mode: 0)
        } else if shell.candidateSelected >= 0 {
            finish(mode: 1)
        }
        if sentMarked != nil { clearMarkedText() }
        guard shell.owner === self else { return }
        shell.hideCandidates()
    }

    /// A mouse click on a candidate (docs/spec/macos-shell.md §8.1): `i` is its position in the output the panel
    /// shows. The core picks it through the same path as Enter and checks the range (code 2 leaves
    /// everything as it was); the learning gate is sampled first, as for a key.
    /// Returns whether a pick was sent to the core (false: not the owner, the hint is what the panel shows, or S0 turned secure).
    @discardableResult
    public func candidateSelected(at i: Int) -> Bool {
        // The hint is on the panel, not a list: a click on it picks nothing and never reaches the core.
        guard shell.owner === self, let engine = shell.engine, !shell.hintShown else { return false }
        // SEC-SM-05: if an S0 symbol menu click arrives after the field turned secure, discard and close without picking.
        if !shell.composing && shell.isSecureInput() {
            finish(mode: 1)
            return false
        }
        // docs/spec/macos-shell.md §14.3: while the row on screen is the previous one, waiting for its job, a click on it picks nothing (the row it shows is not the engine's).
        if shell.predWaiting && shell.rowShown { return true }
        applyLearningGate(engine)
        switch engine.pick(UInt32(truncatingIfNeeded: i)) {
        case .ok(let o): apply(o, input: true)
        case .failed(2): Log.shell.error("core call failed, code 2")
        case .failed(let c): _ = fail(c)
        }
        return true
    }

    /// The input method menu (docs/spec/macos-shell.md §7).
    public var layout: InputMode { shell.layout }
    public func selectLayout(_ m: InputMode) { shell.selectLayout(m) }

    // MARK: internals

    /// docs/spec/macos-shell.md §2.2: a composition owned by another session goes back to that session's client if it
    /// is still alive, else it is discarded; then this session becomes the owner. Returns whether
    /// the owner changed.
    @discardableResult
    func claim() -> Bool {
        guard shell.owner !== self else { return false }
        if shell.composing || shell.candidateSelected >= 0 {
            if let previous = shell.owner {
                previous.finish(mode: shell.composing ? 0 : 1)
                // If synchronous IPC inside `previous.finish(...)` transferred ownership to a third
                // controller (or already handed ownership to `self`), do not clobber the newer owner.
                guard shell.owner === previous || shell.owner == nil else { return false }
            } else {
                shell.discardOrphan()
            }
        }
        shell.owner?.spacingPrev = nil
        spacingPrev = nil
        // The cached level was the previous client's; a prediction row left up keeps the panel (and the cache) past its owner.
        shell.levelCache = nil
        _ = shell.nextApplyGeneration()
        shell.owner = self
        return true
    }

    /// The menu's demotion switch: the core recomputes the composition and the snapshot is shown, if this
    /// session owns the composition (a toggle mid-composition visibly re-ranks).
    func applyDemote(_ on: Bool) {
        switch shell.setDemote(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The menu's prediction switch: the snapshot is shown, if this session owns the composition.
    func applyPrediction(_ on: Bool) {
        switch shell.setPrediction(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    func applyEnglishRawPreedit(_ on: Bool) {
        switch shell.setEnglishRawPreedit(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    func applyEnglishLowerFirst(_ on: Bool) {
        switch shell.setEnglishLowerFirst(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    func applyEnglishOfficialCase(_ on: Bool) {
        switch shell.setEnglishOfficialCase(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    func applyEnglishKeepLower(_ words: [String]) {
        switch shell.setEnglishKeepLower(words) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The menu's 中英混打 switch: the snapshot is shown, if this session owns the composition.
    func applyEnglish(_ on: Bool) {
        switch shell.setEnglish(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The settings window's 重複打同一個位置算英文 choice: the snapshot is shown, if this session owns the composition.
    func applyEnglishOverwrite(_ on: Bool) {
        switch shell.setEnglishOverwrite(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The settings window's 依按鍵順序判斷英文 choice: the snapshot is shown, if this session owns the composition (it is what was on screen).
    func applyEnglishKeyOrder(_ on: Bool) {
        switch shell.setEnglishKeyOrder(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The settings window's 快打時鍵序顛倒不當英文 choice: the snapshot is shown, if this session owns the composition.
    func applyEnglishReversalGuard(_ on: Bool) {
        switch shell.setEnglishReversalGuard(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The menu's abbreviation switch: the snapshot is shown, if this session owns the composition.
    func applyAbbreviation(_ on: Bool) {
        switch shell.setAbbreviation(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The settings window's 模糊輸入 flags: the snapshot is shown, if this session owns the composition.
    func applyFuzzy(_ flags: UInt32) {
        switch shell.setFuzzy(flags) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The settings window's 變調與口語讀音 switch: the snapshot is shown, if this session owns the composition.
    func applyTone3(_ on: Bool) {
        switch shell.setTone3(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The answer to a setting for the keys to come. By itself it changes nothing on screen (or only what `changes` finds in the snapshot), and then the
    /// client and the panel get no call. But the core takes a mark away with every such setting (docs/spec/keys-and-composition.md §4.1.7), and what
    /// still looks marked would be sent by the next Return: with a mark on screen the snapshot is shown.
    private func settle(_ r: CoreResult?, changes: (CoreOutput) -> Bool = { _ in false }) {
        switch r {
        case .ok(let o)? where shell.owner === self && (shell.marking || changes(o)): apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The orientation setting: the snapshot is shown when its `vertical` value differs from what the panel shows, i.e. a prediction
    /// row that turns (docs/spec/macos-shell.md §8.6.4). An open candidate window keeps its orientation and nothing is on screen
    /// otherwise, so a horizontal composition with no mark sees no client or panel call at all. The row case is reachable only through the API and the
    /// tests: the setting is only in the settings window, where a click is inferred (not measured) to commit the composition
    /// and hide the panel first.
    func applyCandidateVertical(_ on: Bool) {
        settle(shell.setCandidateVertical(on)) { $0.vertical != shell.shownVertical }
    }

    /// 從游標右側選字: an open window keeps its range.
    func applyCandidateForward(_ on: Bool) { settle(shell.setCandidateForward(on)) }

    /// 選字鍵: the letters pick from the next key on, so an open window is drawn again when its labels changed.
    func applySelectionKeys(_ k: SelectionKeys) {
        settle(shell.setSelectionKeys(k)) { $0.candidateKeys != shell.shownKeys }
    }

    /// 圈選加詞: a mark goes at once, and its underline and hint with it.
    func applyUserWordMarking(_ on: Bool) {
        switch shell.setUserWordMarking(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// 標點排列, 部分符號使用半形, 自訂半形符號, 用 Ctrl 打全形標點, 空白鍵.
    func applyPunctLayout(_ layout: PunctLayout) { settle(shell.setPunctLayout(layout)) }
    func applyHalfPunct(_ on: Bool) { settle(shell.setHalfPunct(on)) }
    func applyHalfPunctMask(_ mask: UInt32) { settle(shell.setHalfPunctMask(mask)) }
    func applyCtrlPunct(_ on: Bool) { settle(shell.setCtrlPunct(on)) }
    func applySpaceBehavior(_ b: SpaceBehavior) { settle(shell.setSpaceBehavior(b)) }

    /// ` 鍵: an open symbol menu or leader that the choice no longer has closes at once.
    func applyBacktickKey(_ k: BacktickKey) {
        switch shell.setBacktickKey(k) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The menu's 語意校正 switch: the snapshot is shown, if this session owns the composition.
    func applyRerank(_ on: Bool) {
        switch shell.setRerank(on) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// The settings window's 強度: the snapshot is shown, if this session owns the composition.
    func applyRerankLevel(_ level: RerankLevel) {
        switch shell.setRerankLevel(level) {
        case .ok(let o)? where shell.owner === self: apply(o)
        case .failed(let c)?: _ = fail(c)
        default: break
        }
    }

    /// docs/spec/semantic-rerank.md §8.1: a finished job, for the engine it was taken from (the shell checked that it is current). 0 shows the
    /// snapshot like any output; 5 changes nothing; anything else (4: the engine has reset itself) is handled like a failed key.
    func applyRerankJob(_ job: RerankJob, on engine: CoreEngine) {
#if SHANJIE_TIMING
        let timingSaved = Timing.beginApply()
        defer { Timing.endApply(job.timingSeq, timingSaved) }
#endif
        switch shell.rerankApply(job, engine) {
        case .ok(let o): apply(o)
        case .failed(let c) where c == SHANJIE_NO_CHANGE: break
        case .failed(let c): _ = fail(c)
        }
    }

    /// docs/spec/macos-shell.md §14.2: a finished job of the prediction row, for the engine it was taken from (the shell checked that it is current). 0 shows the
    /// snapshot (the row) like any output, for the key `seq` the job belongs to; 5 changes nothing and does not end the wait (what is on screen is decided by the call
    /// that made the job stale); anything else (4: the engine has reset itself) is handled like a failed key.
    func applyPredJob(_ job: PredJob, seq: Int, on engine: CoreEngine) {
        switch shell.predApply(job, engine) {
        case .ok(let o):
            apply(o, seq: seq)
            // The output hid the row while this job was still coming, and the job brings it back: the flicker of docs/spec/macos-shell.md §14.5.
            if shell.flickerArmed, shell.rowShown {
                shell.predLog.flicker(seq)
                shell.flickerArmed = false
            }
        case .failed(let c) where c == SHANJIE_NO_CHANGE: break
        case .failed(let c): _ = fail(c)
        }
    }

    private enum PredTake { case none, took, failed }

    /// docs/spec/macos-shell.md §14.2: the job the output just applied left, if any (only with the background mode on), goes to the prediction runner. A non-zero take
    /// is handled like apply's 4.
    private func takePred(seq: Int, deferForRerank: Bool) -> PredTake {
        guard shell.predictionAsyncOn, let engine = shell.engine else { return .none }
        let (job, code) = shell.predTake(engine, shell.predFree)
        if code != 0 {
            _ = fail(code)
            return .failed
        }
        guard let job else { return .none }
        shell.enqueuePred(job, session: self, engine: engine, seq: seq, deferForRerank: deferForRerank)
        return .took
    }

    private enum RerankTake { case none, took(RerankJob), failed }

    /// docs/spec/semantic-rerank.md §8.1: the job the output just applied left, if any, taken (counted at once, so every free has its take); `apply` hands it to
    /// the shell's runner after the panel. A non-zero take is handled like apply's 4: composition and panel cleared, only the code logged.
    private func takeRerank() -> RerankTake {
        guard let engine = shell.engine else { return .none }
        let (job, code) = shell.rerankTake(engine, shell.rerankFree)
        if code != 0 {
            _ = fail(code)
            return .failed
        }
        guard let job else { return .none }
        shell.rerankTaken += 1
        return .took(job)
    }

    /// The menu's 這個 App 用聊天設定 (docs/spec/macos-shell.md §5.3): the opposite of this client's profile is stored for its
    /// app, then it is re-applied in `activate()`'s order: `claim()` first sends another session's composition back to its
    /// own client, so `applyProfile` recomputes only this session's profile. The bundle ID is read once (a
    /// synchronous IPC) and passed on. Nothing to store without a bundle ID, and the item is greyed outside `auto`.
    func toggleAppChat() {
        guard let bundle = client.bundleIdentifier, !bundle.isEmpty, shell.profileMode == .auto else { return }
        shell.setAppProfile(bundle, profile(for: bundle) == Shell.chat ? Shell.formal : Shell.chat)
        if claim() { shell.diag.record(.owner(bundle: DiagLog.clean(bundle))) }
        if shell.owner === self { applyProfile(bundle: bundle) }
        shell.changed()
    }

    /// The profile `bundle` (this client's, read by the caller) gets now (docs/spec/macos-shell.md §5.1).
    func profile(for bundle: String?) -> UInt32 {
        Shell.profile(bundle: bundle, mode: shell.profileMode, overrides: shell.appProfiles)
    }

    /// The profile for this client's app, `bundle` being its bundle ID as the caller read it. No owner check: callers claim
    /// first (`activate`, `handle`, `toggleAppChat`) or are the owner (`Shell.reapplyProfileToOwner`).
    fileprivate func applyProfile(bundle: String?) {
        noteBundle(bundle)
        switch shell.setProfile(profile(for: bundle)) {
        case .ok(let o)?: apply(o)
        case .failed(let c)?: _ = fail(c)
        case nil: break
        }
    }

    /// docs/spec/macos-shell.md §2.2: this client's bundle ID for a key. IMK gives a controller one input session for its whole life
    /// (IMKServer.h: "A given controller will only receive communication from a single session"); that the app behind it stays the same is
    /// inferred from that, not measured. So a non-empty ID read by `activate` or an owner change holds until `deactivate`, or until `liveBundle`
    /// reads another. A nil or empty read is never kept: the next key asks again, and the learning gate stays closed until the client answers
    /// (docs/spec/learning.md §3.1).
    private func keyBundle() -> String? {
        if !bundleIsCurrent { noteBundle(client.bundleIdentifier) }
        return bundle
    }

    /// docs/spec/macos-shell.md §2.2: this client's bundle ID read now, for the menu, `finish`, a pick and the Shift toggle. If it is not the one
    /// the keys use, the next key asks again: otherwise the menu could say 學習已暫停 for a client that stopped answering while its keys go on
    /// learning.
    func liveBundle() -> String? {
        let read = client.bundleIdentifier
        if read != bundle { bundleIsCurrent = false }
        return read
    }

    private func noteBundle(_ read: String?) {
        bundle = read
        bundleIsCurrent = !(read ?? "").isEmpty
    }

    /// docs/spec/macos-shell.md §7: whether this client's next key meets the English state; `nil` while the Shift toggle is off, where there is
    /// no such state. The owner's next key uses `engineAscii` as it is (after an activation that read no bundle ID it can differ from the
    /// app's entry); any other session's next key claims first and takes the entry of its app, `bundle` being its ID as the caller read it.
    func englishState(bundle: String?) -> Bool? {
        guard shell.shiftToggleOn else { return nil }
        if shell.owner === self { return shell.engineAscii }
        let app = bundle.flatMap { $0.isEmpty ? nil : $0 } ?? knownBundle ?? ""
        return shell.asciiApps.contains(app)
    }

    /// docs/spec/keys-and-composition.md §4.1.4: whether this key is the Space that commits under 空白鍵's commit mode: unmodified, the cursor at the
    /// end of a composition with no unfinished syllable (Space there is the first tone, which must not wait). An open window is `waitForRerank`'s own check.
    func spaceCommits(_ key: ShanjieKey) -> Bool {
        guard key.kind == KeyMap.space, key.modifiers == 0, shell.spaceBehavior == .commit, shell.composing,
              shell.composingCursor == shell.composingLength else { return false }
        return (shell.engine?.unfinishedSpan()?.length ?? 0) == 0
    }

    /// The single place a key reaches the core.
    func send(_ key: ShanjieKey, repeated: Bool = false) -> Bool {
#if SHANJIE_TIMING
        let timingKey = Timing.keyBegin()
        defer { Timing.keyEnd(timingKey) }
#endif
        guard let engine = shell.engine else { return false }
        let predSeq = shell.predLog.key()  // docs/spec/macos-shell.md §14.5: the key's number and the moment it reached the core
        shell.flickerArmed = false
        let bundle = keyBundle()  // for the gate and the left context's terminal check
        let paused = applyLearningGate(engine, bundle: bundle)
        // docs/spec/keys-and-composition.md §9.2: once per composition, before the key that may start it and so before its
        // first setMarkedText. Only a character key without Control, Option, Command or Caps Lock reads the client here, so
        // pass-through keys outside a composition never read it. The modified keys that can also start a composition (Ctrl+\, rule
        // 1o's Option keys and, with set_ctrl_punct, rule 1m's Control keys) start it without a left context.
        // docs/spec/english-mixed.md §9: p starts as unknown for every key that may start a composition, modifiers or not, and is
        // taken from the same read.
        let opensSymbolMenu = shell.backtickKey == .symbols
            && !shell.engineAscii
            && shell.mode.layout <= 1
            && key.kind == KeyMap.char
            && key.modifiers == 0
            && key.ch == 0x60
        if !shell.composing && shell.candidateSelected < 0 {
            spacingPrev = nil
            if !opensSymbolMenu && key.kind == KeyMap.char && key.modifiers & ~1 == 0 {
                let read = paused ? nil : leftContext(bundle: bundle)
                spacingPrev = read?.last
                let code = engine.setLeftContext(read?.text)
                if code != 0 { Log.shell.error("shanjie_engine_set_left_context failed, code \(code)") }
            }
        }
        if !repeated, let handled = exitCompositionAtBoundary(key, engine: engine, seq: predSeq) { return handled }
        let commitOnly = key.kind == KeyMap.enter && key.modifiers == KeyMap.modifiers(.shift)
            && shell.composing && shell.shiftEnterCommitOnly
        // Hanyu Pinyin eats Shift+Enter without committing. Plain Enter commits its picked text and raw letters.
        var coreKey = key
        if commitOnly && shell.mode == .pinyin { coreKey.modifiers = 0 }
        let deactivates = deactivateCount
        switch engine.key(coreKey) {
        case .ok(let o):
            // docs/spec/macos-shell.md §4: record cross-session Return repeat suppression before client IPC so
            // synchronous deactivation or controller handoff inside `apply()` still swallows held-down Return repeats.
            if o.markedWord != nil { shell.returnTaken = true }
            // handled 0 with nothing to commit is a pure pass-through (docs/spec/keys-and-composition.md §4.1 rules 1 and 22): the
            // core's state is unchanged, so the client is not touched either. The app inserts or moves
            // the cursor by itself then, so p is unknown (docs/spec/english-mixed.md §9).
            let applied = (o.handled || !o.commit.isEmpty) ? apply(o, seq: predSeq, input: true) : true
            if let word = o.markedWord, applied, shell.owner === self, deactivateCount == deactivates { tookReturn(word) }
            if shell.predLog.enabled, let n = engine.predCatchUps() { shell.predLog.catchUps(predSeq, n) }
            // Preserve candidate selection and suppress pass-through only when text was committed.
            let handled = o.handled || (commitOnly && !o.commit.isEmpty)
            if !handled { spacingPrev = nil }
            return handled
        case .failed(let c):
            return fail(c)
        }
    }

    /// An unmodified arrow pointing out of a completed Zhuyin composition confirms
    /// it first. Interior movement, unfinished syllables, open English runs and
    /// candidate/word selections continue to use the normal core rules.
    private func exitCompositionAtBoundary(_ key: ShanjieKey, engine: CoreEngine, seq: Int) -> Bool? {
        let left = key.kind == KeyMap.left
        guard shell.compositionBoundaryNavigation, shell.mode.layout <= 1,
              key.modifiers == 0, left || key.kind == KeyMap.right,
              shell.composing, shell.candidateSelected < 0, !shell.marking,
              let marked = sentMarked, marked.runLength == 0,
              engine.unfinishedSpan()?.length == 0,
              left ? marked.cursor == 0 : marked.cursor == marked.text.utf16.count,
              !shell.isSecureInput() else { return nil }

        // Left needs a real document position: insertText commits at the end,
        // regardless of the marked cursor. Never guess a replacement range.
        let gen = shell.applyGeneration
        let start: Int?
        if left {
            let range = client.markedRange()
            guard shell.applyGeneration == gen, shell.owner === self else { return true }
            guard range.location != NSNotFound, range.length == marked.text.utf16.count,
                  range.location >= 0, range.location <= Int.max - range.length else { return nil }
            let selection = client.selectedRange()
            guard shell.applyGeneration == gen, shell.owner === self else { return true }
            guard selection == NSRange(location: range.location, length: 0) else { return nil }
            start = range.location
        } else {
            start = nil
        }

        let deactivates = deactivateCount
        shell.waitForRerank(session: self)
        guard shell.owner === self, deactivateCount == deactivates, shell.engine === engine else { return true }
        switch engine.key(ShanjieKey(kind: KeyMap.enter, ch: 0, modifiers: 0)) {
        case .failed(let code): return fail(code)
        case .ok(let out):
            let converted = shell.convertCommit(out.commit)
            let committed = shell.spacingOn ? CJKSpacing.apply(previous: spacingPrev, text: converted) : converted
            guard apply(out, seq: seq, input: true),
                  shell.owner === self, deactivateCount == deactivates else { return true }
            // If a client cannot relocate its caret after committing, consume
            // this arrow rather than moving left from the *end* by mistake.
            guard !out.commit.isEmpty, out.preedit.isEmpty else { return true }
            if let start {
                let appliedGen = shell.applyGeneration
                // Don't send a document-relative replacement to a client that
                // changed selection during commit, or still has marked text.
                guard start <= Int.max - committed.utf16.count else { return true }
                let after = client.selectedRange()
                guard shell.owner === self, shell.applyGeneration == appliedGen,
                      deactivateCount == deactivates,
                      after == NSRange(location: start + committed.utf16.count, length: 0) else { return true }
                let remaining = client.markedRange()
                guard shell.owner === self, shell.applyGeneration == appliedGen,
                      deactivateCount == deactivates, !shell.isSecureInput(),
                      remaining.location == NSNotFound || remaining.length == 0 else { return true }
                guard client.moveCaret(to: start), shell.owner === self,
                      shell.applyGeneration == appliedGen, deactivateCount == deactivates else { return true }
            }
            spacingPrev = nil
            return false
        }
    }

    /// docs/spec/keys-and-composition.md §4.1.7: Return was pressed on a marked word. What came of it is said above the line, in a password field
    /// not at all (docs/spec/privacy.md §5.1).
    private func tookReturn(_ word: MarkedWord) {
        shell.returnTaken = true
        if !shell.isSecureInput(), showCaretHint(word.hint) { shell.wordHintShown = true }
    }

    /// reset mode 0 commits to this session's client, 1 discards, 2 commits without the unfinished syllable; either way the client's marked
    /// text and the panel are cleared.
    func finish(mode: UInt32) {
        guard let engine = shell.engine else { return }
        applyLearningGate(engine)
        switch engine.reset(mode: mode) {
        case .ok(let o): apply(o)
        case .failed(let c): _ = fail(c)
        }
    }

    private func insertCommit(_ text: String, addSpacing: Bool = false) {
        let converted = shell.convertCommit(text)
        let output = addSpacing ? CJKSpacing.apply(previous: spacingPrev, text: converted) : converted
        spacingPrev = output.last
        client.insertText(output, replacementRange: NSRange(location: NSNotFound, length: 0))
    }

    /// docs/spec/macos-shell.md §4: commit first, then the preedit (single underline with a thick one over the open English run or the marked
    /// part, caret at cursor_utf16), then the candidates. Returns `false` when synchronous client IPC re-entrancy preempted this call.
    @discardableResult
    private func apply(_ o: CoreOutput, seq: Int? = nil, input: Bool = false) -> Bool {
#if SHANJIE_TIMING
        Timing.applyHit(0)
#endif
        let gen = shell.nextApplyGeneration()
        let seq = seq ?? shell.predLog.seq
        let wasComposing = shell.composing
        let willCompose = !o.preedit.isEmpty
        shell.composingCursor = Int(o.cursorUTF16)
        shell.composingLength = o.preedit.utf16.count
        shell.marking = o.markLength > 0
        // Update `shell.composing` before synchronous client IPC (`insertText` / `setMarkedText`):
        // a client (e.g. Apple Numbers opening its Formula Editor on `=`) can synchronously re-enter
        // `commitComposition`, `deactivate`, or another controller's `activate`/`claim` before
        // `setMarkedText` returns. Updating `composing` first ensures re-entrant commit/deactivate
        // commits and clears marked text instead of skipping cleanup and leaking preedit across clients.
        shell.composing = willCompose
        if !o.commit.isEmpty {
            sentMarked = nil
            insertCommit(o.commit, addSpacing: shell.spacingOn)
            guard shell.applyGeneration == gen, shell.owner === self else { return false }
        }
        if willCompose {
            // docs/spec/macos-shell.md §4: an unchanged composition (Tab into the prediction row) is not sent again. Chromium hands the key
            // to the page before the composition, so a page that moves focus on the key would get the text a second time.
            let marked = Marked(text: o.preedit, cursor: o.cursorUTF16, runStart: o.englishRunStart, runLength: o.englishRunLength,
                                markStart: o.markStart, markLength: o.markLength)
            if marked != sentMarked || !o.commit.isEmpty {
                sentMarked = marked
                client.setMarkedText(Self.marked(o), selectionRange: NSRange(location: o.cursorUTF16, length: 0))
#if SHANJIE_TIMING
                Timing.marked()
#endif
                guard shell.applyGeneration == gen, shell.owner === self else { return false }
            }
        } else if wasComposing || sentMarked != nil {
            clearMarkedText()
            guard shell.applyGeneration == gen, shell.owner === self else { return false }
        }
        shell.noteOutput(input: input)
        shell.predLog.marked(seq)
        // docs/spec/macos-shell.md §14.2: the job this output left (the row is owed: the output carries none) goes to the prediction runner before the panel is
        // decided, because the decision depends on whether one is coming.
        // PROP-3AB-RERANK-PRED: the rerank job is taken first, so a row job taken with it is held back until it has run (`Shell.enqueuePred`).
        let rerank = takeRerank()
        var rerankJob: RerankJob?
        switch rerank {
        case .failed: return false
        case .took(let job): rerankJob = job
        case .none: break
        }
        let deferForRerank = rerankJob != nil || shell.engine.map { shell.hasActiveRerank(session: self, engine: $0) } == true
        let took = takePred(seq: seq, deferForRerank: deferForRerank)
        if took == .failed { return false }
        // Nothing owed any more (a clearing key, a window, a hint, a synchronous row): a held-back job is stale.
        if took == .none && shell.engine?.predPending() != true { shell.clearDeferredPred() }
        // docs/spec/english-mixed.md §4.6: an open English run in Chinese mode has no candidates, so the hint takes the window's place.
        var hint = o.candidates.isEmpty && o.englishRunLength > 0 && !shell.engineAscii ? (text: Shell.englishRunHint, start: o.englishRunStart) : nil
        // docs/spec/keys-and-composition.md §4.1.7: with a mark there is no run and no window, and its hint takes the place. In a password field
        // there is none (docs/spec/privacy.md §5.1).
        if shell.marking, !shell.isSecureInput() { hint = (Shell.markingHint, o.markStart) }
        // docs/spec/macos-shell.md §14.3: waiting for a row, an output without one leaves the previous row drawn (inert) when it took a new job, and when it took none
        // but the core still owes the row (a key it ate, a setting that changes the look): the job in hand applies later and draws the row. Anything else decides
        // the panel as ever (an output with a row, a window or a hint; nothing owed any more).
        let rowless = o.candidates.isEmpty && hint == nil
        let keeps = rowless && (took == .took ? shell.rowShown : shell.predWaiting && shell.engine?.predPending() == true)
        if keeps {
            // the row on screen stays
        } else if rowless || hidesFirstSyllableRow(o) {
            let hadRow = shell.rowShown, waiting = shell.predWaiting
            shell.hideCandidates()
            if hadRow {
                shell.predLog.row(seq, drawn: false)
                if waiting && shell.predJobComing { shell.flickerArmed = true }
            }
        } else {
            let cursor = Int(o.cursorUTF16)
            if let (text, start) = hint {
                // Anchored at the start of the run or of the marked part, asked once per start (the cursor moves a letter per key; the start does not).
                let rect: NSRect?
                let cached: Bool
                if let a = shell.hintAnchor, a.start == start {
                    rect = a.rect
                    cached = true
                } else {
                    rect = client.lineRect(cursor: start)
                    cached = false
                }
                let appearance = client.appearance
                let level = panelLevel()
                guard shell.applyGeneration == gen, shell.owner === self else { return false }
                shell.levelCache = level
                if !cached { shell.hintAnchor = (start, rect) }
                shell.showHint(text, lineRect: rect, appearance: appearance, level: level)
            } else {
                shell.hintAnchor = nil
                let rect: NSRect?
                let cacheLine: Bool
                if o.preedit.isEmpty {
                    // S0 candidate popup (two-level symbol menu with empty marked text): lineRect(cursor:) returns nil
                    // when markedRange().length == 0, so query caretRect() and never reuse a stale preedit lineCache.
                    shell.lineCache = nil
                    rect = client.caretRect()
                    cacheLine = false
                } else if let c = shell.lineCache, c.preedit == o.preedit, c.cursor == cursor {
                    rect = c.rect
                    cacheLine = false
                } else {
                    rect = client.lineRect(cursor: cursor)
                    cacheLine = true
                }
                let appearance = client.appearance
                let level = panelLevel()
                guard shell.applyGeneration == gen, shell.owner === self else { return false }
                shell.levelCache = level
                if cacheLine { shell.lineCache = (o.preedit, cursor, rect) }
                shell.showCandidates(o.candidates, selected: o.selected, columns: o.columns, first: o.first, total: o.total,
                                     vertical: o.vertical, keys: o.candidateKeys, lineRect: rect, appearance: appearance,
                                     level: level)
                if shell.rowShown { shell.predLog.row(seq, drawn: true) }
            }
        }
        if took == .took { shell.beginPredWait(seq: seq) }
        if let rerankJob, let engine = shell.engine {
#if SHANJIE_TIMING
            rerankJob.timingSeq = Timing.took()
#endif
            shell.enqueueRerank(rerankJob, session: self, engine: engine)
        }
        return true
    }

    /// docs/spec/prediction.md §9.2, §9.4: a passive prediction row for the first syllable, in a browser, is not shown.
    func hidesFirstSyllableRow(_ o: CoreOutput) -> Bool {
        guard shell.mode != .flypy && shell.mode != .pinyin && o.selected == -1 && !o.candidates.isEmpty && shell.browserFirstSyllableOn && !shell.abbreviationOn
            && bundle.map(Shell.browserApps.contains) == true else { return false }
        let unfinished = shell.engine?.unfinishedSpan().map { NSRange(location: $0.start, length: $0.length) }
        return Shell.singleSyllable(o.preedit, unfinished: unfinished)
    }

    /// docs/spec/macos-shell.md §4, docs/spec/english-mixed.md §4.6 and docs/spec/keys-and-composition.md §4.1.7: the preedit with a single
    /// underline, and a thick one over the open English run or the marked part (clamped to the text, so a wrong range from the core can never throw).
    static func marked(_ o: CoreOutput) -> NSAttributedString {
        let text = NSMutableAttributedString(
            string: o.preedit, attributes: [.underlineStyle: NSUnderlineStyle.single.rawValue])
        for (start, length) in [(o.englishRunStart, o.englishRunLength), (o.markStart, o.markLength)] {
            let range = NSIntersectionRange(NSRange(location: start, length: length), NSRange(location: 0, length: text.length))
            if range.length > 0 {
                text.addAttribute(.underlineStyle, value: NSUnderlineStyle.thick.rawValue, range: range)
            }
        }
        return text
    }

    /// docs/spec/macos-shell.md §4, non-zero return code: the core discards its composition too (reset mode 1; it
    /// does so by itself only on code 4), then the marked text and the panel are cleared and the
    /// key passes. Nothing but the code is recorded.
    private func fail(_ code: Int32) -> Bool {
#if SHANJIE_TIMING
        Timing.applyHit(2)
#endif
        let gen = shell.nextApplyGeneration()
        Log.shell.error("core call failed, code \(code)")
        if case .failed(let c)? = shell.engine?.reset(mode: 1) {
            Log.shell.error("shanjie_engine_reset failed, code \(c)")
        }
        shell.composing = false
        clearMarkedText()
        guard shell.applyGeneration == gen else { return false }
        shell.hideCandidates()
        shell.clearDeferredPred()
        return false
    }

    private func clearMarkedText() {
        sentMarked = nil
        client.setMarkedText(NSAttributedString(string: ""), selectionRange: NSRange(location: 0, length: 0))
#if SHANJIE_TIMING
        Timing.marked()
#endif
    }

    /// docs/spec/macos-shell.md §4: the marked text this session last sent to its client (nil after clearing it).
    private struct Marked: Equatable { let text: String; let cursor: Int; let runStart: Int; let runLength: Int; let markStart: Int; let markLength: Int }
    private var sentMarked: Marked?
}

extension Session {
    /// The cleared snapshot of a layout or Double Pinyin scheme switch (docs/spec/macos-shell.md §2.1, §9.3): shown like any output, so the marked text goes.
    func applyEngineSwitch(_ o: CoreOutput) { apply(o) }
    /// A failed scheme switch (4: the engine has reset itself): handled like a failed key.
    func failShuangpin(_ code: Int32) { _ = fail(code) }
}
