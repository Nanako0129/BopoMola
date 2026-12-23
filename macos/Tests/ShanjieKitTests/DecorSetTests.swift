import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

@MainActor
final class DecorSetTests: XCTestCase {
    private func thumb() -> NSView { FilledView(frame: NSRect(x: 0, y: 0, width: 2, height: 9), color: .tertiaryLabelColor) }

    /// A show adds the thumb straight into the row, then a widen animation (or a settle) ends with
    /// nothing held back: the thumb must stay tracked, or the next show leaves a second one behind.
    func testViewsAddedByShowSurviveFlushAndAreRemovedOnce() {
        let row = NSView(frame: NSRect(x: 0, y: 0, width: 100, height: 100))
        let decor = DecorSet()
        decor.replace(with: [thumb()], deferred: false, in: row)
        decor.flush(into: row)
        let next = thumb()
        decor.replace(with: [next], deferred: false, in: row)
        XCTAssertEqual(row.subviews, [next])
        decor.clear()
        XCTAssertTrue(row.subviews.isEmpty)
    }

    func testDeferredViewsArriveAtFlushAndAreTrackedThere() {
        let row = NSView(frame: NSRect(x: 0, y: 0, width: 100, height: 100))
        let decor = DecorSet()
        let a = thumb()
        decor.replace(with: [a], deferred: true, in: row)
        XCTAssertTrue(row.subviews.isEmpty)
        decor.flush(into: row)
        XCTAssertEqual(row.subviews, [a])
        decor.replace(with: [], deferred: false, in: row)
        XCTAssertTrue(row.subviews.isEmpty)
    }

    /// A view in both the old and the new set is not taken out of the row and put back; the others are swapped.
    func testAViewInBothSetsStaysInTheRow() {
        final class Row: NSView {
            var removed = 0
            override func willRemoveSubview(_ subview: NSView) { removed += 1 }
        }
        let row = Row(frame: NSRect(x: 0, y: 0, width: 100, height: 100))
        let decor = DecorSet()
        let kept = thumb(), old = thumb(), new = thumb()
        decor.replace(with: [kept, old], deferred: false, in: row)
        decor.replace(with: [kept, new], deferred: false, in: row)
        XCTAssertEqual(row.subviews, [kept, new])
        XCTAssertEqual(row.removed, 1)
        decor.replace(with: [kept], deferred: true, in: row)
        XCTAssertTrue(row.subviews.isEmpty, "held back until the flush")
        decor.flush(into: row)
        XCTAssertEqual(row.subviews, [kept])
        decor.clear()
        XCTAssertTrue(row.subviews.isEmpty)
    }

    func testBarMarkSitsAtTheRightEndOfTheBar() {
        let mark = BarMark()
        let first = mark.views(barSize: NSSize(width: 200, height: 40))
        XCTAssertEqual(first.map(\.frame), [NSRect(x: 174, y: 11, width: 1, height: 18), NSRect(x: 175, y: 0, width: 25, height: 40)])
        let second = mark.views(barSize: NSSize(width: 300, height: 40))
        XCTAssertEqual(second.map(\.frame.minX), [274, 275])
        XCTAssertTrue(zip(first, second).allSatisfy { $0 === $1 })
    }

    /// The bar is laid out on nearly every key for as long as the input method runs, so laying it out must not leave anything behind: counts the
    /// heap blocks in use over many keys and commits. Making the mark anew per layout leaves about 11 blocks each time here:
    /// what AppKit keeps of the image view, and layers that wait for a Core Animation commit this loop never reaches.
    func testLayingOutTheBarLeavesNoHeapBlocksBehind() {
        func blocks() -> Int {
            var s = malloc_statistics_t()
            malloc_zone_statistics(nil, &s)
            return Int(s.blocks_in_use)
        }
        let row = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 40))
        row.wantsLayer = true
        let decor = DecorSet()
        let mark = BarMark()
        func type(_ rounds: Int) {
            for i in 0..<rounds {
                autoreleasepool {
                    decor.replace(with: mark.views(barSize: NSSize(width: 200 + CGFloat(i % 7) * 20, height: 40)), deferred: false, in: row)
                    if i % 10 == 9 { decor.clear() }  // a commit hides the panel
                }
            }
        }
        type(200)
        let before = blocks()
        type(2000)
        XCTAssertLessThan(blocks() - before, 1000)
    }
}
