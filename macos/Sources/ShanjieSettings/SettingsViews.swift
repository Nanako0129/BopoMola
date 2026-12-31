import Accessibility
import AppKit
import ShanjieSettingsKit
import SwiftUI

// SETTINGS-PROC-1 §1.1: the settings window's pages, in their own process. Every value comes from the
// input method's snapshot through `SettingsModel`; every control sends a command. Strings that came over the pipe are shown with
// `Text(verbatim:)`.

/// The input method's bundle, three levels up from this program's (`Contents/Helpers/善解設定.app`), read only: the inherited
/// sandbox can read it (step 0). Only its icon is read.
enum HostBundle {
    static let url = Bundle.main.bundleURL.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    static let icon: NSImage = NSImage(contentsOf: url.appendingPathComponent("Contents/Resources/AppIcon.icns"))
        ?? NSWorkspace.shared.icon(for: .applicationBundle)
}

/// The sidebar pages' titles and symbols (docs/spec/macos-shell.md §9.2); the pages themselves are `SettingsPage` (ShanjieSettingsKit).
extension SettingsPage {
    var title: String {
        switch self {
        case .general: "一般"
        case .candidates: "選字"
        case .appearance: "外觀"
        case .memory: "選字記憶"
        case .diagnostics: "診斷"
        case .about: "關於"
        }
    }

    /// SF Symbols picked by name from the system catalogue, not measured against a reference (first device round).
    var symbol: String {
        switch self {
        case .general: "gearshape"
        case .candidates: "character.cursor.ibeam"
        case .appearance: "paintpalette"
        case .memory: "brain"
        case .diagnostics: "stethoscope"
        case .about: "info.circle"
        }
    }
}

/// The window's content (docs/spec/macos-shell.md §9.2): the pages in a sidebar, the selected page's form beside it. The
/// selection is view state in the window's one hosting view, so reopening the window shows the last page in this run.
/// A plain fixed-width sidebar, not NavigationSplitView: that one's sidebar can be collapsed, and this window has no
/// toolbar or View menu to bring it back (checked: canCollapse true, no toolbar).
@MainActor
final class SettingsNavigation: ObservableObject {
    @Published var page: SettingsPage = .general
}

struct SettingsForm: View {
    static let sidebarWidth = SettingsLayout.sidebarWidth
    static var width: CGFloat { sidebarWidth + SettingsPageForm.formWidth }
    @ObservedObject var model: SettingsModel
    let appLabels: AppLabels
    @ObservedObject var navigation: SettingsNavigation

    var body: some View {
        HStack(spacing: 0) {
            // A click on the sidebar's empty space or a ⌘-click deselects; keep the page instead of showing none.
            List(SettingsPage.allCases, id: \.self, selection: Binding(get: { navigation.page }, set: { if let p = $0 { navigation.page = p } })) { p in
                Label(p.title, systemImage: p.symbol)
            }
            .listStyle(.sidebar)
            // Hidden, so the sidebar shows the window's own glass (`SettingsBackdrop`), which also runs under the title bar;
            // the list's own background would stop below it.
            .scrollContentBackground(.hidden)
            // Pinned footer; in the list's own safe area, not a sibling VStack, so it shares the list's material and the list
            // scrolls above it (docs/spec/macos-shell.md §9.2 左欄頁尾).
            .safeAreaInset(edge: .bottom, spacing: 0) {
                SidebarFooter(name: model.snapshot.displayName, versionText: model.snapshot.versionText)
            }
            .frame(width: Self.sidebarWidth)
            // A fresh form per page, so a page opens at its top rather than at the previous page's scroll offset.
            SettingsPageForm(page: navigation.page, model: model, appLabels: appLabels)
                .id(navigation.page)
        }
    }
}

/// The sidebar's footer (docs/spec/macos-shell.md §9.2 左欄頁尾), laid out like Syrtis's `sidebarFooter` (TokenBar SettingsWindowView.swift):
/// app icon, name and version, then the icon-only links. No background of its own: the list's hidden background lets the
/// glass through.
struct SidebarFooter: View {
    /// All values below are Syrtis SettingsWindowView.swift's.
    private static let iconSize: CGFloat = 26
    private static let rowSpacing: CGFloat = 7
    private static let iconTextSpacing: CGFloat = 8
    private static let linkSpacing: CGFloat = 4
    private static let outerPadding: CGFloat = 6
    private static let bottomPadding: CGFloat = 12

    /// The input method's display name and version, from its snapshot (SETTINGS-PROC-1 §1.2: this program's `Bundle.main` is its own).
    let name: String
    let versionText: String

    var body: some View {
        VStack(alignment: .leading, spacing: Self.rowSpacing) {
            HStack(spacing: Self.iconTextSpacing) {
                Image(nsImage: HostBundle.icon)
                    .resizable()
                    .frame(width: Self.iconSize, height: Self.iconSize)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 0) {
                    Text(verbatim: name).font(.caption.weight(.medium))
                    Text(versionText)
                        .font(.caption2.monospacedDigit())
                        .foregroundStyle(.secondary)
                }
            }
            .padding(.leading, Self.outerPadding)
            HStack(spacing: Self.linkSpacing) {
                ForEach(SidebarLinks.all, id: \.url) { SidebarIconLink(item: $0) }
            }
        }
        .padding(.horizontal, Self.outerPadding)
        .padding(.bottom, Self.bottomPadding)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// One icon-only link: secondary colour, primary with a faint rounded chip on hover (Syrtis `FooterLink` in SettingsWindowView.swift), pointing-hand cursor.
private struct SidebarIconLink: View {
    /// All values below are Syrtis SettingsWindowView.swift's (`FooterLink`).
    private static let cornerRadius: CGFloat = 5
    private static let hoverOpacity = 0.09
    private static let hPadding: CGFloat = 6
    private static let vPadding: CGFloat = 3
    let item: SidebarLinks.Item
    @State private var hovering = false

    var body: some View {
        Link(destination: URL(string: item.url)!) {
            Image(systemName: item.symbol)
                .font(.caption2)
                .foregroundStyle(hovering ? Color.primary : Color.secondary)
                .padding(.horizontal, Self.hPadding)
                .padding(.vertical, Self.vPadding)
                .background(RoundedRectangle(cornerRadius: Self.cornerRadius).fill(Color.primary.opacity(hovering ? Self.hoverOpacity : 0)))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .modifier(LinkPointer())
        .help(item.name)
        .accessibilityLabel(item.name)
    }
}

/// `.pointerStyle(.link)` from macOS 15 (SwiftUI `PointerStyle`); on macOS 14 the pointer stays the arrow (the macOS 14 port).
private struct LinkPointer: ViewModifier {
    func body(content: Content) -> some View {
        if #available(macOS 15, *) {
            content.pointerStyle(.link)
        } else {
            content
        }
    }
}

/// A switch and the grey text that explains it, in one form row (docs/spec/macos-shell.md §9.3). As two rows the form drew a
/// separator between a switch and its own explanation. The system's two-line toggle label: the first `Text` is the title, the
/// second its subtitle. VoiceOver reads the title as the label and the text as the hint, so the name of the switch stays short.
private struct NotedToggle: View {
    let title: String
    let note: String?
    @Binding var isOn: Bool

    init(_ title: String, note: String?, isOn: Binding<Bool>) {
        self.title = title
        self.note = note
        _isOn = isOn
    }

    var body: some View {
        Toggle(isOn: $isOn) {
            Text(verbatim: title)
            if let note { Text(verbatim: note).font(.caption).foregroundStyle(.secondary) }
        }
        .accessibilityLabel(Text(verbatim: title))
        .accessibilityNote(note)
    }
}

private extension View {
    /// The grey text that explains a control, for VoiceOver on the control itself. A `Picker`'s stands in a row of its own under it, so it is
    /// not read with the picker otherwise.
    func accessibilityNote(_ note: String?) -> some View {
        accessibilityHint(Text(verbatim: note ?? ""))
            // Hints can be turned off in VoiceOver; as custom content the caption can still be read on request.
            .accessibilityCustomContent(AccessibilityCustomContentKey(Text(verbatim: "說明"), id: "note"), note.map { Text(verbatim: $0) })
    }
}

/// An ⓘ that says more in a popover.
private struct InfoButton: View {
    /// About 24 CJK characters of body text a line; not measured against any reference.
    private static let width: CGFloat = 300
    /// What it explains; only VoiceOver reads it (`MenuText.infoLabel`).
    let topic: String
    let text: String
    @State private var shown = false

    var body: some View {
        Button { shown = true } label: { Image(systemName: "info.circle") }
            .buttonStyle(.borderless)
            .accessibilityLabel(Text(verbatim: MenuText.infoLabel(topic)))
            .popover(isPresented: $shown, arrowEdge: .trailing) {
                Text(text)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(width: Self.width, alignment: .leading)
                    .padding()
            }
    }
}

/// 保留小寫清單 (docs/spec/english-mixed.md §4.9), closed until opened: a field to add a word, the words, and a button that takes them all away.
private struct EnglishKeepLowerEditor: View {
    @ObservedObject var model: SettingsModel
    @State private var typed = ""
    /// Why the word was not taken; until the text or the list changes.
    @State private var problem: String?
    @State private var asksToClear = false

    var body: some View {
        DisclosureGroup {
            Text(SettingsModel.englishKeepLowerNote)
                .font(.caption).foregroundStyle(.secondary)
            HStack {
                TextField(SettingsModel.englishKeepLowerTitle, text: $typed, prompt: Text(SettingsModel.englishKeepLowerPlaceholder))
                    .labelsHidden()
                    // A grouped form draws a field without a border, so an empty one would not look like a field.
                    .textFieldStyle(.roundedBorder)
                    .onSubmit(add)
                Button(SettingsModel.englishKeepLowerAdd, action: add).disabled(typed.isEmpty)
            }
            .onChange(of: typed) { problem = nil }
            if let problem { Text(problem).font(.caption).foregroundStyle(.red) }
            ForEach(model.englishKeepLower, id: \.self) { word in
                HStack {
                    Text(verbatim: word)
                    Spacer()
                    Button { model.removeEnglishKeepLower(word) } label: { Image(systemName: "minus.circle") }
                        .buttonStyle(.borderless)
                        .accessibilityLabel(Text(verbatim: "移除 \(word)"))
                }
            }
            if !model.englishKeepLower.isEmpty {
                Button(SettingsModel.englishKeepLowerClear) { asksToClear = true }
            }
        } label: {
            LabeledContent(SettingsModel.englishKeepLowerTitle, value: model.englishKeepLowerSummary)
        }
        // Taking a word away can make the reason untrue (已經有了, 清單已滿).
        .onChange(of: model.englishKeepLower) { problem = nil }
        .alert(SettingsModel.englishKeepLowerClearTitle, isPresented: $asksToClear) {
            Button(SettingsModel.englishKeepLowerClear, role: .destructive) { model.clearEnglishKeepLower() }
            // The default button, as in the other confirmations: Return must not delete.
            Button(SettingsModel.englishKeepLowerCancel, role: .cancel) {}.keyboardShortcut(.defaultAction)
        } message: {
            Text(SettingsModel.englishKeepLowerClearMessage)
        }
    }

    private func add() {
        guard !typed.isEmpty else { return }
        if let why = model.addEnglishKeepLower(typed) {
            problem = why
            AccessibilityNotification.Announcement(why).post()
        } else {
            typed = ""
        }
    }
}

/// One page's controls, system controls only; each control writes through `SettingsModel`. The sections are the single
/// form's (docs/spec/macos-shell.md §9.3), grouped by page.
struct SettingsPageForm: View {
    static let formWidth = SettingsLayout.formWidth
    /// Icon-to-slider gap, Syrtis's value (TokenBar GlassTintControl.swift `HStack(spacing: 8)`); not measured.
    private static let tintIconSpacing: CGFloat = 8
    /// The app icons in the 個別設定的 App list: one line of body text; not measured against any reference.
    private static let appIconSize: CGFloat = 16
    /// The load-mode row (docs/spec/c-abi.md §5.6; the same wording on Windows and Linux). The measured memory and latency of both modes are
    /// added to the popover per machine once measured; until then it says what the switch does, not that it is faster or smaller.
    static let speedFirstTitle = "速度優先"
    static let speedFirstInfo = "開啟後，詞庫與模型檔在輸入法執行期間留在記憶體裡；關閉時用到才讀取。切換後輸入法會重新載入。"
    private static let profileModeNote = "依 App 自動：聊天 App（Discord、LINE、訊息等）用聊天設定，其他 App 用書面設定。"
    /// The four pair checkboxes, in the order of the bits of `shanjie_engine_set_fuzzy` (docs/spec/decoder.md §6.2).
    private static let fuzzyPairs = ["ㄣ／ㄥ", "ㄓ／ㄗ", "ㄔ／ㄘ", "ㄕ／ㄙ"]
    /// Chosen by eye to arrange the 27 symbol checkboxes in two columns inside `formWidth`; not measured against any reference.
    private static let halfPunctColumnCount = 2
    /// Chosen by eye for the vertical gap between the three symbol groups and the reset button inside the disclosure group; not measured against any reference.
    private static let halfPunctGroupSpacing: CGFloat = 10
    /// Chosen by eye for the gap between a group's caption heading and its checkbox grid; not measured against any reference.
    private static let halfPunctHeaderSpacing: CGFloat = 4
    /// Chosen by eye for the row spacing inside the 2-column checkbox grid; not measured against any reference.
    private static let halfPunctRowSpacing: CGFloat = 6
    /// Chosen by eye for the top inset below the DisclosureGroup header row; not measured against any reference.
    private static let halfPunctTopPadding: CGFloat = 4
    let page: SettingsPage
    @ObservedObject var model: SettingsModel
    let appLabels: AppLabels
    /// Opens the 匯入自訂方案… sheet (`SettingsWindowController.importShuangpin`).
    /// The 可省略韻母 try field's text; not saved.
    @State private var tryText = ""

    var body: some View {
        Form {
            switch page {
            case .general:
                Section("鍵盤") {
                    Picker("鍵盤排列", selection: Binding(get: { model.layout }, set: { model.selectLayout($0) })) {
                        Text("標準").tag(InputMode.standard)
                        Text("倚天").tag(InputMode.eten)
                        Text(MenuText.layoutShuangpin).tag(InputMode.flypy)
                        Text("漢語拼音").tag(InputMode.pinyin)
                    }
                    // docs/spec/macos-shell.md §9.3: only for 雙拼. 自訂 is listed while a loadable file is stored; its basename is shown under the picker.
                    if model.showsShuangpinScheme {
                        Picker(MenuText.shuangpinScheme, selection: Binding(get: { model.shuangpinScheme }, set: { model.selectShuangpinScheme($0) })) {
                            Text(MenuText.shuangpinMicrosoft).tag(ShuangpinScheme.microsoft)
                            Text(MenuText.shuangpinGB).tag(ShuangpinScheme.gb)
                            if model.hasCustomShuangpin {
                                Text(MenuText.shuangpinCustom).tag(ShuangpinScheme.custom)
                            }
                        }
                        .accessibilityNote(([model.shuangpinCustomName.map(MenuText.shuangpinCustomFile)].compactMap { $0 } + [MenuText.shuangpinNote]).joined(separator: "\n"))
                        .disabled(model.shuangpinImportBusy)
                        if let name = model.shuangpinCustomName {
                            Text(verbatim: MenuText.shuangpinCustomFile(name))
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        HStack {
                            Button(MenuText.shuangpinImport) { model.importShuangpin() }
                            Button(MenuText.shuangpinReset) { model.resetShuangpinScheme() }
                        }
                        .disabled(model.shuangpinImportBusy)
                        Text(MenuText.shuangpinNote)
                            .font(.caption).foregroundStyle(.secondary)
                        if let error = model.shuangpinError {
                            Text(verbatim: error).font(.caption).foregroundStyle(.red)
                        }
                    }
                    // docs/spec/keys-and-composition.md §8.1: a native Picker; the next key follows it.
                    Picker(MenuText.punctLayout, selection: Binding(get: { model.displayedPunctLayout }, set: { model.setPunctLayout($0) })) {
                        Text(MenuText.punctLayoutApple).tag(PunctLayout.apple)
                        Text(MenuText.punctLayoutMcbopomofo).tag(PunctLayout.mcbopomofo)
                        if model.punctLayoutSupportsPinyin {
                            Text(MenuText.punctLayoutPinyin).tag(PunctLayout.pinyin)
                        }
                    }
                    .accessibilityNote(model.punctLayoutPreservedNote)
                    if let note = model.punctLayoutPreservedNote {
                        Text(note)
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    // docs/spec/keys-and-composition.md §8.1: native Toggle, caption note, and collapsed DisclosureGroup with 2-column checkboxes.
                    NotedToggle(MenuText.halfPunct, note: MenuText.halfPunctNote, isOn: Binding(get: { model.halfPunct }, set: { model.setHalfPunct($0) }))
                    DisclosureGroup(MenuText.halfPunctCustomize) {
                        VStack(alignment: .leading, spacing: Self.halfPunctGroupSpacing) {
                            ForEach(HalfPunctCatalog.groups) { group in
                                VStack(alignment: .leading, spacing: Self.halfPunctHeaderSpacing) {
                                    Text(group.title)
                                        .font(.caption).foregroundStyle(.secondary)
                                    LazyVGrid(
                                        columns: Array(repeating: GridItem(.flexible(), alignment: .leading), count: Self.halfPunctColumnCount),
                                        alignment: .leading,
                                        spacing: Self.halfPunctRowSpacing
                                    ) {
                                        ForEach(group.items) { item in
                                            Toggle(
                                                item.label,
                                                isOn: Binding(
                                                    get: { (model.halfPunctMask >> UInt32(item.bit)) & 1 == 1 },
                                                    set: { model.setHalfPunct(bit: item.bit, $0) }
                                                )
                                            )
                                            .toggleStyle(.checkbox)
                                            .disabled(model.isHalfPunctBitDisabled(item.bit))
                                        }
                                    }
                                }
                            }
                            if let note = model.halfPunctLayoutNote {
                                Text(note)
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                            Button(MenuText.halfPunctReset) {
                                model.resetHalfPunctMask()
                            }
                        }
                        .padding(.top, Self.halfPunctTopPadding)
                    }
                    .disabled(!model.halfPunct)
                    // docs/spec/keys-and-composition.md §4.1.1: rule 1m's Ctrl keys under key scheme 0; every layout.
                    NotedToggle(SettingsModel.ctrlPunctTitle, note: SettingsModel.ctrlPunctNote, isOn: Binding(get: { model.ctrlPunct }, set: { model.setCtrlPunct($0) }))
                    // docs/spec/keys-and-composition.md §4.1.2, §4.1.5: what the plain backtick does; greyed in Double Pinyin and Hanyu Pinyin.
                    Group {
                        Picker(SettingsModel.backtickKeyTitle, selection: Binding(get: { model.backtickKey }, set: { model.setBacktickKey($0) })) {
                            ForEach(BacktickKey.allCases, id: \.self) { Text(SettingsModel.backtickKeyLabel($0)).tag($0) }
                        }
                        .accessibilityNote(SettingsModel.backtickKeyNote)
                        Text(SettingsModel.backtickKeyNote)
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    .disabled(!model.backtickKeyEnabled)
                    // docs/spec/keys-and-composition.md §4.1.4: what Space does on a composition; greyed in Double Pinyin and Hanyu Pinyin.
                    Group {
                        Picker(SettingsModel.spaceBehaviorTitle, selection: Binding(get: { model.spaceBehavior }, set: { model.setSpaceBehavior($0) })) {
                            ForEach(SpaceBehavior.allCases, id: \.self) { Text(SettingsModel.spaceBehaviorLabel($0)).tag($0) }
                        }
                        .accessibilityNote(SettingsModel.spaceBehaviorNote)
                        Text(SettingsModel.spaceBehaviorNote)
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    .disabled(!model.spaceBehaviorEnabled)
                    NotedToggle("Shift + Enter 只確認組字", note: model.layout == .pinyin
                        ? "關閉時，按下會保留組字。開啟後，會把已選字和還沒轉換的拼音字母輸入到 App。組字區空白時，按鍵照常交給 App。"
                        : "關閉時，確認組字後，App 仍可能換行。開啟後，善解會攔下這次按鍵，讓你留在同一行繼續輸入。組字區空白時，按鍵照常交給 App。",
                        isOn: Binding(get: { model.shiftEnterCommitOnly }, set: { model.setShiftEnterCommitOnly($0) }))
                }
                Section("聊天／書面") {
                    Picker("切換方式", selection: Binding(get: { model.profileMode }, set: { model.setProfileMode($0) })) {
                        Text("依 App 自動").tag(ProfileMode.auto)
                        Text("一律聊天").tag(ProfileMode.chat)
                        Text("一律書面").tag(ProfileMode.formal)
                    }
                    .accessibilityNote(Self.profileModeNote)
                    Text(Self.profileModeNote)
                        .font(.caption).foregroundStyle(.secondary)
                    Text("個別設定的 App")
                    if model.appProfiles.isEmpty {
                        Text("在 App 裡打開善解選單，勾選「\(MenuText.appChat)」，就會列在這裡。")
                            .font(.caption).foregroundStyle(.secondary)
                    } else {
                        let items = appLabels.sorted(model.appProfiles)
                        let duplicateNames = Set(Dictionary(grouping: items, by: \.label.name).filter { $0.value.count > 1 }.keys)
                        ForEach(items, id: \.row.bundle) { item in
                            HStack {
                                Image(nsImage: item.label.icon).resizable().frame(width: Self.appIconSize, height: Self.appIconSize)
                                    .accessibilityHidden(true)
                                Text(verbatim: item.label.name)
                                Spacer()
                                // Dimmed outside 依 App 自動, where the choice is kept but not used; removing stays possible.
                                Text(item.row.chat ? "聊天" : "書面")
                                    .foregroundStyle(model.profileMode == .auto ? .secondary : .tertiary)
                                Button { model.removeAppProfile(item.row.bundle) } label: { Image(systemName: "minus.circle") }
                                    .buttonStyle(.borderless)
                                    .accessibilityLabel(Text(verbatim: MenuText.removeAppProfileLabel(
                                        name: item.label.name,
                                        bundle: item.row.bundle,
                                        duplicateName: duplicateNames.contains(item.label.name)
                                    )))
                            }
                        }
                    }
                }
                // docs/spec/macos-shell.md §9.2, docs/spec/c-abi.md §5.6: one row; what it does is one level down, in the ⓘ popover.
                Section {
                    HStack {
                        Toggle(Self.speedFirstTitle, isOn: Binding(get: { model.speedFirst }, set: { model.setSpeedFirst($0) }))
                        InfoButton(topic: Self.speedFirstTitle, text: Self.speedFirstInfo)
                    }
                }
            case .candidates:
                Section("選字") {
                    // docs/spec/keys-and-composition.md §6.1: the range of Space and Down; an open window keeps its own. Greyed in pinyin mode.
                    NotedToggle(SettingsModel.candidateForwardTitle, note: SettingsModel.candidateForwardNote, isOn: Binding(get: { model.candidateForward }, set: { model.setCandidateForward($0) }))
                        .disabled(!model.candidateForwardEnabled)
                    // docs/spec/keys-and-composition.md §4.1.6: the keys that pick a cell; greyed in Double Pinyin and Hanyu Pinyin.
                    Group {
                        Picker(SettingsModel.selectionKeysTitle, selection: Binding(get: { model.selectionKeys }, set: { model.setSelectionKeys($0) })) {
                            ForEach(SelectionKeys.allCases, id: \.self) { Text(SettingsModel.selectionKeysLabel($0)).tag($0) }
                        }
                        .accessibilityNote(SettingsModel.selectionKeysNote)
                        Text(SettingsModel.selectionKeysNote)
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    .disabled(!model.selectionKeysEnabled)
                    Toggle(MenuText.prediction, isOn: Binding(get: { model.prediction }, set: { model.setPrediction($0) }))
                    // docs/spec/prediction.md §9.4: right under 即時預測, greyed (setting kept) while it is off or in Flypy/Pinyin; not in the menu.
                    NotedToggle(MenuText.browserFirstSyllable, note: MenuText.browserFirstSyllableNote,
                                isOn: Binding(get: { model.browserFirstSyllable }, set: { model.setBrowserFirstSyllable($0) }))
                        .disabled(!model.browserFirstSyllableEnabled)
                    // Greyed while the prediction row is off or in Flypy (docs/spec/prediction.md §6).
                    if model.showsAbbreviation {
                        // The example lines are fixed: they do not move, take no clicks and follow no setting (docs/spec/prediction.md §6).
                        NotedToggle(MenuText.abbreviation, note: ([MenuText.abbreviationNote] + MenuText.abbreviationExamples).joined(separator: "\n"),
                                    isOn: Binding(get: { model.abbreviation }, set: { model.setAbbreviation($0) }))
                            .disabled(!model.abbreviationEnabled)
                        // A plain system text field the input method composes into: typing here is typing with 善解 itself.
                        // A grouped form draws a field without a border, so an empty one would not look like a field.
                        TextField(MenuText.abbreviationTry, text: $tryText).textFieldStyle(.roundedBorder)
                    }
                    // Same place as in the menu (after 即時預測 and 可省略韻母 when shown); greyed (setting kept) when the layout is Eten or Pinyin, like the menu item (docs/spec/english-mixed.md §1.1, §11).
                    // docs/spec/english-mixed.md §1.1: one line under the toggle, as the 聊天／書面 note above is written.
                    NotedToggle(MenuText.english, note: MenuText.englishDigitsNote, isOn: Binding(get: { model.english }, set: { model.setEnglish($0) }))
                        .disabled(!model.englishEnabled)
                    NotedToggle(SettingsModel.englishRawPreeditTitle, note: SettingsModel.englishRawPreeditNote, isOn: Binding(get: { model.englishRawPreedit }, set: { model.setEnglishRawPreedit($0) }))
                        .disabled(!model.englishRawPreeditEnabled)
                    NotedToggle(SettingsModel.englishLowerFirstTitle, note: SettingsModel.englishLowerFirstNote, isOn: Binding(get: { model.englishLowerFirst }, set: { model.setEnglishLowerFirst($0) }))
                        .disabled(!model.englishLowerFirstEnabled)
                    // docs/spec/english-mixed.md §4.9: the switch, and one level down the words it leaves alone; greyed with it.
                    NotedToggle(SettingsModel.englishOfficialCaseTitle, note: SettingsModel.englishOfficialCaseNote, isOn: Binding(get: { model.englishOfficialCase }, set: { model.setEnglishOfficialCase($0) }))
                        .disabled(!model.englishOfficialCaseEnabled)
                    EnglishKeepLowerEditor(model: model)
                        .disabled(!model.englishKeepLowerEnabled)
                    // docs/spec/english-mixed.md §11: under the toggle, with a line of what it costs; greyed on the
                    // toggle's condition and while the toggle is off. Placed before reversal-guard, which depends on it.
                    NotedToggle(MenuText.englishKeyOrder, note: MenuText.englishKeyOrderNote, isOn: Binding(get: { model.englishKeyOrder }, set: { model.setEnglishKeyOrder($0) }))
                        .disabled(!model.englishKeyOrderEnabled)
                    // docs/spec/english-mixed.md §1.1, §3.2: right under key-order; greyed unless key-order is enabled and on, since (b) needs it on.
                    NotedToggle(MenuText.englishReversalGuard, note: MenuText.englishReversalGuardNote, isOn: Binding(get: { model.englishReversalGuard }, set: { model.setEnglishReversalGuard($0) }))
                        .disabled(!model.englishReversalGuardEnabled)
                    NotedToggle(MenuText.englishOverwrite, note: MenuText.englishOverwriteNote, isOn: Binding(get: { model.englishOverwrite }, set: { model.setEnglishOverwrite($0) }))
                        .disabled(!model.englishOverwriteEnabled)
                    // docs/spec/keys-and-composition.md §9.1: always enabled (it works with the English mixing off too).
                    NotedToggle(MenuText.shiftToggle, note: MenuText.shiftToggleNote, isOn: Binding(get: { model.shiftToggle }, set: { model.setShiftToggle($0) }))
                    // Which Shift key: a native Picker right under the toggle that greys it.
                    Picker(MenuText.shiftSide, selection: Binding(get: { model.shiftSide }, set: { model.setShiftSide($0) })) {
                        Text(MenuText.shiftSideBoth).tag(ShiftSide.both)
                        Text(MenuText.shiftSideRight).tag(ShiftSide.right)
                        Text(MenuText.shiftSideLeft).tag(ShiftSide.left)
                    }
                    .disabled(!model.shiftSideEnabled)
                    // docs/spec/english-mixed.md §9, §11: always enabled, independent of the 中英混打 switch.
                    NotedToggle(MenuText.spacing, note: MenuText.spacingNote, isOn: Binding(get: { model.spacing }, set: { model.setSpacing($0) }))
                    Toggle(MenuText.simplifiedOutput, isOn: Binding(get: { model.simplifiedOutput }, set: { model.setSimplifiedOutput($0) }))
                    Toggle(MenuText.demote, isOn: Binding(get: { model.demote }, set: { model.setDemote($0) }))
                    // Right after the toggle that greys it. Greyed while 避免把敏感字詞排在前面 is off or the small model did not load,
                    // like the menu item: the core makes no rerank job then (docs/spec/semantic-rerank.md §8.2, §8.3).
                    Toggle(MenuText.rerank, isOn: Binding(get: { model.rerank }, set: { model.setRerank($0) }))
                        .disabled(!model.rerankEnabled)
                    // Rerank strength (docs/spec/semantic-rerank.md §8.2): always the three choices, greyed with the toggle,
                    // or when the loaded model has only the standard set.
                    Picker("強度", selection: Binding(get: { model.rerankLevel }, set: { model.setRerankLevel($0) })) {
                        Text("保守").tag(RerankLevel.conservative)
                        Text("標準").tag(RerankLevel.standard)
                        Text("積極").tag(RerankLevel.aggressive)
                    }
                    .pickerStyle(.segmented)
                    .disabled(!model.rerankLevelEnabled)
                }
                // docs/spec/lexicon-and-packs.md §4.2, §4.3: every pack switch lives here (the input menu only names the loaded packs); new packs join this section.
                Section("詞包") {
                    NotedToggle(MenuText.acgPack, note: model.acgDataLine, isOn: Binding(get: { model.acgPack }, set: { model.setAcgPack($0) }))
                    // Next to the other word pack; off until chosen (docs/spec/lexicon-and-packs.md §7.2, §4.1, §4.2).
                    Toggle(MenuText.quotePack, isOn: Binding(get: { model.quotePack }, set: { model.setQuotePack($0) }))
                    Toggle(MenuText.itPack, isOn: Binding(get: { model.itPack }, set: { model.setItPack($0) }))
                    Toggle(MenuText.beautyPack, isOn: Binding(get: { model.beautyPack }, set: { model.setBeautyPack($0) }))
                    Toggle(MenuText.memePack, isOn: Binding(get: { model.memePack }, set: { model.setMemePack($0) }))
                    Toggle(MenuText.medicalPack, isOn: Binding(get: { model.medicalPack }, set: { model.setMedicalPack($0) }))
                    Toggle(MenuText.legalPack, isOn: Binding(get: { model.legalPack }, set: { model.setLegalPack($0) }))
                    Toggle(MenuText.astroPack, isOn: Binding(get: { model.astroPack }, set: { model.setAstroPack($0) }))
                    Toggle(MenuText.acgmemePack, isOn: Binding(get: { model.acgmemePack }, set: { model.setAcgmemePack($0) }))
                }
                // docs/spec/decoder.md §6.1: all off by default. The adjacent-key checkbox is greyed (value kept) in the Eten layout, where
                // the core does nothing with it.
                Section("模糊輸入") {
                    ForEach(0..<Self.fuzzyPairs.count, id: \.self) { bit in
                        Toggle(Self.fuzzyPairs[bit], isOn: fuzzyBinding(bit))
                            .disabled(!model.fuzzySoundEnabled)
                    }
                    Toggle("鄰鍵打錯", isOn: fuzzyBinding(4))
                        .disabled(!model.fuzzyAdjacentEnabled)
                    // Bit 5: works in Zhuyin layouts (`standard` / `eten`), greyed in Flypy.
                    Toggle("單一注音打錯", isOn: fuzzyBinding(5))
                        .disabled(!model.fuzzyOneSymEnabled)
                    // docs/spec/decoder.md §6.6: on by default; a native checkbox like the others in the section (third-tone and colloquial sandhi, one switch).
                    Toggle(SettingsModel.tone3Title, isOn: Binding(get: { model.tone3 }, set: { model.setTone3($0) }))
                    Text(SettingsModel.oneSymNote)
                        .font(.caption).foregroundStyle(.secondary)
                    Text("鄰鍵打錯：打出詞庫沒有的讀音時，改用鍵盤上左右或上下排相鄰的鍵來猜；只適用標準鍵盤排列。開著時 go、so、cup 這類字會被收成中文，不會變英文；要英文就按住 Shift 打，或把這個關掉。" + SettingsModel.tone3Note)
                        .font(.caption).foregroundStyle(.secondary)
                }
            case .appearance:
                Section("外觀") {
                    // Before the glass tint (docs/spec/macos-shell.md §8.6.1). A candidate window already open keeps its orientation, so the next one uses the new setting. (The core also turns a prediction row on screen, but a click in this window is inferred, not measured, to commit the composition and hide the panel first.)
                    Picker("候選窗方向", selection: Binding(get: { model.candidateVertical }, set: { model.setCandidateVertical($0) })) {
                        Text("橫排").tag(false)
                        Text("直排").tag(true)
                    }
                    .pickerStyle(.segmented)
                    // The end icons are Syrtis's (TokenBar GlassTintControl.swift): outline at the clear end, filled at the deep
                    // end, in an HStack beside the slider. As the Slider's own value labels inside a grouped Form both came out
                    // filled on device. The slider keeps the regular size (Syrtis's is .small), as checked on
                    // device. The icons are decoration, hidden from VoiceOver; the slider carries the label.
                    LabeledContent("候選窗玻璃深淺") {
                        HStack(spacing: Self.tintIconSpacing) {
                            Image(systemName: "rectangle.on.rectangle")
                                .foregroundStyle(.secondary)
                                .accessibilityHidden(true)
                            Slider(value: Binding(get: { model.glassTint }, set: { model.setGlassTint($0) }), in: 0...1)
                                .accessibilityLabel("候選窗玻璃深淺")
                            Image(systemName: "rectangle.fill.on.rectangle.fill")
                                .foregroundStyle(.secondary)
                                .accessibilityHidden(true)
                        }
                    }
                    // The real bar's glass, cells and tint decision (the depth over an app while typing was not compared).
                    TintPreview(value: model.glassTint)
                }
            case .memory:
                Section("選字記憶") {
                    if model.pausedSecure { Text(MenuText.pausedSecure).foregroundStyle(.secondary) }
                    if model.unavailable { Text(MenuText.unavailable).foregroundStyle(.secondary) }
                    Toggle(MenuText.excludeBackup, isOn: Binding(get: { model.backupExcluded }, set: { model.setBackupExcluded($0) }))
                    Button(MenuText.clear) { model.clear() }
                    InspectRow(inspect: model.inspect)
                }
                Section {
                    UserWordsRow(model: model, words: model.userWords)
                    // docs/spec/keys-and-composition.md §4.1.7: one row as 速度優先 is; the ⓘ works while the toggle is greyed.
                    HStack {
                        NotedToggle(UserWordsText.marking, note: model.userWordMarkingEnabled ? nil : UserWordsText.markingGreyed,
                                    isOn: Binding(get: { model.userWordMarking }, set: { model.setUserWordMarking($0) }))
                            .disabled(!model.userWordMarkingEnabled)
                        InfoButton(topic: UserWordsText.marking, text: UserWordsText.markingNote)
                    }
                }
            case .diagnostics:
                Section("診斷") {
                    NotedToggle("記錄偶發問題的診斷資料", note: "只存在這台 Mac 的記憶體裡，不會自動送出。會記下放開 Shift 時算不算單按（按著 Shift 打字時不記）、切換中英、換 App 的時間與 App 的識別碼（例如 com.apple.TextEdit），以及每段期間 Shift 等修飾鍵是否都送到了輸入法（和系統的總次數比對，只記全部、部分或沒有，不記次數與哪個鍵），不記你打的字。紀錄留到輸入法結束，可能涵蓋好幾天；安全輸入時不記 Shift；輸入法察覺到安全輸入的那一段，這一項也不記；切換中英照記。",
                                isOn: Binding(get: { model.diagLog }, set: { model.setDiagLog($0) }))
                    Button("複製診斷紀錄…") { model.openDiagPreview() }
                        .disabled(model.diagLogEmpty)
                }
            case .about:
                if let updates = model.updates {
                    // docs/spec/install-and-update.md §3.8: the input method re-reads the permission on refreshExternal.
                    AboutSections(updates: updates, model: model).onAppear { model.refreshExternal() }
                }
            }
        }
        .formStyle(.grouped)
        .scrollContentBackground(.hidden)  // the opaque sheet of `SettingsBackdrop` shows, one colour with the title bar above
        .frame(width: Self.formWidth)
        // docs/spec/macos-shell.md §13.3: the whole text first; only 複製 puts it, unchanged, on the pasteboard.
        .sheet(isPresented: Binding(get: { model.diagPreview != nil }, set: { if !$0 { model.closeDiagPreview() } })) {
            VStack(alignment: .leading) {
                ScrollView {
                    Text(verbatim: model.diagPreview ?? "").font(.system(.caption, design: .monospaced))  // not selectable: ⌘C would skip the copy below
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(width: Self.diagPreviewSize.width, height: Self.diagPreviewSize.height)
                HStack {
                    Spacer()
                    Button("取消", role: .cancel) { model.closeDiagPreview() }.keyboardShortcut(.cancelAction)
                    Button("複製") { model.copyDiagPreview() }
                    .keyboardShortcut(.defaultAction)
                }
            }
            .padding()
        }
    }
    /// One 模糊輸入 checkbox's binding (bit `bit` of the flags).
    private func fuzzyBinding(_ bit: Int) -> Binding<Bool> {
        Binding(get: { (model.fuzzyFlags >> UInt32(bit)) & 1 == 1 }, set: { model.setFuzzy(bit: bit, $0) })
    }
    /// The preview's text area: wide enough for a line of the log in the caption monospaced font; not measured against a reference.
    private static let diagPreviewSize = CGSize(width: 460, height: 320)
}

/// 自訂詞 on the 選字記憶 page (docs/spec/macos-shell.md §9.3): how many there are; the list is behind the button.
private struct UserWordsRow: View {
    @ObservedObject var model: SettingsModel
    @ObservedObject var words: UserWordsModel

    var body: some View {
        LabeledContent(UserWordsText.title) {
            HStack {
                Text(verbatim: model.userWordsSummary)
                Button(UserWordsText.manage) { words.open() }
            }
        }
        .sheet(isPresented: Binding(get: { words.isOpen }, set: { if !$0 { words.close() } })) { UserWordsSheet(words: words) }
    }
}

/// The keys type Zhuyin into the field that has the keyboard, before the input method sees them (`BopomofoInput`), while `layout` is not `nil`.
private struct BopomofoKeys: ViewModifier {
    let layout: InputMode?
    /// What the monitor reads: it is installed once, and `layout` is another value with every redraw.
    private final class Now { var layout: InputMode?; var monitor: Any? }
    @State private var now = Now()

    func body(content: Content) -> some View {
        content
            .onAppear {
                now.layout = layout
                guard now.monitor == nil else { return }
                now.monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [now] event in
                    // The field editor of the sheet itself: a sheet or a popover over it has its own.
                    guard let layout = now.layout, let editor = event.window?.firstResponder as? NSTextView, editor.isFieldEditor else { return event }
                    return BopomofoInput.type(event, into: editor, layout: layout) ? nil : event
                }
            }
            .onChange(of: layout) { _, new in now.layout = new }
            .onDisappear {
                now.monitor.map(NSEvent.removeMonitor)
                now.monitor = nil
            }
    }
}

/// The list of the user's words. What each part shows, when a button works and what it does is `UserWordsModel`'s.
private struct UserWordsSheet: View {
    /// The list's area, that of the diagnostics preview; not measured against a reference.
    private static let listSize = CGSize(width: 460, height: 320)
    /// Eight characters of body text; the reading takes the rest.
    private static let wordWidth: CGFloat = 120
    /// Return adds the word while it is being typed, and is 完成 otherwise.
    private var isAdding: Bool { keyboard == .word || keyboard == .reading }
    @ObservedObject var words: UserWordsModel
    @FocusState private var keyboard: UserWordsModel.Focus?
    @AccessibilityFocusState private var voiceOver: UserWordsModel.Focus?

    var body: some View {
        VStack(alignment: .leading) {
            Text(UserWordsText.title).font(.headline)
            ForEach(Array((words.display?.notices ?? []).enumerated()), id: \.offset) { _, notice in
                HStack {
                    Text(verbatim: notice.text).fixedSize(horizontal: false, vertical: true)
                    Spacer()
                    if let button = notice.button {
                        Button(button.title) { words.press(button) }.disabled(!words.canChange)
                    }
                }
            }
            HStack {
                TextField(UserWordsText.word, text: $words.newWord)
                    .frame(width: Self.wordWidth)
                    .focused($keyboard, equals: .word)
                    .accessibilityFocused($voiceOver, equals: .word)
                TextField(UserWordsText.reading, text: $words.newReading)
                    .focused($keyboard, equals: .reading)
                    .accessibilityFocused($voiceOver, equals: .reading)
                Button(UserWordsText.add) { words.add() }
                    .disabled(!words.canAdd)
                    .keyboardShortcut(isAdding ? .defaultAction : nil)
                InfoButton(topic: UserWordsText.addTopic, text: UserWordsText.addInfo)
            }
            .textFieldStyle(.roundedBorder)
            // Right under the fields, where a word that was not taken is put right.
            if let message = words.message {
                Text(message).foregroundStyle(words.mustBeRead ? .red : .primary).fixedSize(horizontal: false, vertical: true)
            }
            TextField(UserWordsText.search, text: $words.search)
                .textFieldStyle(.roundedBorder)
                .focused($keyboard, equals: .search)
                .accessibilityFocused($voiceOver, equals: .search)
            List(words.rows) { row in
                HStack {
                    Text(verbatim: row.word.word)
                    Text(verbatim: row.word.reading).foregroundStyle(.secondary)
                    if row.word.unfinished { Text(UserWordsText.unfinished).font(.caption).foregroundStyle(.secondary) }
                    Spacer()
                    Button { if !isRepeatedPress(NSApp.currentEvent, answered: words.answered) { words.remove(row) } } label: { Image(systemName: "minus.circle") }
                        .buttonStyle(.borderless)
                        .accessibilityLabel(Text(verbatim: UserWordsText.remove(row.word.word)))
                        .focused($keyboard, equals: .row(row.id))
                        .accessibilityFocused($voiceOver, equals: .row(row.id))
                        .disabled(!words.canRemove(row))
                }
            }
            .overlay { if let text = words.placeholder { Text(text).multilineTextAlignment(.center).foregroundStyle(.secondary).padding() } }
            .frame(height: Self.listSize.height)
            HStack {
                Button(UserWordsText.importFile) { words.pickImport() }.disabled(!words.canImport)
                if words.isPicking {
                    Text(UserWordsText.picking).foregroundStyle(.secondary)
                    Button(UserWordsText.cancel) { words.cancelImport() }
                }
                Button(UserWordsText.clear) { words.clear() }.disabled(!words.canClear)
                InfoButton(topic: UserWordsText.removeTopic, text: UserWordsText.removeInfo)
                Spacer()
                Button(UserWordsText.close) { words.done() }.keyboardShortcut(isAdding ? nil : .defaultAction)
            }
        }
        .frame(width: Self.listSize.width)
        .padding()
        .sheet(isPresented: Binding(get: { words.preview != nil }, set: { if !$0 { words.cancelImport() } })) { ImportSheet(words: words) }
        .alert(words.confirmation?.title ?? "", isPresented: Binding(get: { words.confirmation != nil }, set: { if !$0 { words.cancelConfirmation() } }),
               presenting: words.confirmation) { asked in
            Button(asked.button, role: .destructive) { words.accept(asked) }
            // The default button, as in the confirmation of 清除選字記憶…: Return must not delete.
            Button(UserWordsText.cancel, role: .cancel) {}.keyboardShortcut(.defaultAction)
        } message: { asked in
            Text(asked.message)
        }
        // After the rows are redrawn: the button the focus goes to may be new, or disabled until then.
        .onReceive(words.focus) { target in
            DispatchQueue.main.async {
                if !words.holds(keyboard) { keyboard = target }
                if !words.holds(voiceOver) { voiceOver = target }
            }
        }
        .modifier(BopomofoKeys(layout: words.bopomofoLayout(at: keyboard)))
        .onAppear {
            words.isComposing = { (NSApp.keyWindow?.firstResponder as? NSTextView)?.hasMarkedText() == true }
            announce(words.placeholder)
            // Not the fields above it, the first of which a sheet picks by itself (`defaultFocus` does not change that): Return is 完成 until a word is being typed.
            DispatchQueue.main.async { keyboard = .search }
        }
        .onChange(of: words.placeholder) { _, text in announce(text) }
        .onChange(of: words.message) { _, text in announce(text) }
    }

    private func announce(_ text: String?) {
        if let text { AccessibilityNotification.Announcement(text).post() }
    }
}

/// What would come of a file of words, over the list: how many, which rows not and why, and how the file is read.
private struct ImportSheet: View {
    /// Narrower than the list behind it, so that stays in sight; not measured against a reference.
    private static let width: CGFloat = 400
    private static let errorsHeight: CGFloat = 140
    @ObservedObject var words: UserWordsModel
    private enum Answer { case cancel, confirm }
    @FocusState private var keyboard: Answer?

    var body: some View {
        let preview = words.preview ?? UserWordsImportResult(.done)  // still drawn while the sheet goes away
        VStack(alignment: .leading) {
            HStack {
                Text(UserWordsText.importTitle).font(.headline)
                InfoButton(topic: UserWordsText.importTitle, text: UserWordsText.importInfo)
            }
            Picker(UserWordsText.importFormat, selection: Binding(get: { words.format }, set: { words.readImport(format: $0, columns: words.columns) })) {
                ForEach(UserWordsImportFormat.allCases, id: \.self) { Text(UserWordsText.formatLabel($0)).tag($0) }
            }
            Picker(UserWordsText.importColumns, selection: Binding(get: { words.columns }, set: { words.readImport(format: words.format, columns: $0) })) {
                ForEach(UserWordsImportColumns.allCases, id: \.self) { Text(UserWordsText.columnsLabel($0)).tag($0) }
            }
            HStack {
                count(UserWordsText.countNew, preview.validNew)
                count(UserWordsText.countDuplicate, preview.duplicate)
                count(UserWordsText.countInvalid, preview.invalid)
                count(UserWordsText.countOverCap, preview.overCap)
            }
            if let text = UserWordsText.importBlocked(preview) { Text(text).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
            if !preview.errors.isEmpty {
                List {
                    ForEach(Array(preview.errors.enumerated()), id: \.offset) { Text(verbatim: UserWordsText.rowError($1)).monospacedDigit() }
                    let more = preview.invalid - UInt32(preview.errors.count)
                    if more > 0 { Text(verbatim: UserWordsText.moreErrors(more)).foregroundStyle(.secondary) }
                }
                .frame(height: Self.errorsHeight)
            }
            HStack {
                Spacer()
                Button(UserWordsText.cancel, role: .cancel) { words.cancelImport() }
                    .keyboardShortcut(.cancelAction)
                    .focused($keyboard, equals: .cancel)
                Button(UserWordsText.confirmImport) { words.confirmImport() }
                    .keyboardShortcut(.defaultAction)
                    .focused($keyboard, equals: .confirm)
                    .disabled(!words.canConfirmImport)
            }
        }
        .pickerStyle(.segmented)
        .frame(width: Self.width)
        .padding()
        // Not the ⓘ, which a sheet picks by itself as the first control.
        .onAppear { DispatchQueue.main.async { keyboard = words.canConfirmImport ? .confirm : .cancel } }
    }

    private func count(_ name: String, _ n: UInt32) -> some View {
        VStack {
            Text(verbatim: "\(n)").font(.title3.monospacedDigit())
            Text(name).font(.caption).foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .combine)
    }
}

/// 詞彙排序查詢… on the 選字記憶 page (docs/spec/macos-shell.md §9.3).
private struct InspectRow: View {
    @ObservedObject var inspect: InspectModel

    var body: some View {
        Button(InspectText.open) { inspect.open() }
            .sheet(isPresented: Binding(get: { inspect.isOpen }, set: { if !$0 { inspect.close() } })) { InspectSheet(inspect: inspect) }
    }
}

/// The question on top, the candidates under it: a line each, the numbers one level down.
private struct InspectSheet: View {
    /// The size of the list of the user's words.
    private static let listSize = CGSize(width: 460, height: 320)
    /// Two characters and the placeholder.
    private static let leftWidth: CGFloat = 120
    @ObservedObject var inspect: InspectModel
    @FocusState private var inQuery: Bool

    var body: some View {
        VStack(alignment: .leading) {
            Text(InspectText.title).font(.headline)
            HStack {
                TextField(inspect.bopomofoKeys ? UserWordsText.reading : InspectText.query, text: $inspect.query).focused($inQuery)
                if inspect.bopomofoLayout != nil {
                    // Native checkbox: .toggleStyle(.button) ignores .tint(.secondary) in an active macOS key window
                    // and fills bright accent blue beside the default 查詢 CTA.
                    Toggle(InspectText.bopomofoKeys, isOn: $inspect.bopomofoKeys).toggleStyle(.checkbox)
                }
                TextField(InspectText.left, text: $inspect.left).frame(width: Self.leftWidth)
                Button(InspectText.ask) { inspect.ask() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(!inspect.canAsk)
                InfoButton(topic: InspectText.title, text: InspectText.info)
            }
            .textFieldStyle(.roundedBorder)
            if !(inspect.result?.groups.isEmpty ?? true) {
                Text(InspectText.scoreHint).font(.caption).foregroundStyle(.secondary)
            }
            List {
                ForEach(Array((inspect.result?.groups ?? []).enumerated()), id: \.offset) { _, group in
                    Section {
                        ForEach(group.candidates, id: \.rank) { InspectCandidateRow(candidate: $0) }
                    } header: {
                        Text(verbatim: group.reading)
                    }
                }
            }
            // Another reading starts at its top with every row closed; the same one with other text before it stays as it is.
            .id(inspect.result?.groups.map(\.reading) ?? [])
            .overlay { if let text = note { Text(text).foregroundStyle(.secondary).padding() } }
            .frame(height: Self.listSize.height)
            if inspect.result?.truncated == true { Text(InspectText.truncated).font(.caption).foregroundStyle(.secondary) }
            HStack {
                Spacer()
                Button(InspectText.close) { inspect.close() }.keyboardShortcut(.cancelAction)
            }
        }
        .frame(width: Self.listSize.width)
        .padding()
        .modifier(BopomofoKeys(layout: inspect.bopomofoLayout(inQuery: inQuery)))
        .onChange(of: inspect.bopomofoKeys) { inQuery = true }
        .onChange(of: inspect.message) { _, text in if let text { AccessibilityNotification.Announcement(text).post() } }
    }

    private var note: String? { inspect.isAsking ? InspectText.asking : inspect.message }
}

private struct InspectCandidateRow: View {
    /// Three digits, so the words stand in one column.
    private static let rankWidth: CGFloat = 28
    let candidate: InspectCandidate

    var body: some View {
        DisclosureGroup {
            row(InspectText.base, InspectText.score(candidate.base))
            if !candidate.rules.isEmpty { row(InspectText.rulesTitle, InspectText.rules(candidate.rules).joined(separator: "、")) }
            row(InspectText.learnedFrom, InspectText.context(candidate.context))
            if candidate.context != .none {
                row(InspectText.learned, InspectText.score(candidate.learned))
                if let day = InspectText.day(candidate.day) { row(InspectText.lastUsed, day) }
            }
        } label: {
            HStack {
                Text(verbatim: "\(candidate.rank)").monospacedDigit().foregroundStyle(.secondary).frame(width: Self.rankWidth, alignment: .trailing)
                Text(verbatim: candidate.word)
                badge(InspectText.source(candidate.source))
                if candidate.context != .none { badge(InspectText.learnedFrom) }
                Spacer()
                Text(verbatim: InspectText.score(candidate.effective)).monospacedDigit()
                    .accessibilityLabel(Text(verbatim: "\(InspectText.effective) \(InspectText.score(candidate.effective))"))
            }
        }
    }

    private func row(_ name: String, _ value: String) -> some View {
        LabeledContent(name) { Text(verbatim: value).monospacedDigit() }.font(.caption)
    }

    private func badge(_ text: String) -> some View {
        Text(text).font(.caption).foregroundStyle(.secondary)
            .padding(.horizontal, 5).padding(.vertical, 1)  // as tight as the caption allows; not measured against a reference
            .background(.quaternary, in: Capsule())
    }
}

/// The 關於 page (docs/spec/install-and-update.md §3.4–§3.6): version, the update controls, the site and the licence line. The
/// decisions behind it (what the version reads, when a check runs, what the result says) are `Updates`, in ShanjieKit.
private struct AboutSections: View {
    /// The site's front page, also the cask's homepage (packaging/Casks/bopomola.rb).
    private static let site = URL(string: "https://bopomola.dev/")!
    /// The bundled models (docs/spec/models.md §1), read once; empty (no section) when models.tsv is missing or unreadable.
    let updates: UpdatesState
    @ObservedObject var model: SettingsModel

    var body: some View {
        Section("善解輸入法") {
            LabeledContent("版本", value: model.snapshot.versionText)
        }
        if !model.snapshot.models.isEmpty {
            Section("模型") {
                ForEach(model.snapshot.models, id: \.file) { row in LabeledContent { Text(verbatim: row.code) } label: { Text(verbatim: row.name) } }
            }
        }
        Section("更新") {
            NotedToggle("自動檢查更新", note: UpdateText.autoCheckNote, isOn: Binding(get: { updates.autoCheck }, set: { model.setAutoCheck($0) }))
            Picker(UpdateText.checkIntervalTitle, selection: Binding(get: { updates.checkInterval }, set: { model.setUpdateCheckInterval($0) })) {
                ForEach(UpdateCheckInterval.allCases, id: \.self) {
                    Text(UpdateText.checkIntervalLabel($0)).tag($0)
                }
            }
            .disabled(!updates.autoCheck)
            // docs/spec/install-and-update.md §3.8: off with 自動檢查更新 (no background check, so no notification).
            NotedToggle(UpdateText.notifyToggle, note: UpdateText.notifyNote, isOn: Binding(get: { updates.notifyEnabled }, set: { model.setNotify($0) }))
                .disabled(!updates.autoCheck)
            if updates.showsPermissionLine {
                HStack {
                    Text(UpdateText.permissionOff).font(.caption).foregroundStyle(.secondary)
                    Spacer()
                    Button(UpdateText.openNotificationSettings) { model.openNotificationSettings() }
                }
            }
            Text(model.snapshot.location == .system ? UpdateText.locationSystem : UpdateText.locationUser).font(.caption).foregroundStyle(.secondary)
            LabeledContent("上次檢查") {
                Text(status).foregroundStyle(.secondary)
            }
            HStack {
                Button("立即檢查") { model.checkNow() }
                    .disabled(updates.checking)
                if let v = updates.available {
                    Button(UpdateText.install(v)) { model.installUpdate() }
                        .disabled(updates.checking)
                }
            }
        }
        Section {
            Link("bopomola.dev", destination: Self.site)
            Text("程式以 Apache-2.0 授權釋出，內含的 Sparkle 是 MIT；詞庫與模型的授權與出處在 App 的 Resources/LICENSES。")
                .font(.caption).foregroundStyle(.secondary)
        }
    }

    /// 「日期 時間・結果」, 檢查中… while a check runs, — before any check.
    private var status: String {
        if updates.checking { return UpdateText.checking }
        guard let date = updates.lastCheck else { return "—" }
        let when = date.formatted(date: .numeric, time: .shortened)
        return UpdateText.result(updates.result, available: updates.available).map { "\(when)・\($0)" } ?? when
    }
}

/// The name and icon of one app in the 個別設定的 App list (docs/spec/macos-shell.md §9.3), looked up here so `SettingsModel` and
/// the tests never touch NSWorkspace. An app that is gone shows its bundle ID and the generic app icon. This code logs nothing;
/// whether the system's LaunchServices lookup logs the queried bundle ID is unverified (to be checked on a device; docs/spec/macos-shell.md §6.1).
struct AppLabel {
    let name: String
    let icon: NSImage

    init(bundle: String) {
        if let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundle) {
            name = FileManager.default.displayName(atPath: url.path)
            icon = NSWorkspace.shared.icon(forFile: url.path)
        } else {
            name = bundle
            icon = NSWorkspace.shared.icon(for: .applicationBundle)
        }
    }
}

/// `AppLabel`s by bundle ID, so the list looks an app up once rather than on every redraw (a glass tint drag redraws the whole
/// form). Only bundle IDs not seen yet are looked up; ones no longer listed are forgotten, so a removed and re-added app is
/// looked up again.
@MainActor
final class AppLabels {
    private var byBundle: [String: AppLabel] = [:]

    /// The rows by name, then bundle ID, so equal names keep a fixed order.
    func sorted(_ rows: [AppProfileRow]) -> [(row: AppProfileRow, label: AppLabel)] {
        var kept: [String: AppLabel] = [:]
        let items = rows.map { row in
            let label = byBundle[row.bundle] ?? AppLabel(bundle: row.bundle)
            kept[row.bundle] = label
            return (row: row, label: label)
        }
        byBundle = kept
        return items.sorted {
            let order = $0.label.name.localizedStandardCompare($1.label.name)
            return order == .orderedSame ? $0.row.bundle < $1.row.bundle : order == .orderedAscending
        }
    }
}

