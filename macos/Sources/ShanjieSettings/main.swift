import AppKit
import Darwin
import ShanjieSettingsKit
import SwiftUI

// 善解設定.app (SETTINGS-PROC-1): the settings window in its own process, so the input method never loads SwiftUI. The input method
// starts it with posix_spawn: fd 0 is the input method's events, fd 1 this program's commands, fd 2 /dev/null, no environment. It
// owns no setting: it reads none and writes no preference or container file; every value comes in a snapshot and every control
// goes out as a command. It ends when its window closes, when fd 0 reaches EOF (the input method is gone) or a write gets EPIPE.

setvbuf(stdout, nil, _IONBF, 0)
_ = fcntl(1, F_SETNOSIGPIPE, 1)

/// Writes commands to fd 1. Blocking writes are fine on this side: the input method always reads (its reader never waits on us),
/// and a dead input method gives EPIPE, which ends this program.
enum Outbox {
    static func send(_ c: SettingsCommand) {
        var line = c.encoded()
        line.append(0x0A)
        let ok = line.withUnsafeBytes { buf -> Bool in
            var off = 0
            while off < buf.count {
                let n = write(1, buf.baseAddress! + off, buf.count - off)
                if n < 0 { if errno == EINTR { continue }; return false }
                off += n
            }
            return true
        }
        if !ok { exit(0) }  // EPIPE: the input method is gone
    }
}

/// The settings model's backend over the pipes.
@MainActor
final class RemoteBackend: SettingsBackend {
    var onEvent: ((SettingsEvent) -> Void)?
    func send(_ command: SettingsCommand) { Outbox.send(command) }
}

/// The build both programs carry (Info.plist `ShanjieBuildID`, written by scripts/build-app.sh into both bundles on every build):
/// the input method read its own when it started, this program reads its own from disk, so an input method still running from
/// before an update, which started a newer settings program, is caught at the handshake. `dev` when absent (swift run, tests).
let buildID = (Bundle.main.object(forInfoDictionaryKey: "ShanjieBuildID") as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "dev"

/// A non-activating panel (SETTINGS-PROC-1 §9, erratum 1): it takes the keyboard without activating this program, so 善解設定…
/// gives a window that can be typed into at once while the frontmost app stays as it is. No main menu (an accessory program):
/// ⌘W and ⌘Q close it, and the text field's editing keys are sent to the first responder here.
final class SettingsPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .shift, .option, .control])
        let key = event.charactersIgnoringModifiers?.lowercased()
        if isCloseWindowShortcut(flags: event.modifierFlags, charactersIgnoringModifiers: event.charactersIgnoringModifiers)
            || (flags == .command && key == "q") {
            performClose(nil)
            return true
        }
        return Self.edit(event, from: self) || super.performKeyEquivalent(with: event)
    }

    /// The text field's editing keys, which come from a main menu elsewhere.
    static func edit(_ event: NSEvent, from sender: NSWindow) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .shift, .option, .control])
        let key = event.charactersIgnoringModifiers?.lowercased()
        let action: Selector?
        switch (flags, key) {
        case (.command, "a"): action = #selector(NSText.selectAll(_:))
        case (.command, "c"): action = #selector(NSText.copy(_:))
        case (.command, "v"): action = #selector(NSText.paste(_:))
        case (.command, "x"): action = #selector(NSText.cut(_:))
        case (.command, "z"): action = Selector(("undo:"))
        case ([.command, .shift], "z"): action = Selector(("redo:"))
        default: action = nil
        }
        guard let action else { return false }
        return NSApp.sendAction(action, to: nil, from: sender)
    }
}

@MainActor
final class SettingsApp: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private let backend = RemoteBackend()
    private lazy var model = SettingsModel(backend: backend)
    private let navigation = SettingsNavigation()
    private let appLabels = AppLabels()
    private var window: SettingsPanel?

    func applicationDidFinishLaunching(_ notification: Notification) {
        // AppKit writes nothing for this program: no restored windows (the window is not restorable either).
        UserDefaults.standard.register(defaults: ["NSQuitAlwaysKeepsWindows": false])
        Outbox.send(.hello(protocolVersion: SettingsWire.protocolVersion, build: buildID))
        Thread.detachNewThread { Self.readLoop() }
        NotificationCenter.default.addObserver(forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main) {
            [weak self] _ in MainActor.assumeIsolated { self?.refit() }
        }
        // A sheet is a window of its own, made by SwiftUI: neither this delegate nor `SettingsPanel` sees it come to the front or its keys.
        NotificationCenter.default.addObserver(self, selector: #selector(windowBecameKey(_:)), name: NSWindow.didBecomeKeyNotification, object: nil)
        NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            guard let sheet = event.window, sheet.sheetParent != nil else { return event }
            return SettingsPanel.edit(event, from: sheet) ? nil : event
        }
    }

    @objc private func windowBecameKey(_ notification: Notification) {
        guard let window, (notification.object as? NSWindow)?.sheetParent === window else { return }
        model.refreshExternal()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
    func application(_ application: NSApplication, open urls: [URL]) {}

    /// fd 0, line by line with the cap; every event to the main thread. EOF or a read error ends the program; a line that is
    /// too long or does not decode too (the input method of the same build sent it, so it is never guessed at). The handshake is
    /// checked here (§1.2: nothing before the input method's `hello`): on a mismatch reading stops for good, so the input method
    /// closing its end does not end this program before 請重新開啟輸入法 is read.
    nonisolated static func readLoop() {
        var splitter = LineSplitter(cap: SettingsWire.maxLineToSettings)
        var buf = [UInt8](repeating: 0, count: 64 * 1024)
        var shaken = false
        while true {
            let n = read(0, &buf, buf.count)
            if n < 0, errno == EINTR { continue }
            if n <= 0 { exit(0) }
            guard let lines = try? splitter.feed(Data(buf[0..<n])) else { exit(0) }
            for line in lines {
                guard let e = try? SettingsEvent.decode(line) else { exit(0) }
                if !shaken {
                    guard case .hello(let v, let b) = e else { exit(0) }
                    guard v == SettingsWire.protocolVersion, b == buildID else {
                        DispatchQueue.main.async { MainActor.assumeIsolated { (NSApp.delegate as? SettingsApp)?.mismatch() } }
                        return
                    }
                    shaken = true
                    continue
                }
                DispatchQueue.main.async { MainActor.assumeIsolated { (NSApp.delegate as? SettingsApp)?.handle(e) } }
            }
        }
    }

    func handle(_ e: SettingsEvent) {
        switch e {
        case .hello: exit(0)  // a second hello is a protocol error
        case .show(let page):
            if let page { navigation.page = page }
            show()
        case .showUserWords:
            navigation.page = .memory
            model.closeDiagPreview()  // a window has one sheet at a time
            model.inspect.close()
            show()
            // Once the page is there: the list is a sheet of it.
            DispatchQueue.main.async { [self] in MainActor.assumeIsolated { model.apply(e) } }
        case .close: window?.close()
        default: model.apply(e)
        }
    }

    func mismatch() {
        let alert = NSAlert()
        alert.messageText = "請重新開啟輸入法"
        alert.informativeText = "善解已更新，請切換到別的輸入法再切回善解，或登出再登入。"
        alert.window.level = .floating
        alert.runModal()
        exit(0)
    }

    private func show() {
        let w = window ?? makeWindow()
        window = w
        let screen = Self.screenUnderMouse()
        fit(w, on: screen)
        center(w, on: screen)
        // Not NSApp.activate(): a request the system refuses for an app the user did not click (cooperative activation); the
        // non-activating panel takes the keyboard on its own (step 0).
        w.makeKeyAndOrderFront(nil)
        w.orderFrontRegardless()
        w.makeKey()
    }

    func windowDidBecomeKey(_ notification: Notification) { model.refreshExternal() }

    func windowWillClose(_ notification: Notification) {
        // The only way out besides EOF and EPIPE (step 0: terminate-after-last-window ended the program before its window showed).
        model.windowWillClose()
        DispatchQueue.main.async { exit(0) }
    }

    /// The backdrop runs under the title bar (docs/spec/macos-shell.md §9.2). 32 pt on the machine (review probe).
    static let titleBarHeight = NSWindow.frameRect(forContentRect: NSRect(x: 0, y: 0, width: 100, height: 100), styleMask: [.titled, .closable]).height - 100

    private func makeWindow() -> SettingsPanel {
        // Behind the content, never around it: glass under the sidebar, opaque under the form; both SwiftUI columns hide their own background.
        let backdrop = SettingsBackdrop(sidebarWidth: SettingsForm.sidebarWidth)
        let host = NSHostingView(rootView: SettingsForm(model: model, appLabels: appLabels, navigation: navigation))
        host.safeAreaRegions = []
        host.sizingOptions = []
        let container = NSView()
        let layers: [(NSView, CGFloat)] = [(backdrop, 0), (host, Self.titleBarHeight)]
        for (v, top) in layers {
            v.translatesAutoresizingMaskIntoConstraints = false
            container.addSubview(v)
            NSLayoutConstraint.activate([
                v.leadingAnchor.constraint(equalTo: container.leadingAnchor), v.trailingAnchor.constraint(equalTo: container.trailingAnchor),
                v.topAnchor.constraint(equalTo: container.topAnchor, constant: top), v.bottomAnchor.constraint(equalTo: container.bottomAnchor),
            ])
        }
        let w = SettingsPanel(contentRect: .zero, styleMask: [.titled, .closable, .fullSizeContentView, .nonactivatingPanel],
                              backing: .buffered, defer: false)
        w.titlebarAppearsTransparent = true
        w.contentView = container
        w.title = "善解設定"
        w.isOpaque = false
        w.backgroundColor = .clear
        w.isReleasedWhenClosed = false
        w.isRestorable = false
        // Above ordinary app windows (docs/spec/macos-shell.md §9.1); the input method's import panel is one level higher.
        w.level = .floating
        w.isFloatingPanel = true
        w.becomesKeyOnlyIfNeeded = false
        w.hidesOnDeactivate = false
        // On the active space, including a full-screen app's (SETTINGS-PROC-1 §9: checked in the VM).
        w.collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary]
        w.delegate = self
        return w
    }

    private func fit(_ w: NSWindow, on screen: NSScreen?) {
        let top = w.frame.maxY
        let visible = screen?.visibleFrame.height ?? .greatestFiniteMagnitude
        w.setContentSize(NSSize(width: SettingsForm.width, height: SettingsLayout.frameHeight(visibleHeight: visible)))
        w.setFrameTopLeftPoint(NSPoint(x: w.frame.minX, y: top))
    }

    private func refit() {
        guard let window, window.isVisible else { return }
        let screen = window.screen ?? NSScreen.main
        fit(window, on: screen)
        if let area = screen?.visibleFrame { window.setFrameOrigin(settingsFrame(window.frame, clampedInto: area).origin) }
    }

    /// The screen the mouse is on: the user just clicked the input menu there.
    private static func screenUnderMouse() -> NSScreen? {
        let mouse = NSEvent.mouseLocation
        return NSScreen.screens.first(where: { NSMouseInRect(mouse, $0.frame, false) }) ?? NSScreen.main
    }

    private func center(_ w: NSWindow, on screen: NSScreen?) {
        guard let area = screen?.visibleFrame else { return }
        w.setFrameOrigin(NSPoint(x: area.midX - w.frame.width / 2, y: area.midY - w.frame.height / 2))
    }
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let delegate = SettingsApp()
    app.delegate = delegate
    withExtendedLifetime(delegate) { app.run() }
}
