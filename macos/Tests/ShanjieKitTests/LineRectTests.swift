import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// docs/spec/macos-shell.md §8.3: which line rectangles are used, and how many indexes a client is asked.
final class LineRectTests: XCTestCase {
    private let main = NSRect(x: 0, y: 0, width: 1440, height: 900)
    /// A second screen to the left of the main one and lower: negative coordinates.
    private let left = NSRect(x: -1920, y: -180, width: 1920, height: 1080)
    private let good = NSRect(x: 300, y: 400, width: 0, height: 18)

    private func caret(_ x: CGFloat, _ y: CGFloat, width: CGFloat = 0, height: CGFloat = 18) -> NSRect {
        NSRect(origin: NSPoint(x: x, y: y), size: NSSize(width: width, height: height))
    }

    func testWhichRectanglesAreUsed() {
        let nan = CGFloat.nan, inf = CGFloat.infinity
        let rows: [(String, NSRect, Bool)] = [
            ("untouched (0, 0)", caret(0, 0, width: 16, height: 16), false),
            ("NSRect.zero", .zero, false),
            ("only x is 0", caret(0, 300), true),
            ("only y is 0", caret(300, 0), true),
            ("a zero-width caret", good, true),
            ("a character's width", caret(300, 400, width: 16), true),
            ("NaN x", caret(nan, 400), false),
            ("NaN y", caret(300, nan), false),
            ("NaN width", caret(300, 400, width: nan), false),
            ("NaN height", caret(300, 400, height: nan), false),
            ("infinite x", caret(inf, 400), false),
            ("infinite y", caret(300, -inf), false),
            ("infinite width", caret(300, 400, width: inf), false),
            ("infinite height", caret(300, 400, height: inf), false),
            ("NSRect.null", .null, false),
            ("NSRect.infinite", .infinite, false),
            ("height 0", caret(300, 400, width: 5, height: 0), false),
            ("height 0.5", caret(300, 400, height: 0.5), false),
            ("height 1", caret(300, 400, height: 1), true),
            ("height -18", caret(300, 400, height: -18), false),
            ("width -5", caret(300, 400, width: -5), false),
            ("the second screen, negative coordinates", caret(-1000, -100), true),
            ("below the main screen, beside the second one", caret(700, -100), false),
            ("a caret at the right edge", caret(1440, 400), true),
            ("10 pt below the screen", caret(300, -10), true),
            ("64 pt right of the screen", caret(1504, 400), true),
            ("65 pt right of the screen", caret(1505, 400), false),
            ("far from every screen", caret(9000, 9000), false),
            ("a parked window, -32000", caret(-32000, -32000), false),
        ]
        for (name, rect, used) in rows {
            XCTAssertEqual(LineRect.usable(rect, screens: [main, left]) != nil, used, name)
        }
        XCTAssertEqual(LineRect.usable(good, screens: [main, left]), good, "returned as it is")
    }

    func testTheSecondScreenCountsOnlyWhileItIsThere() {
        XCTAssertNil(LineRect.usable(caret(-1000, -100), screens: [main]))
    }

    /// No screen: whether it is on one is not judged, the rest still is.
    func testWithoutScreensOnlyTheScreenCheckIsLeftOut() {
        XCTAssertNotNil(LineRect.usable(caret(9000, 9000), screens: []))
        XCTAssertNil(LineRect.usable(caret(.nan, 400), screens: []))
        XCTAssertNil(LineRect.usable(.null, screens: []))
        XCTAssertNil(LineRect.usable(.infinite, screens: []))
    }

    func testIndexes() {
        XCTAssertEqual(LineRect.indexes(cursor: 40, length: 40), [39, 38, 37, 0])
        XCTAssertEqual(LineRect.indexes(cursor: 5, length: 5), [4, 3, 2, 0])
        XCTAssertEqual(LineRect.indexes(cursor: 4, length: 4), [3, 2, 1, 0])
        XCTAssertEqual(LineRect.indexes(cursor: 3, length: 4), [2, 1, 0])
        XCTAssertEqual(LineRect.indexes(cursor: 1, length: 4), [0])
        XCTAssertEqual(LineRect.indexes(cursor: 0, length: 4), [0], "a cursor at the start")
        XCTAssertEqual(LineRect.indexes(cursor: 9, length: 2), [1, 0], "a cursor past the marked text")
        XCTAssertEqual(LineRect.indexes(cursor: -1, length: 2), [0])
        XCTAssertEqual(LineRect.indexes(cursor: 1, length: 0), [])
    }

    /// Asks a client that knows `rects`, index by index, and leaves the rest untouched; returns the answer and the indexes asked.
    private func ask(_ rects: [Int: NSRect], cursor: Int, length: Int) -> (rect: NSRect?, asked: [Int]) {
        var asked: [Int] = []
        let rect = LineRect.first(cursor: cursor, length: length, screens: [main, left]) { index in
            asked.append(index)
            return rects[index] ?? NSRect(x: 0, y: 0, width: 16, height: 16)
        }
        return (rect, asked)
    }

    func testAnAnswerEndsTheWalk() {
        let r = ask([3: good, 2: caret(1, 1)], cursor: 4, length: 4)
        XCTAssertEqual(r.rect, good)
        XCTAssertEqual(r.asked, [3])
    }

    /// A long composition in a client that has no rectangle costs four calls, not one per character.
    func testTheWalkIsBounded() {
        let r = ask([:], cursor: 40, length: 40)
        XCTAssertNil(r.rect)
        XCTAssertEqual(r.asked, [39, 38, 37, 0])
        XCTAssertEqual(r.asked.count, LineRect.maxIndexes)
    }

    func testTheLastAskIsTheStartOfTheComposition() {
        XCTAssertEqual(ask([0: good], cursor: 40, length: 40).rect, good)
    }

    /// An answer that cannot be used is passed over like no answer.
    func testAnUnusableAnswerIsPassedOver() {
        for bad in [caret(.nan, 400), caret(300, .infinity), .null, .infinite, caret(300, 400, height: 0), caret(-32000, -32000)] {
            let r = ask([3: bad, 2: good], cursor: 4, length: 4)
            XCTAssertEqual(r.rect, good, "\(bad)")
            XCTAssertEqual(r.asked, [3, 2], "\(bad)")
        }
    }

    func testNothingMarkedAsksNothing() {
        let r = ask([0: good], cursor: 0, length: 0)
        XCTAssertNil(r.rect)
        XCTAssertEqual(r.asked, [])
    }
}

/// docs/spec/macos-shell.md §8.3: a client that has no line yet is asked again, a fixed number of times, and the panel moves to a late answer.
/// The real core; the test holds the timers.
@MainActor
final class LineAskTests: XCTestCase {
    private var resources: URL!
    /// Those of the shell made last.
    private var timers = HeldTimers()
    private let there = NSRect(x: 100, y: 200, width: 0, height: 18)

    override func setUp() async throws {
        resources = try XCTUnwrap(TestData.resources())
    }

    /// `held`: the test fires the asks; else the app's own schedule does.
    private func makeShell(held: Bool = true) -> Shell {
        let shell = Shell(resources: resources, panel: FakePanel(), isSecureInput: { false }, layoutStore: MemoryLayoutStore(), learningDirectory: nil,
                          dialogs: FakeDialogs(), demoteStore: MemoryDemoteStore(), predictionStore: MemoryPredictionStore(),
                          abbreviationStore: MemoryAbbreviationStore(), englishStore: MemoryEnglishStore(true, overwrite: true),
                          acgPackStore: MemoryAcgPackStore(), quotePackStore: MemoryQuotePackStore(), glassTintStore: MemoryGlassTintStore(),
                          candidateOrientationStore: MemoryCandidateOrientationStore(), rerankStore: MemoryRerankStore(),
                          rerankRunner: HeldRerankRunner(), profileModeStore: MemoryProfileModeStore(), appProfileStore: MemoryAppProfileStore(),
                          spacingStore: MemorySpacingStore(), halfPunctStore: MemoryHalfPunctStore(userWordMarking: true))
        XCTAssertNotNil(shell.engine)
        timers = HeldTimers()
        if held { shell.lineSchedule = { [timers] ms, fire in timers.schedule(ms, fire) } }
        return shell
    }

    /// A controller whose client has no line, with the candidate window for ㄋㄧˇ open.
    private func withCandidates() -> Controller {
        let c = Controller(makeShell())
        c.session.activate()
        c.client.line = nil
        c.type("su3 ")
        XCTAssertTrue(c.panel.visible)
        XCTAssertNil(c.panel.hint)
        XCTAssertNil(c.panel.lineRect)
        return c
    }

    /// A controller whose client has no line, with the hint of an open English run on screen.
    private func withHint() -> Controller {
        let c = Controller(makeShell())
        c.session.activate()
        c.session.perform(.togglePrediction)  // the row off: with it on, the run's own row takes the hint's place
        c.type("su3")
        c.client.line = nil
        c.type("w", flags: .shift)
        XCTAssertEqual(c.panel.hint, Shell.englishRunHint)
        XCTAssertNil(c.panel.lineRect)
        return c
    }

    private var delays: [Int] { timers.pending.map(\.ms) }

    // MARK: candidates

    func testAnAnswerSchedulesNothing() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3 ")
        XCTAssertEqual(delays, [])
        XCTAssertEqual(c.panel.moves, [])
    }

    /// The panel moves; it is not shown again, which would end the prediction row's wait.
    func testALateAnswerMovesThePanelWithoutShowingItAgain() {
        let c = withCandidates()
        let shows = c.panel.shows, items = c.panel.items
        c.client.line = there
        timers.fireAll()
        XCTAssertEqual(c.panel.moves, [there])
        XCTAssertEqual(c.panel.shows, shows)
        XCTAssertEqual(c.panel.items, items)
        XCTAssertEqual(delays, [], "answered")
        // From here on it is an answer like any other: a selection move reuses it.
        let asked = c.client.lineAsks
        c.press(125)
        XCTAssertEqual(c.client.lineAsks, asked)
        XCTAssertEqual(c.panel.lineRect, there)
    }

    /// The wait for a row in flight (§14.3) goes on while the panel moves.
    func testAMoveLeavesTheRowsWaitAlone() {
        let c = withCandidates(), shell = c.session.shell
        shell.beginPredWait(seq: shell.predLog.seq)
        XCTAssertTrue(shell.predWaiting)
        c.client.line = there
        timers.fireAll()
        XCTAssertEqual(c.panel.moves, [there])
        XCTAssertTrue(shell.predWaiting)
    }

    /// Asked with the key, right after it, and 50 ms later; then no more, whatever the selection does.
    func testAClientThatNeverAnswersIsAskedAFixedNumberOfTimes() {
        let c = Controller(makeShell())
        c.session.activate()
        c.client.line = nil
        c.type("su")
        timers.fireAll()
        timers.fireAll()
        XCTAssertEqual(delays, [])
        let before = c.client.lineAsks
        c.type("3")
        XCTAssertEqual(c.client.lineAsks, before + 1)
        XCTAssertEqual(delays, [0])
        timers.fireAll()
        XCTAssertEqual(c.client.lineAsks, before + 2)
        XCTAssertEqual(delays, [50])
        timers.fireAll()
        XCTAssertEqual(c.client.lineAsks, before + Shell.lineAsksMax)
        XCTAssertEqual(delays, [])
        c.type(" ")  // the candidate window over the same preedit and cursor
        for _ in 0..<20 { c.press(125) }
        XCTAssertEqual(c.client.lineAsks, before + Shell.lineAsksMax)
        XCTAssertEqual(delays, [])
        XCTAssertEqual(c.panel.moves, [])
        XCTAssertNil(c.panel.lineRect)
    }

    /// A selection move drops the timer (another output) but asks at once, so a dropped timer never leaves the panel without its line.
    func testASelectionMoveAsksAgainAtOnce() {
        let c = withCandidates()
        let asked = c.client.lineAsks
        c.client.line = there
        c.press(125)
        XCTAssertEqual(c.client.lineAsks, asked + 1)
        XCTAssertEqual(c.panel.lineRect, there)
        timers.fireAll()
        XCTAssertEqual(c.client.lineAsks, asked + 1, "the old timer asks nothing")
        XCTAssertEqual(c.panel.moves, [])
    }

    func testANewCompositionStartsTheCountAgain() {
        let c = withCandidates()
        while !timers.pending.isEmpty { timers.fireAll() }
        for _ in 0..<3 { c.press(125) }
        let asked = c.client.lineAsks
        c.client.line = there
        c.type("cl3 ")
        XCTAssertGreaterThan(c.client.lineAsks, asked)
        XCTAssertEqual(c.panel.lineRect, there)
    }

    // MARK: what drops a pending ask

    /// Fires what was pending when `change` happened: nothing is asked and nothing moves.
    private func assertDropped(_ c: Controller, _ change: () -> Void, _ what: String, line: UInt = #line) {
        let old = timers.pending
        XCTAssertFalse(old.isEmpty, "premise: an ask is pending, \(what)", line: line)
        change()
        c.client.line = there
        let asked = c.client.lineAsks, moves = c.panel.moves
        old.forEach { $0.fire() }
        XCTAssertEqual(c.client.lineAsks, asked, what, line: line)
        XCTAssertEqual(c.panel.moves, moves, what, line: line)
    }

    func testANewerOutputDropsThePendingAsk() {
        for make in [withCandidates, withHint] {
            let c = make()
            assertDropped(c, { c.type("j") }, "a newer output")
        }
    }

    func testAHiddenPanelIsLeftAlone() {
        for make in [withCandidates, withHint] {
            let c = make()
            // Hidden with nothing else changed: the generation and the owner are still the same.
            assertDropped(c, { c.session.shell.hideCandidates() }, "hidden")
            XCTAssertNil(c.session.shell.lineAsks)
        }
        for make in [withCandidates, withHint] {
            let c = make()
            assertDropped(c, { c.session.deactivate() }, "deactivated")
        }
    }

    func testAnotherOwnerIsLeftAlone() {
        for make in [withCandidates, withHint] {
            let c = make()
            let d = Controller(c.session.shell)
            assertDropped(c, { d.session.activate(); d.type("su3 ") }, "another owner")
            XCTAssertTrue(d.panel.visible)
            // Only the owner differs.
            let e = make()
            assertDropped(e, { e.session.shell.owner = d.session }, "the owner alone")
        }
    }

    /// `lineRect` is a synchronous IPC: what the client does before it answers counts too.
    func testAClientThatCallsBackDuringTheAskIsNotMoved() {
        for make in [withCandidates, withHint] {
            let c = make()
            c.client.line = there
            c.client.onLineRect = { [unowned c] in
                c.client.onLineRect = nil
                c.session.deactivate()
            }
            timers.fireAll()
            XCTAssertNil(c.client.onLineRect, "premise: it was asked")
            XCTAssertEqual(c.panel.moves, [])
            XCTAssertNil(c.session.shell.lineCache)
            XCTAssertNil(c.session.shell.hintAnchor)
            XCTAssertEqual(delays, [])
        }
    }

    func testAReleasedSessionIsLeftAlone() {
        var c: Controller? = withCandidates()
        let panel = c!.panel
        c!.client.line = there
        c = nil
        timers.fireAll()
        XCTAssertEqual(panel.moves, [])
    }

    // MARK: the hint

    func testALateAnswerMovesTheHintAndIsKeptForTheRun() {
        let c = withHint()
        let shows = c.panel.shows
        c.client.line = there
        timers.fireAll()
        XCTAssertEqual(c.panel.moves, [there])
        XCTAssertEqual(c.panel.shows, shows)
        XCTAssertEqual(c.panel.hint, Shell.englishRunHint)
        XCTAssertEqual(c.client.lineCursor, 1, "at the run's start")
        let asked = c.client.lineAsks
        c.type("in")
        XCTAssertEqual(c.client.lineAsks, asked, "answered once for the run")
        XCTAssertEqual(c.panel.lineRect, there)
        XCTAssertEqual(delays, [])
    }

    func testTheNextLetterAsksAgainForTheHint() {
        let c = withHint()
        let asked = c.client.lineAsks
        c.client.line = there
        c.type("i")
        XCTAssertEqual(c.client.lineAsks, asked + 1)
        XCTAssertEqual(c.client.lineCursor, 1, "still at the run's start")
        XCTAssertEqual(c.panel.lineRect, there)
    }

    func testTheHintOfAClientThatNeverAnswersIsAskedAFixedNumberOfTimes() {
        let c = withHint()
        while !timers.pending.isEmpty { timers.fireAll() }
        for letter in ["i", "n"] {
            let before = c.client.lineAsks
            c.type(letter)
            XCTAssertEqual(delays, [0])
            timers.fireAll()
            XCTAssertEqual(delays, [50])
            timers.fireAll()
            XCTAssertEqual(delays, [])
            XCTAssertEqual(c.client.lineAsks, before + Shell.lineAsksMax)
        }
        XCTAssertEqual(c.panel.hint, Shell.englishRunHint)
        XCTAssertEqual(c.panel.moves, [])
    }

    /// A growing mark changes neither the text nor where it starts, so all its outputs share one count.
    func testAGrowingMarkSharesTheCount() {
        let c = Controller(makeShell())
        c.session.activate()
        c.type("su3cl3a87")
        c.press(115)  // Home
        c.client.line = nil
        let before = c.client.lineAsks
        for _ in 0..<3 {
            XCTAssertTrue(c.press(124, flags: .shift))
            XCTAssertEqual(c.panel.hint, Shell.markingHint)
        }
        XCTAssertEqual(c.client.lineAsks, before + Shell.lineAsksMax)
        for code: UInt16 in [123, 123, 124, 124] {
            XCTAssertTrue(c.press(code, flags: .shift))
            XCTAssertEqual(c.panel.hint, Shell.markingHint)
        }
        timers.fireAll()
        XCTAssertEqual(c.client.lineAsks, before + Shell.lineAsksMax)
        XCTAssertEqual(delays, [])
    }

    // MARK: between the candidate window and the hint

    /// A client without a line, asked `lineAsksMax` times for the hint of a mark that starts at the cursor (Shift+← over the last of two characters);
    /// `answer`: what it says the last time. Returns how often it had been asked before the mark.
    private func markedToTheEnd(_ c: Controller, answer: NSRect?) -> Int {
        c.session.activate()
        c.type("su3cl3")
        c.client.line = nil
        let before = c.client.lineAsks
        XCTAssertTrue(c.press(123, flags: .shift))
        XCTAssertEqual(c.panel.hint, Shell.markingHint)
        timers.fireAll()
        c.client.line = answer
        timers.fireAll()
        XCTAssertEqual(c.client.lineAsks, before + Shell.lineAsksMax)
        XCTAssertEqual(c.client.lineCursor, 1)
        XCTAssertEqual(delays, [])
        return before
    }

    /// ↓ takes the mark away and opens the window over the same text at the same place.
    private func openWindow(_ c: Controller) {
        XCTAssertTrue(c.press(125))
        XCTAssertNil(c.panel.hint)
        XCTAssertFalse(c.panel.items.isEmpty)
        XCTAssertEqual(c.client.marked, "你好")
        XCTAssertEqual(c.session.shell.composingCursor, 1)
    }

    func testTheWindowAfterAHintSharesItsCount() {
        let c = Controller(makeShell())
        let before = markedToTheEnd(c, answer: nil)
        c.client.line = there
        openWindow(c)
        XCTAssertEqual(c.client.lineAsks, before + Shell.lineAsksMax, "no fourth ask")
        XCTAssertNil(c.panel.lineRect)
        XCTAssertEqual(delays, [])
        c.press(125)
        XCTAssertEqual(c.client.lineAsks, before + Shell.lineAsksMax)
    }

    /// The answer to the last ask counts, not only that the asks are used up.
    func testTheWindowAfterAHintGetsItsLateAnswer() {
        let c = Controller(makeShell())
        let before = markedToTheEnd(c, answer: there)
        XCTAssertEqual(c.panel.moves, [there])
        c.client.line = nil
        openWindow(c)
        XCTAssertEqual(c.client.lineAsks, before + Shell.lineAsksMax)
        XCTAssertEqual(c.panel.lineRect, there)
        XCTAssertEqual(delays, [])
        c.press(125)
        XCTAssertEqual(c.client.lineAsks, before + Shell.lineAsksMax)
        XCTAssertEqual(c.panel.lineRect, there)
    }

    /// The other way round. A mark cannot begin while the window is open and closing it clears the count, so no key is known to lead from candidates
    /// to a hint at the same place: the state is set here.
    func testTheHintSharesTheCountAndTheAnswerOfTheCandidates() {
        for answer in [nil, there] {
            let c = Controller(makeShell()), shell = c.session.shell
            c.session.activate()
            c.type("su3cl3")
            c.press(123)  // the cursor between the two characters, where the mark will start
            c.client.line = answer == nil ? there : nil
            shell.lineCache = ("你好", 1, answer)
            shell.lineAsks = ("你好", 1, Shell.lineAsksMax, answer)
            let asked = c.client.lineAsks
            XCTAssertTrue(c.press(124, flags: .shift))
            XCTAssertEqual(c.panel.hint, Shell.markingHint)
            XCTAssertEqual(c.client.marked, "你好")
            XCTAssertEqual(shell.hintAnchor?.start, 1, "premise: the same place")
            XCTAssertEqual(c.client.lineAsks, asked, "no fourth ask")
            XCTAssertEqual(c.panel.lineRect, answer)
            XCTAssertEqual(delays, [])
        }
    }

    // MARK: the app's schedule

    func testTheAppsOwnScheduleMovesThePanel() async throws {
        let c = Controller(makeShell(held: false))
        c.session.activate()
        c.client.line = nil
        c.type("su3 ")
        c.client.line = there
        for _ in 0..<500 where c.panel.moves.isEmpty { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertEqual(c.panel.moves, [there])
    }
}
