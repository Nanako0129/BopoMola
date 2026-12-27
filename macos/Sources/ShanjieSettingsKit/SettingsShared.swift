import AppKit

/// One row of the 個別設定的 App list (docs/spec/macos-shell.md §9.3).
public struct AppProfileRow: Codable, Equatable, Hashable, Sendable {
    public let bundle: String
    /// True: 聊天; false: 書面.
    public let chat: Bool

    public init(bundle: String, chat: Bool) {
        self.bundle = bundle
        self.chat = chat
    }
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

/// docs/spec/macos-shell.md §9.3: whether `event`, during which a button was pressed, only goes on from the press before it: the second click of a
/// double click, or a key held down. When a press takes a row away, the next row stands there, and these would take it too.
///
/// `event` is `NSApp.currentEvent`. That is the last event there was, also when no event pressed the button (VoiceOver), so an old one does not
/// count: a second, far more than a click takes to arrive and not measured. `clickCount` and `isARepeat` raise on events of other kinds.
///
/// `answered`: when a confirmation that lay over the button was answered. The second click of a double click on it lands on what is under it.
public func isRepeatedPress(_ event: NSEvent?, answered: TimeInterval? = nil, now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Bool {
    guard let event, now - event.timestamp < 1 else { return false }
    switch event.type {
    case .leftMouseDown, .leftMouseUp: return event.clickCount > 1 || answered.map { event.timestamp - $0 < NSEvent.doubleClickInterval } ?? false
    case .keyDown: return event.isARepeat
    default: return false
    }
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
