import AppKit
import Darwin
import OSLog
import ShanjieKit

/// 善解設定… (docs/spec/macos-shell.md §9.1, SETTINGS-PROC-1): the window runs in `Contents/Helpers/善解設定.app`, started here with
/// `posix_spawn` (only fds 0 and 1 handed over, fd 2 to /dev/null, no environment, every other fd closed), so the input method never
/// loads SwiftUI. One child at a time; a second 善解設定… brings the open window forward. The child's commands reach `SettingsHost`;
/// the 雙拼 import's file panel is opened here, where the user-selected-file permission is. Nothing here blocks the main thread; the
/// only log lines are two fixed texts (§1.1, §1.2): the program ended abnormally, or it sent something undecodable.
@MainActor
final class SettingsLauncher {
    /// After `close()`'s `close` event, SIGTERM when the child has not ended (provisional, SETTINGS-PROC-1 step 0 item 11 not measured).
    static let closeGrace: TimeInterval = 1
    /// Then SIGKILL.
    static let killGrace: TimeInterval = 2
    /// `refreshExternal` reads secure input and the backup flag, `checkNow` goes to the network: repeats closer than this are dropped.
    static let debounce: TimeInterval = 1
    /// Commands that do synchronous work on the main thread (read and check a scheme file, export the diagnostics, open the update
    /// helper, System Settings or a dialog): repeats closer than this are dropped. A person clicks far slower.
    static let heavyInterval: TimeInterval = 0.5
    /// After the connection closes, how long a child that has not ended gets before SIGKILL (a stopped or stuck child would
    /// otherwise keep the one slot, and 善解設定… would do nothing). A child showing the handshake's 請重新開啟輸入法 gets longer.
    static let mismatchGrace: TimeInterval = 60
    /// `waitpid(WNOHANG)` may run before the exited child is reapable: retried this often, this many times.
    static let reapRetry: TimeInterval = 0.05
    static let reapTries = 40
    /// SETTINGS-PROC-1 §1.6: on release builds the child must be this program's own Developer ID helper, the same anchor as the updater.
    static let requirementText =
        #"anchor apple generic and identifier "com.nyanako.inputmethod.shanjie.settings" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "2LJ882GPY8""#

    private static let log = Logger(subsystem: "com.nyanako.inputmethod.shanjie", category: "settings")

    private let host: SettingsHost
    private let buildID: String
    private var pipe: SettingsPipe?
    /// The running child, until reaped; a child left showing the handshake's 請重新開啟輸入法 has no pipe but is still here.
    private var child: pid_t = 0
    private var exitSource: DispatchSourceProcess?
    /// What a window that is not up yet shows first.
    private var pending = SettingsEvent.show(nil)
    private var importPanel: NSOpenPanel?
    /// Throttle times are `systemUptime` (monotonic): setting the clock back must not stall commands.
    private var last: [String: TimeInterval] = [:]
    /// `close(then:)` continuations, run once the child is reaped or the grace ran out, whichever comes first.
    private var afterClose: [@MainActor () -> Void] = []
    /// The app that was in front when the import panel activated this process; activated again when the panel goes.
    private var previous: NSRunningApplication?

    init(shell: Shell) {
        host = SettingsHost(shell: shell)
        host.models = ModelList.load(from: Bundle.main.url(forResource: "models", withExtension: "tsv"))
        host.location = Bundle.main.bundleURL.deletingLastPathComponent().path == "/Library/Input Methods" ? .system : .user
        let localized = (Bundle.main.localizedInfoDictionary?["CFBundleDisplayName"] as? String).flatMap { $0.isEmpty ? nil : $0 }
        let plain = (Bundle.main.infoDictionary?["CFBundleDisplayName"] as? String).flatMap { $0.isEmpty ? nil : $0 }
        host.displayName = localized ?? plain ?? "善解"
        buildID = (Bundle.main.object(forInfoDictionaryKey: "ShanjieBuildID") as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "dev"
        host.onEvent = { [weak self] e in self?.pipe?.send(e) }
        host.onImportRequest = { [weak self] in self?.openImportPanel() }
    }

    /// `what`: one of the events that bring the window forward.
    func show(_ what: SettingsEvent = .show(nil)) {
        if let pipe, pipe.isOpen {
            if pipe.handshakeDone { pipe.send(what) } else if what != .show(nil) { pending = what }
            return
        }
        guard child == 0 else { return }  // a child still ending, or showing the handshake's line
        pending = what
        spawn()
    }

    /// Before 善解更新 or System Settings opens (docs/spec/install-and-update.md §3.6, §3.8): the window closes. Never waits here;
    /// the child that does not end in time gets SIGTERM, then SIGKILL, from timers.
    /// Sends `close`; `then` runs once the child ended or after `closeGrace` (then SIGTERM), never blocking (contract §1.2, §1.4).
    func close(then: @escaping @MainActor () -> Void = {}) {
        guard child != 0 else { return then() }
        afterClose.append(then)
        closeImportPanel()
        // Before the handshake the window is not up yet and `close` would be dropped (only `hello` goes out), so a late `hello`
        // would still bring it up: end the child instead.
        if pipe?.handshakeDone == false { pipe?.close() } else { pipe?.send(.close) }
        let pid = child
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.closeGrace) { [weak self] in
            MainActor.assumeIsolated {
                // Reaped already: the reap ran the continuations, and any now queued belong to a newer child.
                guard let self, self.child == pid else { return }
                self.pipe?.close()  // SIGTERM; `disconnected` arms the SIGKILL
                self.runAfterClose()
            }
        }
    }

    private func runAfterClose() {
        let pending = afterClose
        afterClose = []
        for f in pending { f() }
    }

    // MARK: child

    private func spawn() {
        let app = Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/善解設定.app")
        guard let exe = Bundle(url: app)?.executableURL?.path else { return }
        #if SHANJIE_RELEASE_BUILD
        guard Self.isOwnHelper(app) else { return }
        #endif
        var toChild: [Int32] = [-1, -1], fromChild: [Int32] = [-1, -1]
        guard Darwin.pipe(&toChild) == 0 else { return }
        guard Darwin.pipe(&fromChild) == 0 else {
            Darwin.close(toChild[0]); Darwin.close(toChild[1])
            return
        }
        // Close-on-exec at once: anything else this process starts meanwhile must not hold an end (the EOF that ends the child
        // depends on it). `adddup2` clears it on the child's fds 0 and 1.
        // Any step that fails means no spawn: without CLOEXEC_DEFAULT the child would inherit every other descriptor.
        var ok = (toChild + fromChild).allSatisfy { fcntl($0, F_SETFD, FD_CLOEXEC) != -1 }
        var fa: posix_spawn_file_actions_t?
        var attr: posix_spawnattr_t?
        let faInit = posix_spawn_file_actions_init(&fa) == 0
        let attrInit = posix_spawnattr_init(&attr) == 0
        ok = ok && faInit && attrInit
            && posix_spawn_file_actions_adddup2(&fa, toChild[0], 0) == 0
            && posix_spawn_file_actions_adddup2(&fa, fromChild[1], 1) == 0
            && posix_spawn_file_actions_addopen(&fa, 2, "/dev/null", O_WRONLY, 0) == 0
        // An empty signal mask and default actions: whatever this thread blocks or ignores, SIGTERM and SIGPIPE end the child.
        var none = sigset_t(), defaults = sigset_t()
        sigemptyset(&none)
        sigemptyset(&defaults)
        for s in [SIGTERM, SIGPIPE, SIGHUP, SIGINT] { sigaddset(&defaults, s) }
        ok = ok && posix_spawnattr_setsigmask(&attr, &none) == 0
            && posix_spawnattr_setsigdefault(&attr, &defaults) == 0
            && posix_spawnattr_setflags(&attr, Int16(POSIX_SPAWN_CLOEXEC_DEFAULT | POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSIGDEF)) == 0
        var pid: pid_t = 0
        let argv: [UnsafeMutablePointer<CChar>?] = [strdup(exe), nil]
        let envp: [UnsafeMutablePointer<CChar>?] = [nil]
        let rc = ok ? posix_spawn(&pid, exe, &fa, &attr, argv, envp) : -1
        if faInit { posix_spawn_file_actions_destroy(&fa) }
        if attrInit { posix_spawnattr_destroy(&attr) }
        free(argv[0])
        Darwin.close(toChild[0])
        Darwin.close(fromChild[1])
        guard rc == 0 else {
            Darwin.close(toChild[1]); Darwin.close(fromChild[0])
            return
        }
        child = pid
        let src = DispatchSource.makeProcessSource(identifier: pid, eventMask: .exit, queue: .main)
        src.setEventHandler { [weak self] in MainActor.assumeIsolated { self?.reap(pid, tries: Self.reapTries) } }
        exitSource = src
        src.resume()
        let p = SettingsPipe(pid: pid, toChild: toChild[1], fromChild: fromChild[0])
        p.onHello = { [weak self, weak p] version, build in
            guard let self, version == SettingsWire.protocolVersion, build == self.buildID else {
                // §1.2: the child shows 請重新開啟輸入法 and ends by itself; no command of it is taken.
                p?.terminateOnClose = false
                return false
            }
            return true
        }
        p.onHandshake = { [weak self] in
            guard let self else { return }
            self.host.sendAll()
            self.pipe?.send(self.pending)
            self.pending = .show(nil)
        }
        p.onCommands = { [weak self] cs in self?.take(cs) }
        p.onClosed = { [weak self] in self?.disconnected() }
        pipe = p
        p.start()
        p.send(.hello(protocolVersion: SettingsWire.protocolVersion, build: buildID))
        // A child that ended before its process source was armed never fires it.
        reap(pid)
    }

    /// `tries` > 0 from the exit event: the child may not be reapable yet, so it is tried again shortly.
    private func reap(_ pid: pid_t, tries: Int = 0) {
        guard pid == child, pid != 0 else { return }
        var st: Int32 = 0
        guard waitpid(pid, &st, WNOHANG) == pid else {
            if tries > 0 {
                DispatchQueue.main.asyncAfter(deadline: .now() + Self.reapRetry) { [weak self] in
                    MainActor.assumeIsolated { self?.reap(pid, tries: tries - 1) }
                }
            }
            return
        }
        child = 0
        exitSource?.cancel()
        exitSource = nil
        // §1.1: an abnormal end leaves one fixed line. Exit 0 is the window closing; SIGTERM and SIGKILL are ours.
        let sig = st & 0x7f, code = (st >> 8) & 0xff
        if sig == 0 ? code != 0 : (sig != SIGTERM && sig != SIGKILL) {
            Self.log.error("the settings program ended abnormally")
        }
        pipe?.reaped = true
        pipe?.drainAndClose()  // a change made just before the window closed is still in the pipe
        pipe = nil
        runAfterClose()
    }

    private func disconnected() {
        if pipe?.rejected == true { Self.log.error("the settings program sent a value that does not decode") }
        closeImportPanel()
        host.disconnected()
        last = [:]
        // The pipe sent SIGTERM (or, after a mismatched hello, left the child its line): a child still here after the grace is
        // killed, so the one slot frees. The reap clears `child`, which ends this.
        let pid = child
        guard pid != 0 else { return }
        let grace = pipe?.terminateOnClose == false ? Self.mismatchGrace : Self.killGrace
        DispatchQueue.main.asyncAfter(deadline: .now() + grace) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.child == pid else { return }
                kill(pid, SIGKILL)
                // The exit event may have fired and run out of retries, or never fired: reap here too, or `child` stays set and
                // 善解設定… does nothing until the input method restarts.
                self.reap(pid, tries: Self.reapTries)
            }
        }
    }

    #if SHANJIE_RELEASE_BUILD
    private static func isOwnHelper(_ app: URL) -> Bool {
        var code: SecStaticCode?
        var req: SecRequirement?
        guard SecStaticCodeCreateWithPath(app as CFURL, [], &code) == errSecSuccess, let code,
              SecRequirementCreateWithString(requirementText as CFString, [], &req) == errSecSuccess, let req
        else { return false }
        let flags = SecCSFlags(rawValue: kSecCSStrictValidate | kSecCSCheckAllArchitectures | kSecCSCheckNestedCode)
        return SecStaticCodeCheckValidity(code, flags, req) == errSecSuccess
    }
    #endif

    // MARK: commands

    /// One read's commands. Stops as soon as the connection closes (a command may close it): nothing of a closed connection is
    /// applied.
    private func take(_ commands: [SettingsCommand]) {
        for c in commands {
            guard pipe?.isOpen == true else { return }
            switch c {
            case .refreshExternal, .checkNow:
                if throttled(c, Self.debounce) { continue }
                host.apply(c)
            case .set(.shuangpinScheme), .diagPreview, .install, .openNotificationSettings, .clearLearning, .importShuangpin,
                 .resetShuangpinScheme:
                if throttled(c, Self.heavyInterval) { continue }
                host.apply(c)
            // Not dropped here, however close together: the window waits for the answer to each command about the user's words
            // (`listUserWords`, `removeUserWord`, `discardUnreadable`, `clearUserWords`), and sends the next one only after it.
            default: host.apply(c)
            }
        }
    }

    /// True when the same kind of command came less than `interval` ago (then it is dropped); records the time otherwise.
    private func throttled(_ c: SettingsCommand, _ interval: TimeInterval) -> Bool {
        let key: String
        switch c {
        case .set: key = "shuangpinScheme"
        default: key = "\(c)"
        }
        let now = ProcessInfo.processInfo.systemUptime
        if let t = last[key], now - t < interval { return true }
        last[key] = now
        return false
    }

    // MARK: 匯入自訂方案…

    /// The input method's own panel (SETTINGS-PROC-1 §1.3): not a sheet (the window is another process's), one level above the window,
    /// non-modal so other apps keep working; while it is up the window's controls are locked through the snapshot's `importBusy`.
    private func openImportPanel() {
        // Not from a drained command: the child that asked has ended, and activating this process for a panel nobody will see
        // could leave the foreground app behind.
        guard importPanel == nil, let p = pipe, p.isOpen, !p.draining else { return }
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false
        panel.canChooseFiles = true
        panel.canCreateDirectories = false
        panel.treatsFilePackagesAsDirectories = false
        panel.resolvesAliases = true
        panel.prompt = MenuText.shuangpinImportPrompt
        panel.level = NSWindow.Level(rawValue: NSWindow.Level.floating.rawValue + 1)
        importPanel = panel
        host.setImportPanelOpen(true)
        // That snapshot may have met the child gone (EPIPE): the cleanup then already took the panel; open nothing.
        guard importPanel === panel, pipe?.isOpen == true else { return }
        if let front = NSWorkspace.shared.frontmostApplication, front != NSRunningApplication.current { previous = front }
        NSApp.activate()
        panel.begin { [weak self] response in
            MainActor.assumeIsolated {
                guard let self, self.importPanel === panel else { return }
                self.importPanel = nil
                self.host.setImportPanelOpen(false)
                self.restorePrevious()
                // Nothing of a closed connection is applied, and the snapshot above may have closed it.
                guard response == .OK, let url = panel.url, self.pipe?.isOpen == true else { return }
                self.host.importShuangpinCustom(from: url)
            }
        }
    }

    private func closeImportPanel() {
        guard let panel = importPanel else { return }
        importPanel = nil
        panel.cancel(nil)
        host.setImportPanelOpen(false)
        restorePrevious()
    }

    /// The panel activated this windowless process: hand the foreground back, or typing would go nowhere after the window closes.
    private func restorePrevious() {
        if NSApp.isActive { previous?.activate() }
        previous = nil
    }
}
