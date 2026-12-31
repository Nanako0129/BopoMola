import Foundation

/// What VoiceOver is told about the selected candidate (docs/spec/macos-shell.md §8.8): the text, and whether there is anything to say.
/// Pure; `SelectionAnnouncements` does the waiting and the posting.
public struct SelectionAnnouncer {
    /// How long a selection stays before it is announced. Measured in a macOS virtual machine: an announcement posted right at the key was cut
    /// off about 50 ms later by what VoiceOver itself says about the insertion point; posted 80-150 ms after the key it came after that
    /// and was not cut off.
    public static let delay: TimeInterval = 0.15

    /// One announcement. Two are the same when the same place in the whole list shows the same candidate, name and label.
    public struct Announcement: Equatable {
        let index: Int
        let key: String
        let candidate: String
        let note: String?
        public var text: String { [key, candidate, note].compactMap { $0 }.joined(separator: " ") }
    }

    private var last: Announcement?

    public init() {}

    /// Whether the panel shows an open candidate window: not the prediction row that is not entered (no selection) and not a hint.
    /// Only then is it announced, and only then is the panel in the accessibility tree at all.
    public static func isActive(selected: Int, hint: Bool) -> Bool { selected >= 0 && !hint }

    /// What to say for this output, `nil` for nothing. The arguments are the panel's (`CandidatePanel.show`). Asking does not count as
    /// saying: `announced` does, so an announcement that was cancelled before it was posted is still owed.
    /// An output that must not be spoken also forgets the last announcement: entering the prediction row again is a new opening.
    public mutating func announcement(candidates: [String], notes: [String?], selected: Int, columns: Int, first: Int, keys: Int,
                                      hint: Bool, voiceOverEnabled: Bool, secureInput: Bool) -> Announcement? {
        guard Self.isActive(selected: selected, hint: hint), candidates.indices.contains(selected), voiceOverEnabled, !secureInput else {
            last = nil
            return nil
        }
        let note = notes.indices.contains(selected) ? notes[selected] : nil
        let named = note?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
        // The label the cell draws: in the grid it counts from the start of the row (`CandidateCells.update`).
        let slot = columns > 0 ? selected % columns : selected
        let next = Announcement(index: first + selected, key: CellMetrics.label(slot, keys: keys), candidate: candidates[selected],
                                note: named ? note : nil)
        return next == last ? nil : next
    }

    /// `announcement` was posted.
    public mutating func announced(_ announcement: Announcement) { last = announcement }

    /// The panel is hidden: the same candidate is announced again when it is next shown.
    public mutating func reset() { last = nil }
}

/// Posts the selected candidate `SelectionAnnouncer.delay` after the output that selected it, unless something newer came first.
/// The clock, the system's state and the posting are passed in, so the tests run every order of events without waiting.
/// The text is only handed to `post`; it is not logged or kept beyond the last announcement.
@MainActor
public final class SelectionAnnouncements {
    public typealias Cancel = () -> Void
    /// Runs the action after the time, on the main thread; returns how to cancel it.
    public typealias Schedule = @MainActor (TimeInterval, @escaping @MainActor () -> Void) -> Cancel

    private var announcer = SelectionAnnouncer()
    private var cancelPending: Cancel?
    /// Numbers every show and hide: a timer acts only while its number is the current one, even if it ran in spite of the cancel.
    private var generation = 0
    private let isVoiceOverEnabled: () -> Bool
    private let isSecureInput: () -> Bool
    private let isVisible: () -> Bool
    private let schedule: Schedule
    private let post: (String) -> Void

    public init(isVoiceOverEnabled: @escaping () -> Bool, isSecureInput: @escaping () -> Bool, isVisible: @escaping () -> Bool,
                schedule: @escaping Schedule = SelectionAnnouncements.mainQueue, post: @escaping (String) -> Void) {
        self.isVoiceOverEnabled = isVoiceOverEnabled
        self.isSecureInput = isSecureInput
        self.isVisible = isVisible
        self.schedule = schedule
        self.post = post
    }

    /// The panel drew this output (candidates or a hint). Whatever was waiting is dropped; an output that repeats the waiting one waits anew.
    public func shown(candidates: [String], notes: [String?], selected: Int, columns: Int, first: Int, keys: Int, hint: Bool) {
        cancel()
        // The system is asked only for an open candidate window; the prediction row is redrawn while typing.
        let voiceOver = SelectionAnnouncer.isActive(selected: selected, hint: hint) && isVoiceOverEnabled()
        guard let next = announcer.announcement(candidates: candidates, notes: notes, selected: selected, columns: columns, first: first,
                                                keys: keys, hint: hint, voiceOverEnabled: voiceOver,
                                                secureInput: !voiceOver || isSecureInput()) else { return }
        let mine = generation
        cancelPending = schedule(SelectionAnnouncer.delay) { [weak self] in self?.fire(next, generation: mine) }
    }

    /// The panel is hidden.
    public func hidden() {
        cancel()
        announcer.reset()
    }

    private func cancel() {
        generation += 1
        cancelPending?()
        cancelPending = nil
    }

    /// Everything that can change in the delay is asked again: a password field may have the focus by now.
    private func fire(_ announcement: SelectionAnnouncer.Announcement, generation mine: Int) {
        guard mine == generation else { return }
        cancelPending = nil
        guard isVisible(), isVoiceOverEnabled(), !isSecureInput() else { return }
        announcer.announced(announcement)
        post(announcement.text)
    }

    /// The app's clock.
    public static func mainQueue(_ delay: TimeInterval, _ action: @escaping @MainActor () -> Void) -> Cancel {
        let work = DispatchWorkItem { MainActor.assumeIsolated { action() } }
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
        return { work.cancel() }
    }
}
