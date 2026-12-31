import Foundation

/// Fixed strings of the 關於 page and the update menu item.
public enum UpdateText {
    public static let upToDate = "已是最新"
    public static func available(_ v: String) -> String { "有新版本 \(v)" }
    public static let failed = "檢查失敗"
    public static let checking = "檢查中…"
    public static func install(_ v: String) -> String { "更新到 \(v)" }
    public static func menu(_ v: String) -> String { "有新版本 \(v)，按此更新…" }
    /// The system notification (docs/spec/install-and-update.md §3.8).
    public static func notificationTitle(_ v: String) -> String { "善解有新版本 \(v)" }
    public static let notificationBody = "按這裡更新；也可以從輸入選單更新。"
    public static let notificationActionUpdateNow = "立即更新"
    public static let notificationActionLater = "稍後"
    /// The 關於 page.
    public static let autoCheckNote = "開著時依下方檢查頻率到 GitHub 讀取有沒有新版本；有新版本時，關於頁與輸入選單會顯示，按下才更新。"
    public static let checkIntervalTitle = "檢查頻率"
    public static func checkIntervalLabel(_ interval: UpdateCheckInterval) -> String {
        switch interval {
        case .hourly: "每小時"
        case .sixHours: "每 6 小時"
        case .daily: "每天"
        case .threeDays: "每 3 天"
        case .weekly: "每週"
        case .monthly: "每月"
        }
    }
    public static let notifyToggle = "有新版本時通知我"
    public static let notifyNote = "同一版本每天最多提醒一次，直到更新。第一次會由系統詢問是否允許通知。"
    public static let permissionOff = "系統設定裡關閉了善解的通知"
    public static let openNotificationSettings = "打開通知設定"

    /// The 關於 page's note on where this copy is installed and what updating it asks (docs/spec/install-and-update.md §3.4, §3.6;
    /// the user-folder note's last sentence points to the installer's 「這台 Mac」, added with U2, docs/spec/install-and-update.md §3.4).
    /// Only the folder above the bundle decides: the system's Input Methods folder, or anything else (the user's).
    public static let locationSystem = "善解裝給這台 Mac 的所有帳號。按更新後，善解更新會先下載並驗證，再跳出系統的密碼框，請你輸入密碼來允許更新；框裡有一行說明固定是英文：「善解更新 wants permission to update 善解輸入法.」。善解只會在你按下這裡的「更新」之後才要密碼。不是管理員的帳號，請管理員更新。"
    public static let locationUser = "善解只裝在你的帳號，更新不需要密碼。有程式開著安全輸入時，系統會暫時停用善解；要改裝給整台 Mac，請重新下載安裝程式並選「這台 Mac」。"

    public static func location(bundleURL: URL) -> String {
        bundleURL.deletingLastPathComponent().path == "/Library/Input Methods" ? locationSystem : locationUser
    }

    public static func result(_ r: UpdateResult?, available: String?) -> String? {
        switch r {
        case .upToDate?: upToDate
        case .available?: available.map(Self.available) ?? upToDate
        case .failed?: failed
        case nil: nil
        }
    }
}
