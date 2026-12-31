import Combine
import Foundation
import ShanjieSettingsKit

/// The result of the last update check (docs/spec/install-and-update.md §3.4–§3.6), shown on the 關於 page.

/// The system's notification permission for this app as last read (`UNUserNotificationCenter.getNotificationSettings`, in the
/// app target's `UpdateNotifier`), shown on the 關於 page (docs/spec/install-and-update.md §3.8).
public enum NotifyPermission: Equatable, Sendable {
    /// Never asked: the first notification asks.
    case notDetermined
    case allowed
    /// Denied by the user, or by the system after an unanswered prompt whose process ended; never asked again.
    case denied
}

/// Where the update settings and the last check live (docs/spec/install-and-update.md §2.2, §3.7, §7.2–§7.4): the app's UserDefaults domain in the input method
/// (`DefaultsUpdateStore` in the app target), memory in the tests.
@MainActor
public protocol UpdateStore: AnyObject {
    /// 自動檢查更新, key `updateAutoCheck`; absent means on.
    var autoCheck: Bool? { get set }
    /// 檢查頻率 (seconds), key `updateCheckInterval`; absent or unknown means `.daily` (`86_400`).
    var checkInterval: Int? { get set }
    /// When the last check started, key `updateLastCheck`.
    var lastCheck: Date? { get set }
    /// The last result, key `updateStatus`: `by` (the version that checked), `result` (an `UpdateResult`), `available` (the
    /// newer version, when known).
    var status: [String: String]? { get set }
    /// 有新版本時通知我, key `updateNotify`; absent means on (docs/spec/install-and-update.md §3.8).
    var notify: Bool? { get set }
    /// Last version for which a system notification was actually posted, key `updateLastNotifiedVersion`.
    var lastNotifiedVersion: String? { get set }
    /// When the last system notification was actually posted, key `updateLastNotifiedAt`.
    var lastNotifiedAt: Date? { get set }
}

@MainActor
public final class MemoryUpdateStore: UpdateStore {
    public var autoCheck: Bool?
    public var checkInterval: Int?
    public var notify: Bool?
    public var lastCheck: Date?
    public var status: [String: String]?
    public var lastNotifiedVersion: String?
    public var lastNotifiedAt: Date?
    public init() {}
}

/// How a request to start Sparkle's information-only check went (answered by the app's `Updater`).
public enum ProbeStart: Sendable {
    /// The check runs and will report back through `Updates.finished`.
    case started
    /// A Sparkle session is already running (Sparkle would ignore the call and never report back): no check starts; `install`
    /// opens 善解更新 directly instead.
    case busy
    /// The updater is not running (it did not start, or this build does not start it): the check fails.
    case unavailable
}

/// The update state shared by the 關於 page and the input menu (docs/spec/install-and-update.md §3.4–§3.6, §2.2, §3.7, §7.2–§7.4). Sparkle stays in the app target
/// (`Updater`), which sets `probe` and `launchHelper` and reports each finished check through `finished`; the decisions (when
/// the background check runs, when 善解更新 may open, what the page and the menu show) are here, so the tests
/// reach them without Sparkle or the network.
@MainActor
public final class Updates: ObservableObject {
    /// Default background check interval: daily (docs/spec/install-and-update.md §3.4–§3.6).
    public nonisolated static let interval: TimeInterval = UpdateCheckInterval.default.seconds
    /// Per-version notification anti-spam cooldown: 24 hours (`S8-SEC-08`).
    public nonisolated static let notifyCooldown: TimeInterval = 24 * 60 * 60

    /// The Info.plist key scripts/build-app.sh writes: `release` for the release workflow's build, `test` for an update test
    /// build, `local` for every other build. Only `release` and `test` start the updater, so a copy built and installed
    /// locally never reads the production feed.
    public nonisolated static let buildKey = "ShanjieUpdateBuild"

    /// The updater starts only when the process runs from an app bundle (never in `swift test` or a bare executable, which
    /// have no Info.plist with the feed and the key) built as a release or an update test build (`buildKey`).
    public nonisolated static func runsUpdater(bundleURL: URL, build: String?) -> Bool {
        bundleURL.pathExtension == "app" && (build == "release" || build == "test")
    }

    /// `CFBundleShortVersionString`; `0.0.0` (a dispatched dry run, a local build without a tag) and a missing value read 開發版.
    public nonisolated static func versionText(_ version: String?) -> String {
        guard let version, !version.isEmpty, version != "0.0.0" else { return "開發版" }
        return version
    }

    /// The background check's decision: only with 自動檢查更新 on, and only when no check started within `interval`. A last check
    /// in the future (the clock was set back) does not hold checks off until the clock catches up. Written as "not within the
    /// interval" so that a time that is not a number, which compares false with everything, checks too instead of never.
    public nonisolated static func shouldCheck(
        enabled: Bool,
        interval: UpdateCheckInterval = .default,
        lastCheck: Date?,
        now: Date
    ) -> Bool {
        guard enabled else { return false }
        guard let lastCheck else { return true }
        let elapsed = now.timeIntervalSince(lastCheck)
        return !(elapsed >= 0 && elapsed < interval.seconds)
    }

    /// Whether a stored newer version can be one: 1 to 32 ASCII letters, digits, `.`, `-` and `+`, starting with a digit. Releases are
    /// `MAJOR.MINOR.PATCH`; the rest leaves room for a suffix. It is shown in the menu and the window and travels in one line to the window.
    nonisolated static func isVersion(_ s: String) -> Bool {
        func digit(_ b: UInt8) -> Bool { (UInt8(ascii: "0")...UInt8(ascii: "9")).contains(b) }
        guard (1...32).contains(s.utf8.count), let first = s.utf8.first, digit(first) else { return false }
        return s.utf8.allSatisfy { b in
            digit(b) || (UInt8(ascii: "a")...UInt8(ascii: "z")).contains(b | 0x20) || b == UInt8(ascii: ".") || b == UInt8(ascii: "-") || b == UInt8(ascii: "+")
        }
    }

    /// Whether a finished check posts the system notification (docs/spec/install-and-update.md §3.8, `S8-SEC-08`): both switches
    /// on, the check was the background one (立即檢查 and 更新到 X are pressed by someone looking at the page), it found a valid
    /// newer version, and we have not already notified for the same version within the past 24 hours. A future or non-finite
    /// `lastNotifiedAt` timestamp never blocks notifications.
    public nonisolated static func shouldNotify(
        enabled: Bool,
        autoCheck: Bool,
        background: Bool,
        result: UpdateResult?,
        version: String,
        lastNotifiedVersion: String?,
        lastNotifiedAt: Date?,
        now: Date
    ) -> Bool {
        guard enabled, autoCheck, background, result == .available, isVersion(version) else { return false }
        guard let lastNotifiedVersion, lastNotifiedVersion == version,
              let lastNotifiedAt, lastNotifiedAt.timeIntervalSinceReferenceDate.isFinite,
              now.timeIntervalSinceReferenceDate.isFinite
        else { return true }
        let elapsed = now.timeIntervalSince(lastNotifiedAt)
        return !(elapsed >= 0 && elapsed < notifyCooldown)
    }

    /// The 關於 page's notification line: only when a notification would be posted but the system has them off.
    public nonisolated static func showsPermissionLine(enabled: Bool, autoCheck: Bool, permission: NotifyPermission) -> Bool {
        enabled && autoCheck && permission == .denied
    }

    public let version: String
    @Published public private(set) var autoCheck: Bool
    @Published public private(set) var checkInterval: UpdateCheckInterval
    @Published public private(set) var lastCheck: Date?
    @Published public private(set) var result: UpdateResult?
    /// The newer version Sparkle found, `nil` when none is known. The 更新到 X button and the menu item exist only while set.
    @Published public private(set) var available: String?
    /// A check started and has not reported back yet. The 立即檢查 and 更新到 X buttons and the menu item are disabled meanwhile.
    @Published public private(set) var checking = false
    /// 有新版本時通知我 (docs/spec/install-and-update.md §3.8).
    @Published public private(set) var notifyEnabled: Bool
    /// The system's permission as `UpdateNotifier` last read it.
    @Published public var notifyPermission: NotifyPermission = .notDetermined
    /// Last version and timestamp for which a system notification was actually posted (`S8-SEC-08`).
    public private(set) var lastNotifiedVersion: String?
    public private(set) var lastNotifiedAt: Date?

    /// Starts Sparkle's information-only check (no window).
    public var probe: () -> ProbeStart = { .unavailable }
    /// Closes the settings window (the settings program, SETTINGS-PROC-1: `SettingsLauncher.close`), then runs the continuation once
    /// the program ended or after a short grace, never blocking. The window floats above ordinary app windows (`.floating`) and
    /// covered 善解更新's dialog in a VM run, so it goes before the helper opens.
    public var closeSettings: (@escaping @MainActor () -> Void) -> Void = { $0() }
    /// Opens 善解更新.app, where the download, the notes, the install and the relaunch happen (docs/spec/install-and-update.md §4).
    /// A second open while it runs only activates it (LaunchServices).
    public var launchHelper: () -> Void = {}
    /// Posts the system notification for this newer version (`UpdateNotifier`, which asks for permission the first time).
    /// `posted` is invoked ONLY when the notification is actually handed off to Notification Center without error (`S8-SEC-08`).
    public var notify: (_ version: String, _ posted: @escaping @MainActor () -> Void) -> Void = { _, _ in }
    /// Reads the system's notification permission again into `notifyPermission` (the 關於 page calls it each time it shows).
    public var refreshPermission: () -> Void = {}
    /// Removes the update notification left in Notification Center (a check found this version up to date).
    public var clearNotification: () -> Void = {}
    /// Opens System Settings at the notification settings (the 打開通知設定 button); the settings window closes first.
    public var openNotificationSettings: () -> Void = {}

    private let store: UpdateStore
    /// `install` started the running check: open 善解更新 if it finds a newer version.
    private var installAfterCheck = false
    /// The running check is the background one (`tick`), not 立即檢查 or 更新到 X; read and cleared by `finished`.
    private var backgroundCheck = false
    /// The timestamp recorded when the running check started; used by `finished` when callers omit an explicit `now`.
    private var checkStartedAt: Date?

    public init(store: UpdateStore, version: String) {
        self.store = store
        self.version = version
        autoCheck = store.autoCheck ?? true
        checkInterval = UpdateCheckInterval(stored: store.checkInterval)
        notifyEnabled = store.notify ?? true
        // A damaged preference: a time that is not finite is no time (JSON cannot carry it to the window either).
        lastCheck = store.lastCheck.flatMap { $0.timeIntervalSinceReferenceDate.isFinite ? $0 : nil }
        // S8-SEC-09: validate both stored version and finite timestamp; damaged values are treated as absent.
        if let v = store.lastNotifiedVersion, Self.isVersion(v),
           let at = store.lastNotifiedAt, at.timeIntervalSinceReferenceDate.isFinite {
            lastNotifiedVersion = v
            lastNotifiedAt = at
        }
        // A result recorded by another version (the user updated, or installed another way) says nothing about this one.
        if let s = store.status, s["by"] == version, let r = s["result"].flatMap(UpdateResult.init(rawValue:)) {
            available = s["available"].flatMap { Self.isVersion($0) ? $0 : nil }
            // A newer version without its number (a damaged preference) says nothing: the page would call this one up to date.
            if r == .available, available == nil {
                store.status = nil
            } else {
                result = r
            }
        } else {
            store.status = nil
        }
    }

    public var versionText: String { Self.versionText(version) }

    public func setAutoCheck(_ on: Bool) {
        autoCheck = on
        store.autoCheck = on
    }

    public func setCheckInterval(_ interval: UpdateCheckInterval) {
        checkInterval = interval
        store.checkInterval = interval.rawValue
    }

    public func setNotify(_ on: Bool) {
        notifyEnabled = on
        store.notify = on
    }

    /// The 關於 page shows 「系統設定裡關閉了善解的通知」 and 打開通知設定.
    public var showsPermissionLine: Bool {
        Self.showsPermissionLine(enabled: notifyEnabled, autoCheck: autoCheck, permission: notifyPermission)
    }

    /// The background check, called by the app's timer: checks only when `shouldCheck` says so; never records a failure.
    public func tick(now: Date = Date()) {
        guard Self.shouldCheck(enabled: autoCheck, interval: checkInterval, lastCheck: lastCheck, now: now) else { return }
        _ = begin(now, background: true)
    }

    /// 立即檢查: always connects, whatever 自動檢查更新 says (docs/spec/install-and-update.md §3.4–§3.6). Ignored while a check runs; an updater that is
    /// not running reads 檢查失敗 with the date.
    public func checkNow(now: Date = Date()) {
        if begin(now) == .unavailable { failNow(now) }
    }

    /// 更新到 X and the menu item: a silent check first, and 善解更新 only if it confirms a newer version (`finished`).
    /// Otherwise the state says 已是最新 or 檢查失敗 and no window opens. While a Sparkle session of the input method runs (its
    /// own probe), the press opens 善解更新 directly, which checks again by itself.
    public func install(now: Date = Date()) {
        // Our own silent check runs and decides: remember the press (a notification click cannot be disabled like the menu item and
        // the button), so 善解更新 opens if that check finds a newer version.
        guard !checking else { installAfterCheck = true; return }
        switch begin(now) {
        case .started: installAfterCheck = true
        case .busy: openHelper()
        case .unavailable: failNow(now)
        }
    }

    /// The start time is recorded only when a check really started, and counts for the interval limit whatever its result.
    private func begin(_ now: Date, background: Bool = false) -> ProbeStart {
        guard !checking else { return .busy }
        let s = probe()
        if s == .started {
            checking = true
            backgroundCheck = background
            let finiteNow = now.timeIntervalSinceReferenceDate.isFinite ? now : nil
            checkStartedAt = finiteNow
            if let finiteNow {
                lastCheck = finiteNow
                store.lastCheck = finiteNow
            }
        }
        return s
    }

    private func failNow(_ now: Date) {
        if now.timeIntervalSinceReferenceDate.isFinite {
            lastCheck = now
            store.lastCheck = now
        }
        finished(.failed, now: now)
    }

    /// A check ended. A version already known stays known when a check fails or when a finished cycle reports a newer version
    /// without saying which; `nil` only ends the check.
    public func finished(_ r: UpdateResult?, version newer: String? = nil, now: Date? = nil) {
        checking = false
        let wantsInstall = installAfterCheck
        installAfterCheck = false
        let background = backgroundCheck
        backgroundCheck = false
        let startedAt = checkStartedAt
        checkStartedAt = nil
        guard let r else { return }
        let at: Date
        if let now, now.timeIntervalSinceReferenceDate.isFinite {
            at = now
        } else if let startedAt {
            at = startedAt
        } else {
            at = Date()
        }
        switch r {
        case .available:
            if let newer, Self.isVersion(newer) { available = newer }
            if available == nil {
                result = nil
                store.status = nil
                return
            }
            result = .available
        case .upToDate:
            result = .upToDate
            available = nil
            clearLastNotified()
            clearNotification()   // a notification left from before the update would open nothing when clicked
        case .failed:
            result = .failed
        }
        var s = ["by": version, "result": r.rawValue]
        if let available { s["available"] = available }
        store.status = s
        if wantsInstall, r == .available, available != nil { openHelper() }
        // A click during this background check already opened 善解更新: no second notification replacing the one just clicked.
        if !wantsInstall, let available,
           Self.shouldNotify(
               enabled: notifyEnabled,
               autoCheck: autoCheck,
               background: background,
               result: r,
               version: available,
               lastNotifiedVersion: lastNotifiedVersion,
               lastNotifiedAt: lastNotifiedAt,
               now: at
           ) {
            notify(available) { [weak self] in
                self?.recordNotified(version: available, at: at)
            }
        }
    }

    private func recordNotified(version: String, at: Date) {
        guard Self.isVersion(version), at.timeIntervalSinceReferenceDate.isFinite else { return }
        guard result != .upToDate, available == version else { return }
        lastNotifiedVersion = version
        lastNotifiedAt = at
        store.lastNotifiedVersion = version
        store.lastNotifiedAt = at
    }

    private func clearLastNotified() {
        lastNotifiedVersion = nil
        lastNotifiedAt = nil
        store.lastNotifiedVersion = nil
        store.lastNotifiedAt = nil
    }

    /// 更新到 X once a silent check confirmed a newer version, or a press while a Sparkle session runs: the settings window
    /// first, then the helper, in that order (docs/spec/install-and-update.md §3.4).
    private func openHelper() {
        closeSettings { [weak self] in self?.launchHelper() }
    }
}

