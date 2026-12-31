import AppKit
import Carbon
import InputMethodKit
import ShanjieInstall
import ShanjieKit
import ShanjieObjC
import os

// docs/spec/install-and-update.md, docs/spec/macos-shell.md §2.2, §6. Arguments: none (run as the input method), exactly
// `install`, or exactly `--selftest`. Anything else exits non-zero before touching anything.
// Output is fixed text only (R2): no paths, bundle IDs or input.

func say(_ message: String) {
    FileHandle.standardError.write(Data("\(message)\n".utf8))
}

/// docs/spec/install-and-update.md, through ShanjieInstall (shared with the installer). Run on
/// the installed copy, by scripts/install-ime.sh or by the user after `brew install`. Exit 3 means
/// the mode is not listed yet or the input method is not accepted yet (add it in System Settings >
/// Keyboard > Input Sources); 1 is any other failure. docs/spec/install-and-update.md §5.8: registration runs
/// only when the system does not know the mode yet or an earlier version's mode is enabled. When
/// it is skipped as not accepted, this waits up to 5 s for the system to take the input method
/// (calling nothing that changes TIS state) before giving up with 3.
func install() -> Int32 {
    guard let bundleID = Bundle.main.bundleIdentifier else {
        say("install: no bundle identifier")
        return 1
    }
    let result = Registration.run(bundleURL: Bundle.main.bundleURL, bundleID: bundleID, defaults: .standard)
    let accepted = Registration.waitUntilAccepted(result, isAccepted: { Registration.isAccepted(bundleID: bundleID) })
    let report = InstallCommand.report(result, acceptedAfterWait: accepted)
    for line in report.messages { say(line) }
    return report.exitCode
}

/// The chosen keyboard layout, in the app's own UserDefaults domain (its bundle ID), key `layout`
/// (docs/spec/macos-shell.md §7). Only the running input method creates this; tests use MemoryLayoutStore.
@MainActor
final class DefaultsLayoutStore: LayoutStore {
    var shiftEnterCommitOnly: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "shiftEnterCommitOnly")) }
        set { UserDefaults.standard.set(newValue, forKey: "shiftEnterCommitOnly") }
    }

    var layout: String? {
        get { UserDefaults.standard.string(forKey: "layout") }
        set { UserDefaults.standard.set(newValue, forKey: "layout") }
    }
    /// The 標點排列 choice (docs/spec/keys-and-composition.md §8.1), key `punctLayout`: `apple`, `mcbopomofo`, or `pinyin`; absent means `apple`.
    var punctLayout: String? {
        get { UserDefaults.standard.string(forKey: "punctLayout") }
        set { UserDefaults.standard.set(newValue, forKey: "punctLayout") }
    }
}

/// The "avoid ranking sensitive words first" switch (docs/spec/decoder.md §2.4),
/// key `demoteSensitive` in the same domain; absent means on. Only the running input method creates this.
@MainActor
final class DefaultsDemoteStore: DemoteStore {
    var demote: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "demoteSensitive")) }
        set { UserDefaults.standard.set(newValue, forKey: "demoteSensitive") }
    }
}

/// The "即時預測" switch (docs/spec/prediction.md §7), key `prediction` in the same domain; absent means on.
@MainActor
final class DefaultsPredictionStore: PredictionStore {
    var prediction: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "prediction")) }
        set { UserDefaults.standard.set(newValue, forKey: "prediction") }
    }
    /// docs/spec/prediction.md §9.4, key `browserFirstSyllable`; absent means off.
    var browserFirstSyllable: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "browserFirstSyllable")) }
        set { UserDefaults.standard.set(newValue, forKey: "browserFirstSyllable") }
    }
}

/// The 速度優先 switch (docs/spec/c-abi.md §5.6): UserDefaults `assetMode`, `"memory"` or `"speed"`; unset is memory first.
@MainActor
final class DefaultsAssetModeStore: AssetModeStore {
    var assetMode: String? {
        get { UserDefaults.standard.string(forKey: "assetMode") }
        set { UserDefaults.standard.set(newValue, forKey: "assetMode") }
    }
}

@MainActor
final class DefaultsSimplifiedOutputStore: SimplifiedOutputStore {
    var simplifiedOutput: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "simplifiedOutput")) }
        set { UserDefaults.standard.set(newValue, forKey: "simplifiedOutput") }
    }
}

/// The diagnostic preferences of the prediction row's background mode (docs/spec/macos-shell.md §14.1, §14.4), not in the settings window; `defaults write` only.
/// `predictionAsync`: absent means on, read when an engine is built. `predictionModel`: absent means off, read when an engine is built.
/// `predictionTimingLog`: absent means off. `predictionTimingLogFile`: where the log is appended. Both are read only in a build that has the log
/// (`PredTimingLog.compiledIn`), and only from this program's own domain.
@MainActor
final class DefaultsPredictionAsyncStore: PredictionAsyncStore {
    var predictionAsync: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "predictionAsync")) }
        set { UserDefaults.standard.set(newValue, forKey: "predictionAsync") }
    }
    var predictionModel: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "predictionModel")) }
        set { UserDefaults.standard.set(newValue, forKey: "predictionModel") }
    }
    var predictionTimingLog: Bool? {
        get {
            #if DEBUG || SHANJIE_TIMING
            StoredValue.bool(PredTimingLog.ownPreference("predictionTimingLog"))
            #else
            nil
            #endif
        }
        set { UserDefaults.standard.set(newValue, forKey: "predictionTimingLog") }
    }
    var predictionTimingLogFile: String? {
        get {
            #if DEBUG || SHANJIE_TIMING
            PredTimingLog.ownPreference("predictionTimingLogFile") as? String
            #else
            nil
            #endif
        }
        set { UserDefaults.standard.set(newValue, forKey: "predictionTimingLogFile") }
    }
}

/// The "可省略韻母" switch (docs/spec/prediction.md §6), key `abbreviation` in the same domain; absent means off.
@MainActor
final class DefaultsAbbreviationStore: AbbreviationStore {
    var abbreviation: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "abbreviation")) }
        set { UserDefaults.standard.set(newValue, forKey: "abbreviation") }
    }
}

/// The "中英文之間自動加空格" switch (docs/spec/english-mixed.md §9, §11), key `cjkSpacing`; absent means off.
@MainActor
final class DefaultsSpacingStore: SpacingStore {
    var spacing: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "cjkSpacing")) }
        set { UserDefaults.standard.set(newValue, forKey: "cjkSpacing") }
    }
}

/// The "中英混打（實驗）" switch (docs/spec/english-mixed.md §1.1, §11), key `english` in the same domain; absent means on (docs/spec/english-mixed.md §1.1, §11), a saved value wins.
@MainActor
final class DefaultsEnglishStore: EnglishStore {
    var englishRawPreedit: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "englishRawPreedit")) }
        set { UserDefaults.standard.set(newValue, forKey: "englishRawPreedit") }
    }
    var englishLowerFirst: Bool? {
        get { UserDefaults.standard.object(forKey: "englishLowerFirst") as? Bool }
        set { UserDefaults.standard.set(newValue, forKey: "englishLowerFirst") }
    }
    /// 自動套用英文正式寫法 (docs/spec/english-mixed.md §4.9), key `englishOfficialCase`; absent means true.
    var englishOfficialCase: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "englishOfficialCase")) }
        set { UserDefaults.standard.set(newValue, forKey: "englishOfficialCase") }
    }
    /// 保留小寫清單, key `englishKeepLower`: an array of words, read back raw (`EnglishKeepLower.parse` filters it); no words removes the key.
    var englishKeepLower: Any? { UserDefaults.standard.object(forKey: "englishKeepLower") }
    func setEnglishKeepLower(_ words: [String]) {
        if words.isEmpty {
            UserDefaults.standard.removeObject(forKey: "englishKeepLower")
        } else {
            UserDefaults.standard.set(words, forKey: "englishKeepLower")
        }
    }
    var english: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "english")) }
        set { UserDefaults.standard.set(newValue, forKey: "english") }
    }
    /// The 重複打同一個位置算英文 choice (docs/spec/english-mixed.md §11), key `englishOverwrite`; absent means false (docs/spec/english-mixed.md §10.1; true before that).
    var englishOverwrite: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "englishOverwrite")) }
        set { UserDefaults.standard.set(newValue, forKey: "englishOverwrite") }
    }
    /// The 快打時鍵序顛倒不當英文 choice (docs/spec/english-mixed.md §1.1, §3.2), key `englishReversalGuard`; absent means true.
    var englishReversalGuard: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "englishReversalGuard")) }
        set { UserDefaults.standard.set(newValue, forKey: "englishReversalGuard") }
    }
    /// The 依按鍵順序判斷英文 choice (docs/spec/english-mixed.md §11), key `englishKeyOrder`; absent means true (zhen-revert).
    var englishKeyOrder: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "englishKeyOrder")) }
        set { UserDefaults.standard.set(newValue, forKey: "englishKeyOrder") }
    }
}

/// The 模糊輸入 flags (docs/spec/decoder.md §6.1), key `fuzzyFlags` (an integer) in the same domain; absent means 0.
@MainActor
final class DefaultsFuzzyStore: FuzzyStore {
    var fuzzyFlags: UInt32? {
        get { StoredValue.uint32(UserDefaults.standard.object(forKey: "fuzzyFlags")) }
        set { UserDefaults.standard.set(newValue.map { Int($0) }, forKey: "fuzzyFlags") }
    }
    /// The 變調與口語讀音 switch (docs/spec/decoder.md §6.6), key `tone3Sandhi`; absent means true.
    var tone3Sandhi: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "tone3Sandhi")) }
        set { UserDefaults.standard.set(newValue, forKey: "tone3Sandhi") }
    }
}

/// The "部分符號使用半形" switch and its 27-bit mask (docs/spec/keys-and-composition.md §8.1), keys `halfPunct` (Bool, absent
/// means false) and `halfPunctMask` (integer, absent means `CoreEngine.halfPunctDefaultMask`) in the same domain.
@MainActor
final class DefaultsHalfPunctStore: HalfPunctStore {
    /// 用 Ctrl 打全形標點 (docs/spec/keys-and-composition.md §4.1.1), key `ctrlPunct` (Bool); absent means off.
    var ctrlPunct: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "ctrlPunct")) }
        set { UserDefaults.standard.set(newValue, forKey: "ctrlPunct") }
    }
    /// ` 鍵 (docs/spec/keys-and-composition.md §4.1.5), key `backtickKey` (String: dot, leader or symbols); absent or unknown, `symbolMenu` decides.
    var backtickKey: String? {
        get { UserDefaults.standard.string(forKey: "backtickKey") }
        set { UserDefaults.standard.set(newValue, forKey: "backtickKey") }
    }

    /// The on/off preference before `backtickKey`, key `symbolMenu` (Bool): true is its symbol menu. Still written, for an earlier version.
    var symbolMenu: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "symbolMenu")) }
        set { UserDefaults.standard.set(newValue, forKey: "symbolMenu") }
    }
    /// 空白鍵 (docs/spec/keys-and-composition.md §4.1.4), key `spaceBehavior` (String: original, commit or compose); absent or unknown means original.
    var spaceBehavior: String? {
        get { UserDefaults.standard.string(forKey: "spaceBehavior") }
        set { UserDefaults.standard.set(newValue, forKey: "spaceBehavior") }
    }
    /// 圈選加詞 (docs/spec/keys-and-composition.md §4.1.7), key `userWordMarking` (Bool); absent means off.
    var userWordMarking: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "userWordMarking")) }
        set { UserDefaults.standard.set(newValue, forKey: "userWordMarking") }
    }
    var halfPunct: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "halfPunct")) }
        set { UserDefaults.standard.set(newValue, forKey: "halfPunct") }
    }
    var halfPunctMask: UInt32? {
        get { StoredValue.uint32(UserDefaults.standard.object(forKey: "halfPunctMask")) }
        set {
            if let newValue {
                UserDefaults.standard.set(Int(newValue), forKey: "halfPunctMask")
            } else {
                UserDefaults.standard.removeObject(forKey: "halfPunctMask")
            }
        }
    }
}

/// The "動漫與遊戲詞" switch (docs/spec/lexicon-and-packs.md §4.1, §4.2), key `acgPack` in the same domain; absent means on.
@MainActor
final class DefaultsAcgPackStore: AcgPackStore {
    var acgPack: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "acgPack")) }
        set { UserDefaults.standard.set(newValue, forKey: "acgPack") }
    }
}

/// The "經典台詞" switch (docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2), key `quotePack` in the same domain; absent means **off**.
@MainActor
final class DefaultsQuotePackStore: QuotePackStore {
    var quotePack: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "quotePack")) }
        set { UserDefaults.standard.set(newValue, forKey: "quotePack") }
    }
}

/// The "資訊與 AI 詞" switch (docs/spec/lexicon-and-packs.md §4.2, §4.3), key `itPack` in the same domain; absent means on.
@MainActor
final class DefaultsItPackStore: ItPackStore {
    var itPack: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "itPack")) }
        set { UserDefaults.standard.set(newValue, forKey: "itPack") }
    }
}

/// The "美妝與保養詞" switch (docs/spec/lexicon-and-packs.md §4.2, §8.3), key `beautyPack` in the same domain; absent means on.
@MainActor
final class DefaultsBeautyPackStore: BeautyPackStore {
    var beautyPack: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "beautyPack")) }
        set { UserDefaults.standard.set(newValue, forKey: "beautyPack") }
    }
}

/// The "迷因與實況用語" switch (docs/spec/lexicon-and-packs.md §4.2, §9.3), key `memePack` in the same domain; absent means on.
@MainActor
final class DefaultsMemePackStore: MemePackStore {
    var memePack: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "memePack")) }
        set { UserDefaults.standard.set(newValue, forKey: "memePack") }
    }
}

/// The "醫學與藥品詞" switch (docs/spec/lexicon-and-packs.md §4.2), key `medicalPack` in the same domain; absent means **off**.
@MainActor
final class DefaultsMedicalPackStore: MedicalPackStore {
    var medicalPack: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "medicalPack")) }
        set { UserDefaults.standard.set(newValue, forKey: "medicalPack") }
    }
}

/// The "法律與法規詞" switch (docs/spec/lexicon-and-packs.md §4.2), key `legalPack` in the same domain; absent means **off**.
@MainActor
final class DefaultsLegalPackStore: LegalPackStore {
    var legalPack: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "legalPack")) }
        set { UserDefaults.standard.set(newValue, forKey: "legalPack") }
    }
}

/// The "命理與占星詞" switch (docs/spec/lexicon-and-packs.md §4.2), key `astroPack` in the same domain; absent means **off**.
@MainActor
final class DefaultsAstroPackStore: AstroPackStore {
    var astroPack: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "astroPack")) }
        set { UserDefaults.standard.set(newValue, forKey: "astroPack") }
    }
}

/// The "動畫迷因台詞" switch (docs/spec/lexicon-and-packs.md §4.2), key `acgmemePack` in the same domain; absent means **off**.
@MainActor
final class DefaultsAcgmemePackStore: AcgmemePackStore {
    var acgmemePack: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "acgmemePack")) }
        set { UserDefaults.standard.set(newValue, forKey: "acgmemePack") }
    }
}

/// The 單按 Shift 切換中英 switch (docs/spec/keys-and-composition.md §9.1), key `shiftToggle` in the same domain; absent means off (docs/spec/english-mixed.md §10.1; on before that).
@MainActor
final class DefaultsShiftToggleStore: ShiftToggleStore {
    var shiftToggle: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "shiftToggle")) }
        set { UserDefaults.standard.set(newValue, forKey: "shiftToggle") }
    }
    /// The 用哪一側的 Shift choice (docs/spec/keys-and-composition.md §9.1), key `shiftSide`: `both`, `right` or `left`; absent means `both`.
    var shiftSide: String? {
        get { UserDefaults.standard.string(forKey: "shiftSide") }
        set { UserDefaults.standard.set(newValue, forKey: "shiftSide") }
    }
}

/// The 記錄偶發問題的診斷資料 switch (docs/spec/macos-shell.md §13.3), key `diagLog` in the same domain; absent means on. Observes the key
/// (KVO on UserDefaults also reports changes made by another process, such as `defaults write`) and empties the log on every change.
@MainActor
final class DefaultsDiagLogStore: NSObject, DiagLogStore {
    var diagLog: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "diagLog")) }
        set { UserDefaults.standard.set(newValue, forKey: "diagLog") }
    }

    override init() {
        super.init()
        UserDefaults.standard.addObserver(self, forKeyPath: "diagLog", options: [], context: nil)
    }

    // ponytail: never removed; the store lives as long as `App.shell`, which is the whole process.
    nonisolated override func observeValue(forKeyPath keyPath: String?, of object: Any?, change: [NSKeyValueChangeKey: Any]?,
                                           context: UnsafeMutableRawPointer?) {
        let changed: @Sendable () -> Void = { MainActor.assumeIsolated { App.shell?.diag.storeChanged() } }
        if Thread.isMainThread { changed() } else { DispatchQueue.main.async(execute: changed) }
    }
}

/// Whether the English defaults explanation window is still owed (docs/spec/english-mixed.md §10.2), key
/// `englishDefaultsNoticePending` in the same domain; absent means not owed.
@MainActor
final class DefaultsEnglishNoticeStore: EnglishNoticeStore {
    var pending: Bool {
        get { UserDefaults.standard.bool(forKey: EnglishDefaultsReset.pendingKey) }
        set { UserDefaults.standard.set(newValue, forKey: EnglishDefaultsReset.pendingKey) }
    }
}

/// docs/spec/english-mixed.md §10.2: the one-time reset of the two English switches to off, run before the Shell,
/// `Updates` and the updater exist (they write `update*` keys, which would look like an earlier version). Reads this app's own
/// persistent domain and the learning folder, lets `EnglishDefaultsReset` decide, writes the result back.
@MainActor
func resetEnglishDefaults(bundleID: String) {
    let defaults = UserDefaults.standard
    let domain = defaults.persistentDomain(forName: bundleID) ?? [:]
    let learningFiles = Shell.learningURL().flatMap { try? FileManager.default.contentsOfDirectory(atPath: $0.path) } ?? []
    let writes = EnglishDefaultsReset.writes(
        domainKeys: Set(domain.keys), learningHasFiles: !learningFiles.isEmpty,
        markerPresent: domain[EnglishDefaultsReset.markerKey] != nil)
    for (key, value) in writes { defaults.set(value, forKey: key) }
}

/// The candidate glass tint slider (docs/spec/macos-shell.md §8.7), key `glassTint` (Double); absent or not finite means 0.
@MainActor
final class DefaultsGlassTintStore: GlassTintStore {
    var glassTint: Double? {
        // A non-finite value (only a hand-written `defaults write`) is treated as absent: the snapshot's JSON cannot carry it.
        get { StoredValue.finite(UserDefaults.standard.object(forKey: "glassTint")) }
        set { UserDefaults.standard.set(newValue, forKey: "glassTint") }
    }
}

/// The candidate window's orientation (docs/spec/macos-shell.md §8.6.1), key `candidateVertical` (Bool); absent means
/// horizontal.
@MainActor
final class DefaultsCandidateOrientationStore: CandidateOrientationStore {
    var candidateVertical: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "candidateVertical")) }
        set { UserDefaults.standard.set(newValue, forKey: "candidateVertical") }
    }
    /// 從游標右側選字 (docs/spec/keys-and-composition.md §6.1), key `candidateForward` (Bool); absent means off.
    var candidateForward: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "candidateForward")) }
        set { UserDefaults.standard.set(newValue, forKey: "candidateForward") }
    }
    /// 選字鍵 (docs/spec/keys-and-composition.md §4.1.6), key `selectionKeys` (String: digits or asdf); absent or unknown means digits.
    var selectionKeys: String? {
        get { UserDefaults.standard.string(forKey: "selectionKeys") }
        set { UserDefaults.standard.set(newValue, forKey: "selectionKeys") }
    }
}

/// The "語意校正" switch (docs/spec/semantic-rerank.md §8.2), key `rerank` in the same domain; absent means on
/// (docs/spec/semantic-rerank.md §1.2).
@MainActor
final class DefaultsRerankStore: RerankStore {
    var rerank: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "rerank")) }
        set { UserDefaults.standard.set(newValue, forKey: "rerank") }
    }
    /// docs/spec/semantic-rerank.md §8.2: key `rerankLevel` (`conservative`, `standard` or `aggressive`); absent or any
    /// other value is standard.
    var rerankLevel: String? {
        get { UserDefaults.standard.string(forKey: "rerankLevel") }
        set { UserDefaults.standard.set(newValue, forKey: "rerankLevel") }
    }
}

/// How chat or formal is chosen (docs/spec/macos-shell.md §5.2), key `profileMode` (`auto`, `chat` or `formal`);
/// absent or anything else means `auto`.
@MainActor
final class DefaultsProfileModeStore: ProfileModeStore {
    var profileMode: String? {
        get { UserDefaults.standard.string(forKey: "profileMode") }
        set { UserDefaults.standard.set(newValue, forKey: "profileMode") }
    }
}

/// The per-app choices (docs/spec/macos-shell.md §5.2), key `appProfiles`: bundle ID to `chat` or `formal`, only for apps switched
/// from the menu. Read back raw (`AppProfiles.parse` filters it entry by entry); an empty dictionary removes the key. One
/// top-level key, not a key path: a bundle ID has dots.
@MainActor
final class DefaultsAppProfileStore: AppProfileStore {
    var appProfiles: Any? { UserDefaults.standard.object(forKey: "appProfiles") }
    func setAppProfiles(_ profiles: [String: String]) {
        if profiles.isEmpty {
            UserDefaults.standard.removeObject(forKey: "appProfiles")
        } else {
            UserDefaults.standard.set(profiles, forKey: "appProfiles")
        }
    }
}

/// The 雙拼方案 choice and the imported file's sanitized basename (docs/spec/macos-shell.md §9.3), keys `shuangpinScheme` (`microsoft`, `gb` or
/// `custom`; absent or anything else is `microsoft`) and `shuangpinCustomName` in the same domain. Read as `String` only (`object(forKey:) as? String`:
/// a number planted there reads as absent); `nil` removes the key. No path is ever stored.
@MainActor
final class DefaultsShuangpinStore: ShuangpinStore {
    var shuangpinScheme: String? {
        get { UserDefaults.standard.object(forKey: "shuangpinScheme") as? String }
        set { write(newValue, "shuangpinScheme") }
    }
    var shuangpinCustomName: String? {
        get { UserDefaults.standard.object(forKey: "shuangpinCustomName") as? String }
        set { write(newValue, "shuangpinCustomName") }
    }
    private func write(_ value: String?, _ key: String) {
        if let value { UserDefaults.standard.set(value, forKey: key) } else { UserDefaults.standard.removeObject(forKey: key) }
    }
}

/// The update settings and the last check (docs/spec/install-and-update.md §2.2, §3.3, §3.7, §3.8, §7.2–§7.4): keys `updateAutoCheck` (Bool, absent
/// means on), `updateCheckInterval` (Int seconds, closed presets, absent or unknown means daily), `updateLastCheck` (Date),
/// `updateStatus` (a dictionary of strings, see `UpdateStore`), `updateNotify` (Bool, absent means on),
/// `updateLastNotifiedVersion` (String) and `updateLastNotifiedAt` (Date) in the same domain.
@MainActor
final class DefaultsUpdateStore: UpdateStore {
    var autoCheck: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "updateAutoCheck")) }
        set { UserDefaults.standard.set(newValue, forKey: "updateAutoCheck") }
    }
    var checkInterval: Int? {
        get { StoredValue.int(UserDefaults.standard.object(forKey: "updateCheckInterval")) }
        set {
            if let newValue {
                UserDefaults.standard.set(newValue, forKey: "updateCheckInterval")
            } else {
                UserDefaults.standard.removeObject(forKey: "updateCheckInterval")
            }
        }
    }
    var lastCheck: Date? {
        get { UserDefaults.standard.object(forKey: "updateLastCheck") as? Date }
        set { UserDefaults.standard.set(newValue, forKey: "updateLastCheck") }
    }
    var status: [String: String]? {
        get { UserDefaults.standard.dictionary(forKey: "updateStatus") as? [String: String] }
        set { UserDefaults.standard.set(newValue, forKey: "updateStatus") }
    }
    var notify: Bool? {
        get { StoredValue.bool(UserDefaults.standard.object(forKey: "updateNotify")) }
        set { UserDefaults.standard.set(newValue, forKey: "updateNotify") }
    }
    var lastNotifiedVersion: String? {
        get { UserDefaults.standard.object(forKey: "updateLastNotifiedVersion") as? String }
        set {
            if let newValue {
                UserDefaults.standard.set(newValue, forKey: "updateLastNotifiedVersion")
            } else {
                UserDefaults.standard.removeObject(forKey: "updateLastNotifiedVersion")
            }
        }
    }
    var lastNotifiedAt: Date? {
        get { UserDefaults.standard.object(forKey: "updateLastNotifiedAt") as? Date }
        set {
            if let newValue {
                UserDefaults.standard.set(newValue, forKey: "updateLastNotifiedAt")
            } else {
                UserDefaults.standard.removeObject(forKey: "updateLastNotifiedAt")
            }
        }
    }
}

/// docs/spec/macos-shell.md §2.4, §6.1: one line for each exception a client call raised, with the call's name (a literal in ShanjieObjC) and
/// the exception's name. Both are public, or the log would show neither. ShanjieObjC passes nothing else of the exception.
enum ClientExceptionLog {
    private static let log = Logger(subsystem: "com.nyanako.inputmethod.shanjie", category: "shell")

    static func start() {
        SJSetRaiseHandler { name, call in
            ClientExceptionLog.log.error("client call raised: \(String(cString: call), privacy: .public) \(name.rawValue, privacy: .public)")
        }
    }
}

@MainActor
func runServer() -> Never {
    guard let bundleID = Bundle.main.bundleIdentifier,
          let connection = Bundle.main.infoDictionary?["InputMethodConnectionName"] as? String,
          let resources = Bundle.main.resourceURL
    else {
        say("shanjie: not running from the app bundle")
        exit(1)
    }
    resetEnglishDefaults(bundleID: bundleID)
    let app = NSApplication.shared
    ClientExceptionLog.start()  // before the server, which brings the first client
    guard let server = IMKServer(name: connection, bundleIdentifier: bundleID) else {
        say("shanjie: cannot create the input method server")
        exit(1)
    }
#if SHANJIE_TIMING
    Timing.start()
#endif
    // docs/spec/macos-shell.md §2.2: the engine is built after the IMK server exists.
    let panel = CandidatePanelAdapter(isSecureInput: { IsSecureEventInputEnabled() })
    let shiftHint = ShiftHintAdapter()
    let englishNotice = EnglishNoticeAdapter()
    let backupFlag = QueueBackupFlag()
    App.shell = Shell(
        resources: resources.absoluteURL, panel: panel,
        isSecureInput: { IsSecureEventInputEnabled() }, layoutStore: DefaultsLayoutStore(),
        learningDirectory: Shell.learningURL(), dialogs: AlertDialogs(), demoteStore: DefaultsDemoteStore(), predictionStore: DefaultsPredictionStore(), abbreviationStore: DefaultsAbbreviationStore(), englishStore: DefaultsEnglishStore(), acgPackStore: DefaultsAcgPackStore(), quotePackStore: DefaultsQuotePackStore(),
        glassTintStore: DefaultsGlassTintStore(), candidateOrientationStore: DefaultsCandidateOrientationStore(),
        rerankStore: DefaultsRerankStore(), rerankRunner: QueueRerankRunner(),
        profileModeStore: DefaultsProfileModeStore(), appProfileStore: DefaultsAppProfileStore(), packBuilder: QueuePackBuilder(), fuzzyStore: DefaultsFuzzyStore(),
        // 可省略韻母 is offered (default off); the constant is in ShanjieKit so the tests can read the value the app passes.
        showsAbbreviation: Shell.shipsAbbreviation, spacingStore: DefaultsSpacingStore(), itPackStore: DefaultsItPackStore(), beautyPackStore: DefaultsBeautyPackStore(), memePackStore: DefaultsMemePackStore(), medicalPackStore: DefaultsMedicalPackStore(), legalPackStore: DefaultsLegalPackStore(), astroPackStore: DefaultsAstroPackStore(), acgmemePackStore: DefaultsAcgmemePackStore(),
        shiftToggleStore: DefaultsShiftToggleStore(), shiftHint: shiftHint,
        englishNoticeStore: DefaultsEnglishNoticeStore(), englishNotice: englishNotice, diagLogStore: DefaultsDiagLogStore(),
        // docs/spec/macos-shell.md §13.1: the only place the real counter is passed; no permission needed.
        flagsCounter: { CGEventSource.counterForEventType(.combinedSessionState, eventType: .flagsChanged) },
        halfPunctStore: DefaultsHalfPunctStore(),
        predictionAsyncStore: DefaultsPredictionAsyncStore(), predRunner: QueuePredRunner(),
        // docs/spec/privacy.md §6: the imported scheme file in the container, next to (not inside) the learning folder.
        shuangpinStore: DefaultsShuangpinStore(), shuangpinFileStore: Shell.shuangpinSchemesURL().map { DiskShuangpinFileStore(directory: $0) },
        simplifiedOutputStore: DefaultsSimplifiedOutputStore(), assetModeStore: DefaultsAssetModeStore(), backupFlag: backupFlag)
    NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: nil) { _ in
        MainActor.assumeIsolated { backupFlag.finishChanges() }
    }
    App.shell?.onTrimMemory = {
        panel.trimIfHidden()
        shiftHint.trimIfHidden()
        englishNotice.trimIfHidden()
    }
    // docs/spec/install-and-update.md §2.2, §3.7, §7.2–§7.4: the state always exists (the 關於 page shows the version); Sparkle starts only inside the .app.
    let version = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.0.0"
    let updates = Updates(store: DefaultsUpdateStore(), version: version)
    App.shell?.updates = updates
    let updater = Updater(updates: updates)
    // docs/spec/install-and-update.md §3.8: the notification center's delegate is set before app.run(), because a click on a
    // notification while this process was not running starts it and delivers the click right at launch.
    let notifier = UpdateNotifier(updates: updates)
    let settings = SettingsLauncher(shell: App.shell)
    App.shell?.onOpenSettings = { settings.show() }
    App.shell?.onOpenUserWords = { settings.show(.showUserWords) }
    App.shell?.onOpenCandidateSettings = { settings.show(.show(.candidates)) }  // docs/spec/english-mixed.md §10.3
    updates.closeSettings = { then in settings.close(then: then) }
    // SEC-3A-07: reclaim cached working memory and rebuildable caches on macOS memory pressure
    // warnings/critical events (only in the long-lived IMK server, never in install/--selftest).
    let memoryPressure = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical], queue: .main)
    memoryPressure.setEventHandler {
        // LOWMEM-DEFER-1: deferred while the user is typing; the shell sets the timing cause when the trim runs.
        MainActor.assumeIsolated { App.shell?.memoryPressureTrim() }
    }
    memoryPressure.resume()
    withExtendedLifetime((server, updater, notifier, memoryPressure)) { app.run() }
    exit(0)
}

let arguments = CommandLine.arguments
if arguments.count == 1 {
    MainActor.assumeIsolated { runServer() }
} else if arguments.count == 2 && arguments[1] == "install" {
    exit(install())
} else if arguments.count == 2 && arguments[1] == "--selftest" {
    guard let resources = Bundle.main.resourceURL else {
        say("selftest: no Resources directory")
        exit(1)
    }
    exit(MainActor.assumeIsolated { Selftest.run(resources: resources.absoluteURL) })
} else {
    say("usage: shanjie [install | --selftest]")
    exit(64)
}
