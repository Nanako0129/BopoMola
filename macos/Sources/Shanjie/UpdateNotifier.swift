import AppKit
import os
import ShanjieKit
import UserNotifications

/// The system notification for a newer version (docs/spec/install-and-update.md §3.8): the native notification center, posted by
/// this process when its background check finds a newer version (`Updates.notify`, decided by `Updates.shouldNotify`). The
/// permission is asked the first time there is something to notify and never again after it was refused; a click starts the
/// same update flow as the input menu item (`Updates.install`). The decisions are `Updates`'s; this class only talks to the
/// notification center.
@MainActor
final class UpdateNotifier: NSObject, UNUserNotificationCenterDelegate {
    private static let log = Logger(subsystem: "com.nyanako.inputmethod.shanjie", category: "notify")
    /// One identifier: each notification replaces the previous one, so Notification Center keeps a single entry.
    nonisolated static let identifier = "update-available"
    /// Category carrying the foreground 立即更新 and dismiss 稍後 action buttons.
    nonisolated static let categoryIdentifier = "update-available"
    /// Action identifier for 立即更新 (same update flow as clicking the notification body).
    nonisolated static let updateNowActionIdentifier = "update-now"
    /// Action identifier for 稍後 (no-op dismiss).
    nonisolated static let laterActionIdentifier = "later"

    private let updates: Updates
    private let center = UNUserNotificationCenter.current()

    /// Sets itself as the center's delegate at once: `runServer` builds it before `app.run()`, so a click that started this
    /// process (it was not running) still reaches `didReceive`.
    init(updates: Updates) {
        self.updates = updates
        super.init()
        center.delegate = self
        let updateNow = UNNotificationAction(
            identifier: Self.updateNowActionIdentifier,
            title: UpdateText.notificationActionUpdateNow,
            options: [.foreground]
        )
        let later = UNNotificationAction(
            identifier: Self.laterActionIdentifier,
            title: UpdateText.notificationActionLater,
            options: []
        )
        let category = UNNotificationCategory(
            identifier: Self.categoryIdentifier,
            actions: [updateNow, later],
            intentIdentifiers: [],
            options: []
        )
        center.setNotificationCategories([category])
        updates.notify = { [weak self] version, posted in self?.post(version, posted: posted) }
        updates.refreshPermission = { [weak self] in self?.refreshPermission() }
        updates.openNotificationSettings = { [weak self] in self?.openSettings() }
        updates.clearNotification = { [weak self] in
            self?.center.removeDeliveredNotifications(withIdentifiers: [Self.identifier])
        }
        refreshPermission()
    }

    /// Not yet decided: ask, and post only if allowed. Allowed: post. Denied or anything else: nothing, not even a log of the
    /// version (the input menu item stays). `posted` runs only after Notification Center accepts the request (`S8-SEC-08`).
    private func post(_ version: String, posted: @escaping @MainActor () -> Void) {
        center.getNotificationSettings { settings in
            let status = settings.authorizationStatus
            DispatchQueue.main.async {
                MainActor.assumeIsolated { self.post(version, status: status, posted: posted) }
            }
        }
    }

    private func post(_ version: String, status: UNAuthorizationStatus, posted: @escaping @MainActor () -> Void) {
        switch status {
        case .notDetermined:
            center.requestAuthorization(options: [.alert, .sound]) { granted, _ in
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        if granted { self.add(version, posted: posted) }
                        self.refreshPermission()
                    }
                }
            }
        case .authorized, .provisional, .ephemeral:
            add(version, posted: posted)
        default:
            break
        }
    }

    private func add(_ version: String, posted: @escaping @MainActor () -> Void) {
        let content = UNMutableNotificationContent()
        content.title = UpdateText.notificationTitle(version)
        content.body = UpdateText.notificationBody
        content.sound = .default
        content.categoryIdentifier = Self.categoryIdentifier
        let log = Self.log
        center.add(UNNotificationRequest(identifier: Self.identifier, content: content, trigger: nil)) { error in
            if error != nil {
                log.error("posting the update notification failed")
            } else {
                DispatchQueue.main.async {
                    MainActor.assumeIsolated { posted() }
                }
            }
        }
    }

    /// Denied, or allowed with both banners and Notification Center turned off in System Settings, reads `.denied` (nothing
    /// would show); the 關於 page then offers 打開通知設定.
    private func refreshPermission() {
        center.getNotificationSettings { settings in
            let p: NotifyPermission
            switch settings.authorizationStatus {
            case .notDetermined: p = .notDetermined
            case .authorized, .provisional, .ephemeral:
                p = settings.alertSetting == .disabled && settings.notificationCenterSetting == .disabled ? .denied : .allowed
            default: p = .denied
            }
            DispatchQueue.main.async {
                MainActor.assumeIsolated { self.updates.notifyPermission = p }
            }
        }
    }

    /// System Settings at this app's notification settings. The settings window floats above other windows, so it closes first,
    /// as before 善解更新 opens (docs/spec/install-and-update.md §3.6).
    private func openSettings() {
        updates.closeSettings {
            let id = Bundle.main.bundleIdentifier ?? ""
            let pane = "x-apple.systempreferences:com.apple.Notifications-Settings.extension"
            guard let url = URL(string: id.isEmpty ? pane : "\(pane)?id=\(id)") else { return }
            if !NSWorkspace.shared.open(url) { Self.log.error("opening the notification settings failed") }
        }
    }

    /// The input method has no foreground; the banner, list entry and default alert sound present as for any app.
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification,
                                            withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        completionHandler([.banner, .list, .sound])
    }

    /// A click on the update notification or its 立即更新 button: the same as the input menu item 有新版本 X，按此更新… (a silent
    /// check, then 善解更新). Restricted strictly to default click and `update-now`; every other action (including 稍後) is ignored (`S8-SEC-09`).
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
                                            withCompletionHandler completionHandler: @escaping () -> Void) {
        let action = response.actionIdentifier
        let isUpdate = response.notification.request.identifier == Self.identifier
            && (action == UNNotificationDefaultActionIdentifier || action == Self.updateNowActionIdentifier)
        DispatchQueue.main.async {
            MainActor.assumeIsolated {
                if isUpdate { self.updates.install() }
                completionHandler()
            }
        }
    }
}
