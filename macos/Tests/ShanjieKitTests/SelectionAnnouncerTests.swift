import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// docs/spec/macos-shell.md §8.8: what VoiceOver is told about the selected candidate, when, and when the cells are hidden from it.
@MainActor
final class SelectionAnnouncerTests: XCTestCase {
    private let texts = ["你", "妳", "擬"]

    /// What a fresh announcer says about one output.
    private func said(_ candidates: [String], notes: [String?]? = nil, selected: Int, columns: Int = 0, first: Int = 0, keys: Int = 0,
                      hint: Bool = false, voiceOver: Bool = true, secure: Bool = false) -> String? {
        var a = SelectionAnnouncer()
        return a.announcement(candidates: candidates, notes: notes ?? candidates.map { _ in nil }, selected: selected, columns: columns,
                              first: first, keys: keys, hint: hint, voiceOverEnabled: voiceOver, secureInput: secure)?.text
    }

    // MARK: the text

    func testTheBarSaysTheLabelAndTheCandidate() {
        XCTAssertEqual(said(texts, selected: 0), "1 你")
        XCTAssertEqual(said(texts, selected: 1), "2 妳")
        XCTAssertEqual(said(texts, selected: 0, keys: 1), "A 你")
        XCTAssertEqual(said(texts, selected: 2, keys: 1), "D 擬")
        XCTAssertEqual(said(texts, selected: 1, first: 9), "2 妳", "a later page starts at 1 again")
    }

    func testTheNameFollowsTheCandidate() {
        XCTAssertEqual(said(["，", "、"], notes: ["全形逗號", nil], selected: 0), "1 ， 全形逗號")
        XCTAssertEqual(said(["，", "、"], notes: ["全形逗號", nil], selected: 1), "2 、")
        XCTAssertEqual(said(["，"], notes: [""], selected: 0), "1 ，", "an empty name is no name")
        XCTAssertEqual(said(["，"], notes: [" \n\t"], selected: 0), "1 ，", "nor is one of spaces only")
        XCTAssertEqual(said(["，"], notes: [], selected: 0), "1 ，")
    }

    /// The grid's labels count from the start of the row; what is said is what the selected cell shows.
    func testTheGridSaysTheRowsLabel() {
        let many = (0..<27).map { String(UnicodeScalar(0x4E00 + $0)!) }
        XCTAssertEqual(said(many, selected: 10, columns: 9), "2 " + many[10])
        XCTAssertEqual(said(many, selected: 26, columns: 9, keys: 1), "L " + many[26])
        for keys in [0, 1] {
            for (columns, selected) in [(0, 0), (0, 8), (9, 0), (9, 10), (9, 26)] {
                let shown = columns == 0 ? Array(many.prefix(9)) : many
                let cell = CandidateCells().update(candidates: shown, notes: shown.map { _ in nil }, selected: selected, first: 0,
                                                   columns: columns, keys: keys).cells[selected]
                XCTAssertEqual(said(shown, selected: selected, columns: columns, keys: keys), cell.numberText + " " + cell.text)
            }
        }
    }

    // MARK: what is never said

    func testSuppressed() {
        XCTAssertNil(said(texts, selected: -1), "the prediction row that is not entered")
        XCTAssertNil(said(texts, selected: -1, columns: 9))
        XCTAssertNil(said(texts, selected: 0, hint: true))
        XCTAssertNil(said(texts, selected: 0, secure: true))
        XCTAssertNil(said(texts, selected: 0, voiceOver: false))
        XCTAssertNil(said(texts, selected: 3), "out of bounds")
        XCTAssertNil(said([], selected: 0))
    }

    // MARK: the delay

    /// The panel's surroundings with a clock the test runs by hand.
    @MainActor
    private final class Rig {
        final class Timer {
            let delay: TimeInterval
            let action: @MainActor () -> Void
            var cancelled = false
            init(_ delay: TimeInterval, _ action: @escaping @MainActor () -> Void) { (self.delay, self.action) = (delay, action) }
        }
        var voiceOver = true, secure = false, visible = true
        var timers: [Timer] = []
        var posted: [String] = []
        private(set) lazy var announcements = SelectionAnnouncements(
            isVoiceOverEnabled: { [unowned self] in voiceOver }, isSecureInput: { [unowned self] in secure },
            isVisible: { [unowned self] in visible },
            schedule: { [unowned self] delay, action in
                let timer = Timer(delay, action)
                timers.append(timer)
                return { timer.cancelled = true }
            },
            post: { [unowned self] in posted.append($0) })

        func show(_ candidates: [String] = ["你", "妳", "擬"], selected: Int, first: Int = 0, hint: Bool = false) {
            announcements.shown(candidates: candidates, notes: candidates.map { _ in nil }, selected: selected, columns: 0, first: first,
                                keys: 0, hint: hint)
        }
        /// The delay passes: the timers that were not cancelled run.
        func pass() {
            let due = timers.filter { !$0.cancelled }
            timers = []
            due.forEach { $0.action() }
        }
        /// Every timer runs, the cancelled ones too, as if each cancel had come too late.
        func passIgnoringCancel() {
            let due = timers
            timers = []
            due.forEach { $0.action() }
        }
    }

    func testPostsAfterTheDelayAndNotBefore() {
        let rig = Rig()
        rig.show(selected: 0)
        XCTAssertEqual(rig.posted, [])
        XCTAssertEqual(rig.timers.map(\.delay), [0.15])
        rig.pass()
        XCTAssertEqual(rig.posted, ["1 你"])
    }

    func testRapidMovesPostOnlyTheLast() {
        let rig = Rig()
        for i in 0..<3 { rig.show(selected: i) }
        XCTAssertEqual(rig.timers.map(\.cancelled), [true, true, false])
        rig.pass()
        XCTAssertEqual(rig.posted, ["3 擬"])
    }

    func testAStaleTimerNeverPosts() {
        let rig = Rig()
        for i in 0..<3 { rig.show(selected: i) }
        rig.passIgnoringCancel()
        XCTAssertEqual(rig.posted, ["3 擬"])
        rig.show(selected: 0)
        rig.announcements.hidden()
        rig.passIgnoringCancel()
        XCTAssertEqual(rig.posted, ["3 擬"])
    }

    func testARedrawIsSaidOnce() {
        let rig = Rig()
        rig.show(selected: 0)
        rig.pass()
        rig.show(selected: 0)
        XCTAssertTrue(rig.timers.isEmpty)
        rig.show(selected: 1)
        rig.pass()
        XCTAssertEqual(rig.posted, ["1 你", "2 妳"])
        rig.show(["妳", "擬"], selected: 0, first: 1)
        rig.pass()
        XCTAssertEqual(rig.posted.last, "1 妳", "the same candidate under another label")
    }

    /// A redraw inside the delay cancels the timer; the candidate was not said yet, so it must still be.
    func testARedrawInsideTheDelayDoesNotLoseTheAnnouncement() {
        let rig = Rig()
        rig.show(selected: 0)
        rig.show(selected: 0)
        XCTAssertEqual(rig.timers.map(\.cancelled), [true, false])
        rig.pass()
        XCTAssertEqual(rig.posted, ["1 你"])
    }

    func testHidingCancelsAndForgets() {
        let rig = Rig()
        rig.show(selected: 0)
        rig.announcements.hidden()
        XCTAssertEqual(rig.timers.map(\.cancelled), [true])
        rig.pass()
        XCTAssertEqual(rig.posted, [])
        rig.show(selected: 0)
        rig.pass()
        rig.announcements.hidden()
        rig.show(selected: 0)
        rig.pass()
        XCTAssertEqual(rig.posted, ["1 你", "1 你"])
    }

    func testAHintOrThePredictionRowCancelsAndForgets() {
        for hint in [true, false] {
            let rig = Rig()
            rig.show(selected: 0)
            rig.show(selected: -1, hint: hint)
            XCTAssertEqual(rig.timers.map(\.cancelled), [true])
            rig.pass()
            XCTAssertEqual(rig.posted, [])
            rig.show(selected: 0)
            rig.pass()
            rig.show(selected: -1, hint: hint)
            rig.show(selected: 0)
            rig.pass()
            XCTAssertEqual(rig.posted, ["1 你", "1 你"], "entered again")
        }
    }

    func testTheStateIsAskedAgainWhenTheDelayEnds() {
        let changes: [(String, (Rig) -> Void)] = [("secure input", { $0.secure = true }), ("VoiceOver off", { $0.voiceOver = false }),
                                                  ("panel gone", { $0.visible = false })]
        for (name, change) in changes {
            let rig = Rig()
            rig.show(selected: 0)
            change(rig)
            rig.pass()
            XCTAssertEqual(rig.posted, [], name)
            // Nothing was said, so the same candidate is still owed.
            (rig.secure, rig.voiceOver, rig.visible) = (false, true, true)
            rig.show(selected: 0)
            rig.pass()
            XCTAssertEqual(rig.posted, ["1 你"], name)
        }
    }

    func testNoTimerWithSecureInputOrWithoutVoiceOver() {
        let rig = Rig()
        rig.secure = true
        rig.show(selected: 0)
        (rig.secure, rig.voiceOver) = (false, false)
        rig.show(selected: 0)
        XCTAssertTrue(rig.timers.isEmpty)
    }

    /// The app's clock: posts on the main thread after the delay, and a cancelled one does not.
    func testTheMainQueueClock() {
        let ran = expectation(description: "ran"), not = expectation(description: "cancelled")
        not.isInverted = true
        let start = ProcessInfo.processInfo.systemUptime
        let cancel = SelectionAnnouncements.mainQueue(0.02) { not.fulfill() }
        cancel()
        _ = SelectionAnnouncements.mainQueue(0.05) {
            XCTAssertGreaterThanOrEqual(ProcessInfo.processInfo.systemUptime - start, 0.05)
            ran.fulfill()
        }
        wait(for: [ran, not], timeout: 0.5)
    }

    // MARK: the cells

    func testCellsLeaveAndReturnToTheAccessibilityTree() {
        for (columns, renumber) in [(0, false), (9, false), (0, true)] {
            let cells = CandidateCells()
            func update(_ texts: [String], accessible: Bool) -> CandidateCells.Update {
                cells.update(candidates: texts, notes: texts.map { _ in nil }, selected: accessible ? 0 : -1, first: 0, columns: columns,
                             renumber: renumber, accessible: accessible)
            }
            let hidden = update(["你", "妳"], accessible: false)
            XCTAssertEqual(hidden.cells.map { $0.isAccessibilityElement() }, [false, false], "new cells")
            let shown = update(["你", "妳", "擬"], accessible: true)
            XCTAssertTrue(shown.reused[1])
            XCTAssertEqual(shown.cells.map { $0.isAccessibilityElement() }, [true, true, true])
            let again = update(["你", "妳", "尼"], accessible: false)
            XCTAssertEqual(again.reused[1], true)
            XCTAssertEqual(again.reused[2], false)
            XCTAssertEqual(again.cells.map { $0.isAccessibilityElement() }, [false, false, false], "reused and new cells")
        }
    }

    /// The bar's expand mark is decoration in every state of the bar. An image view answers for its cell as well, and a lookup by
    /// position reaches both without going through the window's children. The window is never ordered in.
    func testTheExpandMarkIsNotInTheAccessibilityTree() throws {
        let size = NSSize(width: 200, height: 32)
        let window = NSPanel(contentRect: NSRect(origin: .zero, size: size), styleMask: [.borderless, .nonactivatingPanel],
                             backing: .buffered, defer: true)
        let row = GridView(frame: NSRect(origin: .zero, size: size))
        window.contentView = row
        let views = BarMark().views(barSize: size)
        XCTAssertEqual(views.count, 2, "the separator and the chevron")
        XCTAssertTrue(views.contains { $0 is NSImageView })
        for view in views {
            row.addSubview(view)
            XCTAssertFalse(view.isAccessibilityElement(), "\(type(of: view))")
            XCTAssertTrue((view.accessibilityChildren() ?? []).isEmpty, "\(type(of: view))")
            let cell = (view as? NSControl)?.cell
            if view is NSControl { XCTAssertEqual(try XCTUnwrap(cell).isAccessibilityElement(), false) }
            let middle = window.convertPoint(toScreen: view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil))
            let hit = window.accessibilityHitTest(middle) as AnyObject?
            XCTAssertFalse(hit === view || (cell != nil && hit === cell), "\(type(of: view)) is found by position")
        }
        XCTAssertTrue((NSAccessibility.unignoredChildren(from: views)).isEmpty)
    }

    func testCellsAreAccessibleUnlessToldOtherwise() {
        let cells = CandidateCells().update(candidates: texts, notes: [nil, nil, nil], selected: -1, first: 0, columns: 0).cells
        XCTAssertEqual(cells.map { $0.isAccessibilityElement() }, [true, true, true])
        func inside(_ view: NSView) -> [CandidateCell] { view.subviews.flatMap { ($0 as? CandidateCell).map { [$0] } ?? inside($0) } }
        let sample = inside(SampleCandidateBar())
        XCTAssertEqual(sample.map { $0.isAccessibilityElement() }, [true, true, true], "the settings window's sample bar")
    }
}
