import AppKit

/// docs/spec/macos-shell.md §2.1: tells the shell that the user is about to be away: the Mac goes to sleep, its screens go off, or another user's
/// session takes the screen. Locking has no documented notification: where it was tried, the system took the input method out of the text field first,
/// which ends the composition.
@MainActor
final class PauseObserver {
    static let names = [NSWorkspace.willSleepNotification, NSWorkspace.screensDidSleepNotification, NSWorkspace.sessionDidResignActiveNotification]
    private let center: NotificationCenter
    private var tokens: [NSObjectProtocol] = []

    /// `center` is `NSWorkspace.shared.notificationCenter` unless a test gives the shell one of its own.
    init(center: NotificationCenter, onPause: @escaping @MainActor @Sendable () -> Void) {
        self.center = center
        // No queue: the block runs inside the post. The system waits for the observers of willSleep before it sleeps, not for work they put off.
        tokens = Self.names.map { name in
            center.addObserver(forName: name, object: nil, queue: nil) { _ in
                // AppKit posts these on the main thread. Should it ever not, late is better than a trap.
                if Thread.isMainThread { MainActor.assumeIsolated { onPause() } } else { DispatchQueue.main.async { onPause() } }
            }
        }
    }

    isolated deinit { tokens.forEach { center.removeObserver($0) } }
}
