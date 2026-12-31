import AppKit

// S4 in the shell (docs/spec/learning.md §2, §10): the left context, privacyGate, the
// learning directory and the menu. R2 holds as in docs/spec/macos-shell.md §6: the context,
// bundle IDs and paths are never logged; the context and paths are never stored or shown, and a bundle ID
// is stored and shown only for an app the user switched to chat or formal from the menu
// (docs/spec/macos-shell.md §5.4). Logs are static text and codes only.

/// Why learning is paused for a client (docs/spec/learning.md §3).
public enum LearningPause: Equatable, Sendable {
    case secureInput
    /// A denylisted app, or one whose bundle ID cannot be read.
    case app
}

/// docs/spec/learning.md §2.2: the left context the shell may pass to the core (docs/spec/semantic-rerank.md §5.1: the raw text of the
/// same line (after the last line break), at most `maxGraphemes`; terminal apps only the Han tail).
enum LeftContext {
    /// UTF-16 units requested before the insertion point, and the most of a reply that is looked at (docs/spec/semantic-rerank.md §5.1). A CJK
    /// or ASCII character is one unit (𠮷 two), so 256 units hold more than 64 of them; emoji are longer and fewer fit: 256 units hold
    /// 64 of 👍🏽 (four units) and 32 of the ZWJ family 👨‍👩‍👧 (eight units), as LearningTests measures.
    static let maxUTF16 = 256
    /// Graphemes passed to the core.
    static let maxGraphemes = 64

    /// Terminal apps get only `han`, as before (docs/spec/semantic-rerank.md §5.1): a terminal
    /// line holds commands and their output. com.apple.Terminal, com.googlecode.iterm2 and com.stablyai.orca were read from the
    /// apps' Info.plist (CFBundleIdentifier) on a Mac; org.alacritty was corrected; the other five are
    /// the IDs listed here, not checked against an installed app or a published Info.plist.
    /// An editor with a built-in terminal is not here: the panel has the editor's bundle ID (a known limit, out of scope).
    /// com.stablyai.orca (Orca, an Electron terminal on xterm.js) is here because what it hands an input method is the text
    /// accumulated in xterm.js's hidden input field, not the terminal line (measured in a VM); as a terminal it gives only the
    /// Han tail, so a stale tail can still pass and English never does (docs/spec/semantic-rerank.md §5.1).
    static let terminals: Set<String> = [
        "com.apple.Terminal", "com.googlecode.iterm2", "dev.warp.Warp-Stable", "net.kovidgoyal.kitty", "com.github.wez.wezterm",
        "org.alacritty", "co.zeit.hyper", "com.mitchellh.ghostty", "com.stablyai.orca",
    ]

    /// The range to request: at most `maxUTF16` units ending at `insertion`, empty when there is nothing before it. An app that adds its own
    /// offset to an inner `NSNotFound` reports a location that arrives here just above `Int.min`, where the subtraction below would overflow
    /// and end the process for every app.
    static func range(insertion: Int) -> NSRange {
        guard insertion > 0 else { return NSRange(location: 0, length: 0) }
        let start = max(0, insertion - maxUTF16)
        return NSRange(location: start, length: insertion - start)
    }

    /// Step 1: a reply longer than `maxUTF16` units (an app may return more than was asked) is cut to its last `maxUTF16`
    /// units and counts as truncated. A surrogate pair cut in half decodes to U+FFFD, which the truncated drop removes.
    static func clamp(_ text: String) -> (text: String, truncated: Bool) {
        let units = text.utf16
        guard units.count > maxUTF16 else { return (text, false) }
        return (String(decoding: units.suffix(maxUTF16), as: UTF16.self), true)
    }

    /// Steps 2-5: drop the first grapheme of a truncated read, start after the last line break (`Character.isNewline`) or NUL (a
    /// NUL is a break, not deleted: deleting it would join 中\0文 into 中文), keep the last `maxGraphemes` graphemes as they are
    /// (punctuation, spaces, English and emoji included). `nil` when nothing is left. `trimSpaces` (空白鍵's commit mode only) drops the
    /// trailing spaces first (docs/spec/learning.md §2.2).
    static func raw(_ text: String, truncated: Bool, trimSpaces: Bool = false) -> String? {
        let line = truncated ? Substring(text.dropFirst()) : Substring(text)
        let start = line.lastIndex { $0.isNewline || $0 == "\0" }.map(line.index(after:)) ?? line.startIndex
        let kept = (trimSpaces ? trimTrailingSpaces(line[start...]) : line[start...]).suffix(maxGraphemes)
        return kept.isEmpty ? nil : String(kept)
    }

    /// docs/spec/learning.md §2.2: with 空白鍵 set to commit mode, spaces at the end of the text before the cursor are not context (the space
    /// each commit adds, or one typed by hand): `你好 ` gives `你好`. Only horizontal whitespace (half-width, U+3000, tab); a line break still
    /// starts a new line above. The other modes read the text as it is.
    static func trimTrailingSpaces(_ s: Substring) -> Substring {
        var s = s
        while let c = s.last, c.isWhitespace, !c.isNewline { s = s.dropLast() }
        return s
    }

    /// The trailing ≤ 2 consecutive Han characters of `text`, `nil` when there are none; the same
    /// rule and the same ranges as `learn::context_key` in core/src/learn.rs. `truncated` drops the
    /// first grapheme, which may be half of a surrogate pair or of a cluster. `trimSpaces` as in `raw`.
    static func han(_ text: String, truncated: Bool, trimSpaces: Bool = false) -> String? {
        let text = truncated ? Substring(text.dropFirst()) : Substring(text)
        let scalars = (trimSpaces ? trimTrailingSpaces(text) : text).unicodeScalars
        let tail = scalars.reversed().prefix { isHan($0) }.prefix(2)
        return tail.isEmpty ? nil : String(String.UnicodeScalarView(tail.reversed()))
    }

    /// Mirrors `is_han` in core/src/learn.rs.
    static func isHan(_ s: Unicode.Scalar) -> Bool {
        switch s.value {
        case 0x3400...0x4DBF, 0x4E00...0x9FFF, 0xF900...0xFAFF, 0x20000...0x2A6DF, 0x2A700...0x2EBEF,
             0x30000...0x3134F, 0x2F800...0x2FA1F, 0x3007: true
        default: false
        }
    }
}

/// One entry of the input method menu, built here so the tests can read it; the app turns it into
/// NSMenuItems. An entry without an action is shown disabled.
public struct MenuEntry: Equatable, Sendable {
    public enum Action: Equatable, Sendable {
        case layout(InputMode)
        case clear
        /// What the click sets, decided when the menu is built: the value can move before the click (`BackupFlag`).
        case excludeBackup(Bool)
        case toggleDemote
        case togglePrediction
        case toggleSimplifiedOutput
        case toggleEnglish
        case toggleAbbreviation
        case toggleRerank
        // No menu item carries these since docs/spec/lexicon-and-packs.md §4.2, §4.3 (the switches are in Settings); `perform` keeps them for programmatic use.
        case toggleAcgPack
        case toggleItPack
        case toggleAppChat
        case openSettings
        case openUserWords
        /// docs/spec/install-and-update.md §3.4–§3.6: a silent check, then 善解更新 (docs/spec/install-and-update.md §4) if it confirms one.
        case installUpdate
    }

    /// docs/spec/macos-shell.md §7: what the app makes of the entry. A header is the system's menu section header
    /// (`NSMenuItem.sectionHeader(title:)`), a separator `NSMenuItem.separator()`; neither carries an action.
    public enum Kind: Equatable, Sendable { case item, header, separator }

    public var title: String
    public var action: Action?
    public var checked = false
    /// False: shown greyed (the checkmark still shows the setting). The app drops the action of a disabled entry.
    public var enabled = true
    public var kind = Kind.item

    public static let separator = MenuEntry(title: "", kind: .separator)

    /// Fixed strings (`MenuText`, in ShanjieSettingsKit: the settings program shows them too).
    public typealias Text = MenuText
}

/// The windows of the clear (docs/spec/learning.md §10; a window rather than a two-step confirmation
/// inside the menu). The app shows them with NSAlert; tests answer for
/// the user.
@MainActor
public protocol LearningDialogs: AnyObject {
    /// "清除選字記憶…": calls `answer` with true only when the user chose 清除. It returns at once:
    /// the window must not block the input method while it is open; `answer` may never be called
    /// (a window already open ignores a second request).
    func confirmClear(_ answer: @escaping @MainActor (Bool) -> Void)
    /// The clear returned non-zero; never passed off as done.
    func clearFailed()
}

/// Fixed strings of those windows (R2: no app name, path or count).
public enum DialogText {
    public static let clearTitle = "要清除選字記憶嗎？"
    /// Names the new words too (new-word B, docs/spec/learning.md §11.2), and says that the words the user added stay.
    public static let clearMessage = "會刪除這台電腦上記住的改選、預測列選取，以及從逐字改選學到的新詞，之後要重新學。自訂詞會留著。清除只刪本機檔案；已經進 Time Machine 備份或本機快照的副本不受影響。"
    public static let clearButton = "清除"
    public static let cancel = "取消"
    public static let failedTitle = "清除選字記憶失敗"
    public static let failedMessage = "有檔案沒有刪掉，請再試一次。"
    public static let ok = "好"
}

extension Shell {
    /// Learning denylist (docs/spec/learning.md §3.1): password managers. Looked up only; never passed to the core,
    /// logged or stored. The user's per-app chat or formal choices (`appProfiles`) do not affect it
    /// (docs/spec/macos-shell.md §5.4). Not checked on this machine.
    static let learningDenylist: Set<String> = [
        "com.1password.1password", "com.agilebits.onepassword7", "com.bitwarden.desktop",
        "org.keepassxc.keepassxc", "com.apple.Passwords", "com.apple.keychainaccess",
    ]

    /// `~/Library/Application Support/shanjie` for the app; `nil` if the system has no such folder.
    /// Nothing is created here: the core creates the directory (0700) in `learning_open`.
    public static func learningURL() -> URL? {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first?
            .appendingPathComponent("shanjie", isDirectory: true)
    }

    /// privacyGate (docs/spec/learning.md §3.1): paused on secure input, a denylisted app, or an unknown one.
    func learningPause(bundle: String?) -> LearningPause? {
        if isSecureInput() { return .secureInput }
        guard let bundle, !bundle.isEmpty, !Shell.learningDenylist.contains(bundle) else { return .app }
        return nil
    }

    /// docs/spec/learning.md §10: the core reports a failed write in bit0, or the file could not be opened.
    var learningUnavailable: Bool {
        learningOpenFailed || (engine?.learningStatus().map { $0 & 1 != 0 } ?? false)
    }

    /// Asks for the flag (docs/spec/learning.md §11.1): when the shell is made, when the settings window comes to the front, and with a menu when the last answer
    /// is a minute old or there was none. One question at a time, and none while a change is on its way or has just been made.
    func readBackupExcluded() {
        guard let dir = learningDirectory, !backupFlagReading, backupFlagWrites == 0, uptime() >= backupFlagSettled else { return }
        backupFlagReading = true
        let changes = backupFlagChanges
        backupFlag.read(dir) { [weak self] excluded in
            guard let self else { return }
            self.backupFlagReading = false
            // Asked before a change: it says nothing about the flag now.
            guard changes == self.backupFlagChanges else { return self.readBackupExcluded() }
            // Unreadable: what was known stays.
            guard let excluded else { return Log.shell.error("learning directory: reading the backup exclusion failed") }
            self.backupFlagAnswered = self.uptime()
            guard self.backupExcluded != excluded else { return }
            self.backupExcluded = excluded
            self.onBackupExcluded?()
        }
    }

    /// Sets the flag on the directory (not the file, which a clear deletes). The directory exists
    /// once the core has opened it; a failure leaves the flag, and so the menu's checkmark, as it was.
    func setBackupExcluded(_ excluded: Bool) {
        guard let dir = learningDirectory else { onBackupExcluded?(); return }
        backupFlagWrites += 1
        backupFlagChanges += 1
        backupFlag.write(excluded, dir) { [weak self] ok in
            guard let self else { return }
            self.backupFlagWrites -= 1
            if ok {
                self.backupExcluded = excluded
                self.backupFlagAnswered = self.uptime()
                self.backupFlagSettled = self.uptime() + Shell.backupFlagSettling
            } else {
                Log.shell.error("learning directory: setting the backup exclusion failed")
                self.readBackupExcluded()
            }
            self.changed()
            self.onBackupExcluded?()
        }
    }

    /// docs/spec/learning.md §9.2: memory, pending learns and the four files; non-zero opens the failure window.
    func clearLearning() {
        let code = engine?.learningClear() ?? 4
        guard code != 0 else { return }
        Log.shell.error("shanjie_engine_learning_clear failed, code \(code)")
        dialogs.clearFailed()
    }

    // MARK: the words the user added, for the settings window (docs/spec/macos-shell.md §9.3). Without an engine the list is not open.

    /// The words from `offset` on, at most `SettingsWire.userWordsPage`.
    func userWords(from offset: UInt32) -> UserWordsPage {
        engine?.userWords(offset: offset, limit: UInt32(SettingsWire.userWordsPage)) ?? UserWordsPage()
    }

    /// What holds for the whole list. The core gives no page of no words, so this asks for one past the end.
    var userWordsInfo: UserWordsInfo { engine?.userWords(offset: .max, limit: 1)?.info ?? UserWordsInfo() }

    /// Removes the word at `index` of the list of `version`: the one the user was shown, or none.
    func removeUserWord(_ version: UserWordsVersion, at index: UInt32) -> UserWordsCode {
        guard let engine, let page = engine.userWords(offset: index, limit: 1), page.info.state != .closed else { return .unavailable }
        guard page.info.version == version, let w = page.words.first else { return .changed }
        return UserWordsCode(core: engine.userWordRemove(reading: w.reading, word: w.word))
    }

    func discardUnreadable(_ version: UserWordsVersion, _ what: UserWordsUnreadable) -> UserWordsCode {
        guard let engine else { return .unavailable }
        return UserWordsCode(core: engine.userWordsDiscard(version: version.value, what: UInt32(what.rawValue)))
    }

    func clearUserWords() -> UserWordsCode {
        guard let engine else { return .unavailable }
        return UserWordsCode(core: engine.userWordsClear())
    }
}

extension Session {
    /// The gate for this session's client right now.
    public var learningPause: LearningPause? { shell.learningPause(bundle: client.bundleIdentifier) }

    /// docs/spec/learning.md §3: sampled before every core call that may learn, and sent every time (a rebuilt
    /// engine starts disabled). Returns whether learning is paused.
    @discardableResult
    func applyLearningGate(_ engine: CoreEngine) -> Bool {
        applyLearningGate(engine, bundle: liveBundle())
    }

    /// The gate for `bundle`, this client's bundle ID as the caller has it (`send` passes `keyBundle()`).
    @discardableResult
    func applyLearningGate(_ engine: CoreEngine, bundle: String?) -> Bool {
        let paused = shell.learningPause(bundle: bundle) != nil
        let code = engine.setLearning(!paused)
        if code != 0 { Log.shell.error("shanjie_engine_set_learning failed, code \(code)") }
        return paused
    }

    /// docs/spec/semantic-rerank.md §5.1: read once at composition start. No context when there is no insertion point or
    /// the client still holds marked text; at most `LeftContext.maxUTF16` units are requested, and no more of the reply is read.
    /// "No marked text" is an empty marked range at any location: on 2026-10-06 VS Code, Chrome,
    /// Finder's search field and others reported {insertion, 0} rather than NSTextInputClient's
    /// {NSNotFound, 0}, and one reported {NSNotFound, NSNotFound} (numbers-only log on device).
    /// A marked range that could not be read (`nil`) is not "no marked text": nothing is read then.
    ///
    /// Returns what goes to the core (docs/spec/semantic-rerank.md §5.1: `LeftContext.raw`, or `LeftContext.han` for a terminal app; `bundle` is
    /// this client's bundle ID as the gate read it, no second IPC) and, from the same read, the raw last character for cjk-spacing
    /// (docs/spec/english-mixed.md §9). Only in memory: never stored or logged. Changes no state.
    func leftContext(bundle: String?) -> (text: String?, last: Character?) {
        let selected = client.selectedRange()
        guard selected.location != NSNotFound,
              let marked = client.markedRange(),
              marked.location == NSNotFound || marked.length == 0 else { return (nil, nil) }
        let range = LeftContext.range(insertion: selected.location)
        guard range.length > 0, let reply = client.attributedSubstring(from: range)?.string else { return (nil, nil) }
        let (text, clamped) = LeftContext.clamp(reply)
        let truncated = clamped || range.location > 0
        let terminal = bundle.map(LeftContext.terminals.contains) ?? false
        let trim = shell.spaceBehaviorEnabled && shell.spaceBehavior == .commit  // docs/spec/learning.md §2.2: commit mode in the Zhuyin layouts only
        return (terminal ? LeftContext.han(text, truncated: truncated, trimSpaces: trim) : LeftContext.raw(text, truncated: truncated, trimSpaces: trim), text.last)
    }

    /// The menu (docs/spec/macos-shell.md §7 and docs/spec/learning.md §3, §10), in order.
    public var menu: [MenuEntry] {
        typealias T = MenuEntry.Text
        var items: [MenuEntry] = []
        let bundle = liveBundle()  // a synchronous IPC: read once per menu
        switch shell.learningPause(bundle: bundle) {
        case .secureInput?: items.append(MenuEntry(title: T.pausedSecure))
        case .app?: items.append(MenuEntry(title: T.pausedApp))
        case nil: break
        }
        // docs/spec/keys-and-composition.md §9.2: the state is per app and the hint is gone after a second, so this line is where it can be
        // looked up. A status line, not a switch; absent while the Shift toggle is off.
        if let english = englishState(bundle: bundle) { items.append(MenuEntry(title: english ? T.modeEnglish : T.modeChinese)) }
        items.append(MenuEntry(title: "標準鍵盤", action: .layout(.standard), checked: layout == .standard))
        items.append(MenuEntry(title: "倚天鍵盤", action: .layout(.eten), checked: layout == .eten))
        items.append(MenuEntry(title: T.layoutShuangpin, action: .layout(.flypy), checked: layout == .flypy))
        items.append(MenuEntry(title: "漢語拼音", action: .layout(.pinyin), checked: layout == .pinyin))
        items.append(MenuEntry(title: T.simplifiedOutput, action: .toggleSimplifiedOutput, checked: shell.simplifiedOutputOn))
        items.append(MenuEntry(title: T.demote, action: .toggleDemote, checked: shell.demoteOn))
        items.append(MenuEntry(title: T.prediction, action: .togglePrediction, checked: shell.predictionOn))
        // Greyed while the prediction row is off or in Flypy: the units it makes are Zhuyin-only (docs/spec/prediction.md §6).
        if shell.showsAbbreviation {
            items.append(MenuEntry(title: T.abbreviation, action: .toggleAbbreviation, checked: shell.abbreviationOn, enabled: shell.abbreviationEnabled))
        }
        // docs/spec/english-mixed.md §1.1, §11: after 即時預測 and before 語意校正, where 可省略韻母 sits (shown in the app; a shell built with
        // showsAbbreviation false has it follow 即時預測 directly); greyed (checkmark kept) when the layout is Eten.
        items.append(MenuEntry(title: T.english, action: .toggleEnglish, checked: shell.englishOn, enabled: shell.englishEnabled))
        // docs/spec/semantic-rerank.md §8.2, §8.3 (F11): greyed while the demotion table is off or the small model did not load, where the core makes
        // no rerank job.
        items.append(MenuEntry(title: T.rerank, action: .toggleRerank, checked: shell.rerankOn, enabled: shell.rerankEnabled))
        // docs/spec/lexicon-and-packs.md §4.2, §4.3: the pack switches live in Settings; the menu only names the packs the engine loaded, under a
        // section header, one non-clickable line each, between two separators (a header groups everything below it up to the next separator);
        // nothing at all when none is loaded (the ACG data date is shown under its switch in Settings).
        let packs = shell.loadedPackTitles
        if !packs.isEmpty {
            items.append(.separator)
            items.append(MenuEntry(title: T.packsHeader, kind: .header))
            items += packs.map { MenuEntry(title: $0) }
            items.append(.separator)
        }
        // docs/spec/macos-shell.md §5.3: absent without a bundle ID (nothing to store); greyed outside auto, checked as forced.
        if let bundle, !bundle.isEmpty {
            items.append(MenuEntry(title: T.appChat, action: .toggleAppChat, checked: profile(for: bundle) == Shell.chat,
                                   enabled: shell.profileMode == .auto))
        }
        // docs/spec/install-and-update.md §3.4–§3.6: only while a newer version is known; never shown otherwise.
        // Greyed while a check runs (the press would be ignored).
        if let u = shell.updates, let v = u.available {
            items.append(MenuEntry(title: UpdateText.menu(v), action: .installUpdate, enabled: !u.checking))
        }
        items.append(MenuEntry(title: T.settings, action: .openSettings))
        items.append(MenuEntry(title: T.userWords, action: .openUserWords))
        items.append(MenuEntry(title: T.clear, action: .clear))
        if shell.uptime() - shell.backupFlagAnswered >= Shell.backupFlagFresh { shell.readBackupExcluded() }  // for the next menu; this one does not wait
        items.append(MenuEntry(title: T.excludeBackup, action: .excludeBackup(!shell.backupExcluded), checked: shell.backupExcluded))
        if shell.learningUnavailable { items.append(MenuEntry(title: T.unavailable)) }
        return items
    }

    public func perform(_ action: MenuEntry.Action) {
        // docs/spec/keys-and-composition.md §4.1.7: the core takes a mark away with a setting, so the session that shows the mark shows that it is gone.
        let shown = shell.marking ? shell.owner ?? self : self
        switch action {
        case .layout(let m):
            shell.selectLayout(m)
        case .clear:
            shell.confirmAndClear()
        case .excludeBackup(let on):
            shell.setBackupExcluded(on)
        case .toggleDemote:
            shown.applyDemote(!shell.demoteOn)
        case .togglePrediction:
            shown.applyPrediction(!shell.predictionOn)
        case .toggleSimplifiedOutput:
            shell.setSimplifiedOutput(!shell.simplifiedOutputOn)
        case .toggleEnglish:
            shown.applyEnglish(!shell.englishOn)
        case .toggleAbbreviation:
            shown.applyAbbreviation(!shell.abbreviationOn)
        case .toggleRerank:
            // To the owner of the composition, not this session: the core re-decodes the owner's composition, so this session
            // could not show the snapshot.
            shell.applyRerank(!shell.rerankOn)
        case .toggleAcgPack:
            shell.setAcgPack(!shell.acgPackOn)
        case .toggleItPack:
            shell.setItPack(!shell.itPackOn)
        case .toggleAppChat:
            toggleAppChat()
        case .openSettings:
            shell.openSettings()
        case .openUserWords:
            shell.openUserWords()
        case .installUpdate:
            shell.updates?.install()
        }
    }
}
