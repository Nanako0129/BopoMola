import Foundation

// SETTINGS-PROC-1 §1.1: the setting values the input method and the settings program both use. The core's codes for them
// (`layout`, `code`) stay in ShanjieKit as extensions; the settings program never links the core.

/// The keyboard layout. Since docs/spec/macos-shell.md §7 it is chosen in the input method's menu and kept in a `LayoutStore`
/// under its raw value; Info.plist has a single input mode, `<bundle ID>.zhuyin`, which maps to no layout.
public enum InputMode: String, Codable, CaseIterable, Sendable {
    case standard
    case eten
    case flypy
    case pinyin
}

/// 空白鍵 (docs/spec/keys-and-composition.md §4.1.4): what a plain Space does on a composition. Stored by raw value.
public enum SpaceBehavior: String, Codable, CaseIterable, Sendable {
    /// The rules as they are (rule 15: Space opens the window).
    case original
    /// At the end of the composition, commit it and a space; elsewhere a space unit.
    case commit
    /// A space unit at the cursor; Down opens the window.
    case compose

    public init(stored: String?) { self = stored.flatMap(SpaceBehavior.init(rawValue:)) ?? .original }
}

/// 選字鍵 (docs/spec/keys-and-composition.md §4.1.6): the keys that pick cells 1-9 in the Zhuyin layouts. Stored by raw value.
public enum SelectionKeys: String, Codable, CaseIterable, Sendable {
    /// 1-9 (the default).
    case digits
    /// a s d f g h j k l, beside the digits.
    case asdf

    /// The stored preference: absent or unknown is `digits`.
    public init(stored: String?) { self = stored.flatMap(SelectionKeys.init(rawValue:)) ?? .digits }
}

/// ` 鍵 (docs/spec/keys-and-composition.md §4.1.2, §4.1.5): what the plain backtick does in the Zhuyin layouts. Stored by raw value.
public enum BacktickKey: String, Codable, CaseIterable, Sendable {
    /// The mark `·` (the default).
    case dot
    /// The leader: the next digit or symbol key types its full-width form.
    case leader
    /// The two-level symbol menu.
    case symbols

    /// The stored preference; absent or unknown, it comes from the on/off preference of the versions before it (`symbolMenu`).
    public init(stored: String?, symbolMenu: Bool?) {
        self = stored.flatMap(BacktickKey.init(rawValue:)) ?? (symbolMenu == true ? .symbols : .dot)
    }
}

/// 標點排列 (docs/spec/keys-and-composition.md §8.1): stored by raw value.
public enum PunctLayout: String, Codable, CaseIterable, Sendable {
    /// Apple Zhuyin's punctuation keys (the default).
    case apple
    /// McBopomofo's: ten cells differ.
    case mcbopomofo
    /// Pinyin / Shuangpin punctuation keys (`3`, active under `.flypy` / `.pinyin`).
    case pinyin

    /// The stored preference: absent or unknown is `apple`.
    public init(stored: String?) { self = stored.flatMap(PunctLayout.init(rawValue:)) ?? .apple }
}

/// 語意校正的強度 (docs/spec/semantic-rerank.md §8.2): stored by raw value.
public enum RerankLevel: String, Codable, CaseIterable, Sendable {
    case conservative
    case standard
    case aggressive
}

/// How the chat or formal profile is chosen (docs/spec/macos-shell.md §5.1): by the app (`chatApps` and the
/// user's per-app choices), or always one of the two.
public enum ProfileMode: String, Codable, CaseIterable, Sendable {
    case auto
    case chat
    case formal
}

/// Which Shift key's lone tap switches (docs/spec/keys-and-composition.md §9.1, the 用哪一側的 Shift choice); the raw value is
/// the stored preference.
public enum ShiftSide: String, Codable, CaseIterable, Sendable {
    case both, right, left

    /// The stored preference: absent or unknown is `both`.
    public init(stored: String?) { self = stored.flatMap(ShiftSide.init(rawValue:)) ?? .both }
}

/// The Double Pinyin scheme of layout 2 (docs/spec/macos-shell.md §9.3, docs/spec/keys-and-composition.md §2.3): the two built-in schemes
/// (`SHANJIE_SHUANGPIN_MICROSOFT`, the default, and `SHANJIE_SHUANGPIN_GB`) and the imported one. Stored under its raw value.
public enum ShuangpinScheme: String, Codable, Sendable, CaseIterable {
    case microsoft
    case gb
    case custom
}

/// Why an import was refused; each has one fixed message (`MenuText`). No path, name, length or system error is kept (R2).
public enum ShuangpinImportFailure: String, Codable, CaseIterable, Sendable, Equatable {
    case unreadable
    case size
    case invalid
    case save
}

/// The last update check's outcome (docs/spec/install-and-update.md §3.4–§3.6).
public enum UpdateResult: String, Codable, Equatable, Sendable {
    case upToDate, available, failed
}
