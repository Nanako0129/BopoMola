import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// docs/spec/macos-shell.md §8.5: the drawn cells, their reuse when the grid scrolls,
/// and the per-key cost against the NSTextField cells they replaced.
@MainActor
final class CandidateCellTests: XCTestCase {
    private let columns = 9
    private func list(_ n: Int) -> (texts: [String], notes: [String?]) {
        let texts = (0..<n).map { i in ["你", "好", "世界", "輸入", "善解", "春天", "日", "月", "星辰"][i % 9] + (i >= 9 ? String(UnicodeScalar(0x4E00 + i)!) : "") }
        return (texts, texts.map { _ in nil })
    }
    /// The output of a grid whose first visible row is page `page` of a long list: 5 rows of 9.
    private func grid(_ cells: CandidateCells, page: Int, selected: Int) -> CandidateCells.Update {
        let all = list(200)
        let range = (page * columns)..<(page * columns + 45)
        return cells.update(candidates: Array(all.texts[range]), notes: Array(all.notes[range]),
                            selected: selected, first: page * columns, columns: columns)
    }

    func testScrollingOneRowReusesThirtySixCells() {
        let cells = CandidateCells()
        let a = grid(cells, page: 0, selected: 0)
        XCTAssertEqual(a.reused.filter { !$0 }.count, 45)
        let b = grid(cells, page: 1, selected: 9)
        XCTAssertEqual(b.reused.filter { $0 }.count, 36)
        XCTAssertEqual(b.reused.filter { !$0 }.count, 9)
        XCTAssertEqual(b.removed.count, 9)
        // The removed ones are the old first row.
        XCTAssertEqual(Set(b.removed.map(ObjectIdentifier.init)), Set(a.cells[0..<9].map(ObjectIdentifier.init)))
    }

    // MARK: docs/spec/prediction.md §8 (the Tab glyph on the not-entered prediction row)

    private func bar(_ cells: CandidateCells, selected: Int, numbered: Bool = true) -> CandidateCells.Update {
        let page = list(4)
        return cells.update(candidates: page.texts, notes: page.notes, selected: selected, first: 0, columns: 0, numbered: numbered)
    }

    func testPassiveRowShowsTheTabGlyphOnTheFirstCell() {
        let cells = CandidateCells()
        let passive = bar(cells, selected: -1)
        XCTAssertEqual(passive.cells[0].numberText, CellMetrics.tabGlyph)
        XCTAssertTrue(passive.cells[0].showsNumber)
        XCTAssertTrue(passive.cells.dropFirst().allSatisfy { !$0.showsNumber }, "only the first cell shows anything")
        let entered = bar(cells, selected: 0)
        XCTAssertEqual(entered.cells[0].numberText, "1")
        XCTAssertTrue(entered.cells.allSatisfy(\.showsNumber))
        // The English-run hint has no number, so no glyph either.
        let hint = bar(CandidateCells(), selected: -1, numbered: false)
        XCTAssertTrue(hint.cells.allSatisfy { $0.numberText == "" && !$0.showsNumber })
    }

    func testNumberSlotCoversTheTabGlyph() {
        let width = { (s: String) in NSAttributedString(string: s, attributes: [.font: CellMetrics.numberFont]).size().width }
        XCTAssertGreaterThanOrEqual(CandidateCell.numberSlot, width(CellMetrics.tabGlyph))
        for d in 1...9 { XCTAssertGreaterThanOrEqual(CandidateCell.numberSlot, width(String(d))) }
        // A vertical cell has the same number room whatever its number is, the glyph included.
        let glyph = CandidateCell(position: 0, numberText: CellMetrics.tabGlyph, showsNumber: true, text: "你", note: nil, selected: false,
                                  fixedNumberSlot: true)
        let one = CandidateCell(position: 0, numberText: "1", showsNumber: true, text: "你", note: nil, selected: false, fixedNumberSlot: true)
        XCTAssertEqual(glyph.candidateMinX, one.candidateMinX)
        XCTAssertEqual(glyph.contentWidth, one.contentWidth)
    }

    func testEnteringTheRowReusesTheFirstCell() {
        // Widths are read right after each update: a reused cell is the same object, so reading it later would compare it with itself.
        func shape(_ u: CandidateCells.Update) -> [CGFloat] { [u.cells[0].contentWidth, u.cells[0].candidateMinX] }
        // Passive then entered (the candidates are the same, only the selection moved, which `render` draws in place).
        let cells = CandidateCells()
        let a = bar(cells, selected: -1)
        let passive = shape(a)
        let b = bar(cells, selected: 0)
        XCTAssertTrue(b.reused[0], "the first cell is the same cell")
        XCTAssertEqual(b.reused, Array(repeating: true, count: 4))
        XCTAssertTrue(b.removed.isEmpty)
        XCTAssertTrue(b.cells[0] === a.cells[0])
        XCTAssertEqual(b.cells[0].numberText, "1")
        let entered = shape(b)
        XCTAssertEqual(entered, passive, "the candidate does not move when the row is entered")
        // Back (Shift+Tab, Esc).
        let c = bar(cells, selected: -1)
        XCTAssertTrue(c.reused[0] && c.removed.isEmpty)
        XCTAssertEqual(c.cells[0].numberText, CellMetrics.tabGlyph)
        XCTAssertEqual(shape(c), entered)
        // The other way round: a set that started entered (a cell built with "1") and then leaves the row.
        let fresh = CandidateCells()
        let d = bar(fresh, selected: 0)
        let started = shape(d)
        let e = bar(fresh, selected: -1)
        XCTAssertTrue(e.reused[0] && e.removed.isEmpty)
        XCTAssertTrue(e.cells[0] === d.cells[0])
        XCTAssertEqual(e.cells[0].numberText, CellMetrics.tabGlyph)
        XCTAssertEqual(shape(e), started)
        // Built entered or built passive, the first cell is the same size; the other cells are not widened.
        XCTAssertEqual(started, passive)
        let page = list(4)
        let plain = CandidateCell(position: 1, numberText: "2", showsNumber: true, text: page.texts[1], note: page.notes[1], selected: false)
        XCTAssertEqual(d.cells[1].contentWidth, plain.contentWidth, "the second cell is as wide as a cell without the first cell's room")
    }

    // MARK: docs/spec/keys-and-composition.md §4.1.6 (the labels of the cells)

    private let digits = (1...9).map(String.init)
    private let letters = ["A", "S", "D", "F", "G", "H", "J", "K", "L"]

    /// One page of nine in the bar, the way `testEnteringTheRow…` and the panel make it.
    private func page(_ cells: CandidateCells, selected: Int, keys: Int, renumber: Bool = false) -> CandidateCells.Update {
        let nine = list(9)
        return cells.update(candidates: nine.texts, notes: nine.notes, selected: selected, first: 0, columns: 0, renumber: renumber, keys: keys)
    }
    /// Where the bar puts the cells of `u`, and where it ends.
    private func barXs(_ u: CandidateCells.Update) -> [CGFloat] {
        u.cells.reduce(into: [Metrics.barInset]) { $0.append($0[$0.count - 1] + $1.contentWidth + Metrics.cellSpacing) }
    }

    func testTheCellsAreLabelledByTheKeysThatPickThem() {
        for (keys, want) in [(0, digits), (1, letters)] {
            XCTAssertEqual(page(CandidateCells(), selected: 0, keys: keys).cells.map(\.numberText), want, "bar, keys \(keys)")
            XCTAssertEqual(page(CandidateCells(), selected: 0, keys: keys, renumber: true).cells.map(\.numberText), want, "vertical, keys \(keys)")
            let all = list(45)
            let grid = CandidateCells().update(candidates: all.texts, notes: all.notes, selected: 11, first: 0, columns: columns, keys: keys)
            XCTAssertEqual(grid.cells.map(\.numberText), (0..<45).map { want[$0 % 9] }, "grid, keys \(keys): by column")
            XCTAssertEqual(grid.cells.indices.filter { grid.cells[$0].showsNumber }, Array(9..<18), "only the selected row shows them")
        }
        // The vertical window labels its rows again when it scrolls.
        let cells = CandidateCells(), all = list(12)
        _ = cells.update(candidates: Array(all.texts[0..<9]), notes: Array(all.notes[0..<9]), selected: 8, first: 0, columns: 0, renumber: true, keys: 1)
        let scrolled = cells.update(candidates: Array(all.texts[1..<10]), notes: Array(all.notes[1..<10]), selected: 8, first: 1, columns: 0,
                                    renumber: true, keys: 1)
        XCTAssertEqual(scrolled.cells.map(\.numberText), letters)
        XCTAssertEqual(scrolled.reused.filter { $0 }.count, 8)
        // The row that is not entered shows the Tab glyph whatever the keys are.
        XCTAssertEqual(page(CandidateCells(), selected: -1, keys: 1).cells[0].numberText, CellMetrics.tabGlyph)
    }

    /// The letters fit in the room the digits and the Tab glyph already had, so there is one slot and the digits' room is what it was.
    func testTheLettersNeedNoRoomOfTheirOwn() {
        let scale = NSScreen.screens.map(\.backingScaleFactor).max() ?? 2
        func width(_ s: String) -> CGFloat {
            ceil(NSAttributedString(string: s, attributes: [.font: CellMetrics.numberFont]).size().width * scale) / scale
        }
        XCTAssertEqual(CandidateCell.numberSlot, (digits + [CellMetrics.tabGlyph]).map(width).max(), "the digits' slot")
        XCTAssertEqual(CandidateCell.firstCellNumberRoom, max(width("1"), width(CellMetrics.tabGlyph)), "the first cell's room")
        for l in letters { XCTAssertLessThanOrEqual(width(l), CandidateCell.numberSlot, l) }
        XCTAssertLessThanOrEqual(width("A"), CandidateCell.firstCellNumberRoom)
        // The bar's digits: each as wide as itself, the first cell at least as wide as the Tab glyph.
        let nine = list(9)
        for (i, cell) in page(CandidateCells(), selected: 0, keys: 0).cells.enumerated() {
            let text = ceil(NSAttributedString(string: nine.texts[i], attributes: [.font: CellMetrics.candidateFont]).size().width * scale) / scale
            let number = i == 0 ? max(width("1"), width(CellMetrics.tabGlyph)) : width(digits[i])
            XCTAssertEqual(cell.contentWidth, 4 + number + 6 + text + 7, "cell \(i + 1)")
        }
    }

    /// Entering the row changes its labels from the digits' room to the letters', which are not as wide: the bar must lay the same candidates
    /// out again. `inPlace` is what the panel keeps its old positions by, so it may be true only when no cell moved.
    func testInPlaceOnlyWhenNoCellMoved() {
        let cells = CandidateCells()
        var last: [CGFloat] = []
        var inPlace: [Bool] = []
        let steps = [(-1, 0), (0, 0), (4, 0), (-1, 0),   // the digits: entering, moving, leaving
                     (0, 1), (4, 1), (-1, 0),            // the letters
                     (0, 1), (0, 0), (0, 1)]             // the setting changed while the row or the window is open
        for (n, (selected, keys)) in steps.enumerated() {
            let u = page(cells, selected: selected, keys: keys)
            let xs = barXs(u)
            if u.inPlace { XCTAssertEqual(xs, last, "step \(n): the panel would keep positions that are not these") }
            if n > 0, steps[n - 1].1 != keys { XCTAssertNotEqual(xs, last, "step \(n): the labels differ in width, or this test shows nothing") }
            last = xs
            inPlace.append(u.inPlace)
        }
        XCTAssertEqual(inPlace, [false, true, true, true, false, true, false, false, false, false])
        // Other candidates, a scroll and another mode are never in place; a move in the grid is.
        let g = CandidateCells()
        XCTAssertFalse(grid(g, page: 0, selected: 0).inPlace)
        XCTAssertTrue(grid(g, page: 0, selected: 20).inPlace)
        XCTAssertFalse(grid(g, page: 1, selected: 20).inPlace)
        XCTAssertFalse(page(g, selected: 0, keys: 0).inPlace)
        let four = bar(g, selected: 0)
        XCTAssertFalse(four.inPlace, "fewer candidates, though each of them stayed")
    }

    /// The vertical row's labels sit in the slot, so entering it does not move the candidates, with either labels.
    func testEnteringTheVerticalRowDoesNotMoveTheCandidates() {
        for keys in [0, 1] {
            let cells = CandidateCells()
            let passive = page(cells, selected: -1, keys: 0, renumber: true).cells.map { [$0.candidateMinX, $0.contentWidth] }
            let entered = page(cells, selected: 0, keys: keys, renumber: true).cells
            XCTAssertEqual(entered.map { [$0.candidateMinX, $0.contentWidth] }, passive, "keys \(keys)")
            XCTAssertEqual(entered.map(\.numberText), keys == 1 ? letters : digits)
            XCTAssertTrue(entered.allSatisfy(\.showsNumber))
        }
    }

    func testClickAfterScrollReportsPositionInTheNewOutputAndOneSelection() {
        let cells = CandidateCells()
        var clicked: [Int] = []
        cells.onSelect = { clicked.append($0) }
        _ = grid(cells, page: 0, selected: 11)
        let b = grid(cells, page: 1, selected: 2)  // the third cell of the new first row was old position 11
        b.cells[2].click()
        XCTAssertEqual(clicked, [2])
        XCTAssertEqual(b.cells.filter(\.isSelected).count, 1)
        XCTAssertTrue(b.cells[2].isSelected)
        // Number shows only on the selected row.
        XCTAssertEqual(b.cells.enumerated().filter { $0.element.showsNumber }.map(\.offset), Array(0..<9))
    }

    /// A selection move inside the visible rows (no scroll) keeps every cell and moves the number row
    /// with the selection; the same holds for the collapsed bar within a page.
    func testSelectionMoveInsideVisibleRowsReusesEveryCell() {
        let cells = CandidateCells()
        let a = grid(cells, page: 2, selected: 0)
        for sel in [9, 20, 44, 3] {
            let b = grid(cells, page: 2, selected: sel)
            XCTAssertEqual(b.reused, Array(repeating: true, count: 45), "sel \(sel)")
            XCTAssertTrue(b.removed.isEmpty, "sel \(sel)")
            XCTAssertEqual(b.cells.map(ObjectIdentifier.init), a.cells.map(ObjectIdentifier.init), "sel \(sel)")
            XCTAssertEqual(b.cells.indices.filter { b.cells[$0].isSelected }, [sel])
            XCTAssertEqual(b.cells.indices.filter { b.cells[$0].showsNumber }, Array((sel / 9 * 9)..<(sel / 9 * 9 + 9)))
        }
        let bar = CandidateCells()
        let page = list(9)
        let x = bar.update(candidates: page.texts, notes: page.notes, selected: 0, first: 0, columns: 0)
        let y = bar.update(candidates: page.texts, notes: page.notes, selected: 5, first: 0, columns: 0)
        XCTAssertEqual(y.reused, Array(repeating: true, count: 9))
        XCTAssertEqual(x.cells.map(ObjectIdentifier.init), y.cells.map(ObjectIdentifier.init))
    }

    func testChangingModeRebuildsEverything() {
        let cells = CandidateCells()
        let all = list(9)
        let bar = cells.update(candidates: all.texts, notes: all.notes, selected: 0, first: 0, columns: 0)
        let g = grid(cells, page: 0, selected: 0)
        XCTAssertEqual(g.reused.filter { $0 }.count, 0)
        XCTAssertEqual(g.removed.count, bar.cells.count)
    }

    func testIgnoredMouseTakesNoClick() {
        let cells = CandidateCells()
        var clicked = 0
        cells.onSelect = { _ in clicked += 1 }
        let a = grid(cells, page: 0, selected: 0)
        a.cells[0].ignoresMouse = true
        a.cells[0].click()
        XCTAssertEqual(clicked, 0)
        XCTAssertNil(a.cells[0].hitTest(NSPoint(x: 5, y: 5)))
    }

    private func cell(_ text: String, note: String? = nil, showsNumber: Bool = true) -> CandidateCell {
        CandidateCell(position: 0, numberText: "1", showsNumber: showsNumber, text: text, note: note, selected: false)
    }

    func testCellWidths() {
        XCTAssertEqual(cell("你", showsNumber: false).frame.width, cell("你").frame.width)
        XCTAssertGreaterThan(cell("你好").frame.width, cell("你").frame.width)
        XCTAssertGreaterThan(cell("，", note: "全形逗號").frame.width, cell("，").frame.width)
        XCTAssertGreaterThan(cell("😀").frame.width, 0)
        XCTAssertEqual(cell("你").frame.height, CellMetrics.capsuleHeight)
    }

    // MARK: Old cells (NSTextField, ddf3e8c) for the comparisons below

    /// The cell as it was before docs/spec/macos-shell.md §8.5, kept here only to compare against.
    private final class LegacyCell: NSView {
        init(number: String, text: String, note: String?, selected: Bool) {
            func label(_ s: String, _ font: NSFont, _ color: NSColor) -> NSTextField {
                let t = NSTextField(labelWithString: s)
                t.font = font
                t.textColor = selected ? .white : color
                t.sizeToFit()
                return t
            }
            let n = label(number, CellMetrics.numberFont, .secondaryLabelColor)
            let c = label(text, CellMetrics.candidateFont, .labelColor)
            let m = note.map { label($0, CellMetrics.nameFont, .secondaryLabelColor) }
            var width = 2 + n.frame.width + 2 + c.frame.width
            if let m { width += 2 + m.frame.width }
            width += 5
            super.init(frame: NSRect(x: 0, y: 0, width: width, height: CellMetrics.capsuleHeight))
            var x: CGFloat = 2
            for v in [n, c] + (m.map { [$0] } ?? []) {
                v.setFrameOrigin(NSPoint(x: x, y: ((CellMetrics.capsuleHeight - v.frame.height) / 2).rounded()))
                addSubview(v)
                x += v.frame.width + 2
            }
        }
        required init?(coder: NSCoder) { fatalError() }
    }

    /// The ink's bounding box (pixels, alpha above 30) of a view rendered in dark mode.
    private func inkBox(_ v: NSView) -> [Int] {
        v.appearance = NSAppearance(named: .darkAqua)
        let rep = v.bitmapImageRepForCachingDisplay(in: v.bounds)!
        v.cacheDisplay(in: v.bounds, to: rep)
        var box = [Int.max, 0, Int.max, 0]
        for y in 0..<rep.pixelsHigh { for x in 0..<rep.pixelsWide where rep.colorAt(x: x, y: y)!.alphaComponent > 30.0 / 255 {
            box = [min(box[0], x), max(box[1], x), min(box[2], y), max(box[3], y)]
        } }
        return box
    }

    /// Metrics claim: the drawn cell has the old cell's width and puts its ink where the old one did
    /// (within 1 pixel; widths round to the highest screen scale, as the old text fields do, so this holds on a 1x CI display and on a 2x screen). Stroke weight is not compared: `cacheDisplay`
    /// of the old text fields came out heavier than a plain draw, which looks like a capture artefact
    /// (unverified); main compares on-device screenshots.
    func testWidthsAndInkMatchTheOldCells() {
        for (text, note) in [("你", nil), ("你好", nil), ("，", "全形逗號"), ("善解輸入法", nil), ("😀", nil)] as [(String, String?)] {
            let new = CandidateCell(position: 0, numberText: "1", showsNumber: true, text: text, note: note, selected: false)
            let old = LegacyCell(number: "1", text: text, note: note, selected: false)
            XCTAssertEqual(new.frame.width, old.frame.width, accuracy: 0.01, text)
            for (a, b) in zip(inkBox(new), inkBox(old)) { XCTAssertEqual(a, b, accuracy: 1, text) }
        }
    }

    // MARK: Benchmark (not a pass gate)

    private func stats(_ ms: [Double]) -> String {
        let s = ms.sorted()
        func p(_ q: Double) -> Double { s[min(s.count - 1, Int(Double(s.count) * q))] }
        return String(format: "p50 %.2f ms  p95 %.2f ms  max %.2f ms", p(0.5), p(0.95), s.last!)
    }
    private func load() -> Double { var l = [Double](repeating: 0, count: 1); getloadavg(&l, 1); return l[0] }
    private func time(_ body: () -> Void) -> Double {
        let t = ContinuousClock.now
        body()
        let d = ContinuousClock.now - t
        return Double(d.components.seconds) * 1000 + Double(d.components.attoseconds) / 1e15
    }

    /// Pre-release benchmark (docs/spec/macos-shell.md §8.5); a measurement, not a check, so it runs only with `SHANJIE_BENCH=1 swift test -c release --package-path macos --filter testBenchmark`.
    func testBenchmark() throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["SHANJIE_BENCH"] == "1", "set SHANJIE_BENCH=1 to run")
        let rounds = 200
        let all = list(400)
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 600, height: 200))
        func output(_ first: Int) -> (texts: [String], notes: [String?]) {
            (Array(all.texts[first..<first + 45]), Array(all.notes[first..<first + 45]))
        }
        // The adapter's part: GridLayout, add/remove the reported views, set every origin.
        func apply(_ u: CandidateCells.Update) {
            u.removed.forEach { $0.removeFromSuperview() }
            let lay = GridLayout.layout(cellWidths: u.cells.map(\.frame.width), columns: 9, current: [], inset: 3, spacing: 2, trailing: 12)
            for (i, c) in u.cells.enumerated() {
                c.setFrameOrigin(NSPoint(x: lay.xs[i % 9], y: CGFloat(i / 9) * 28))
                if !u.reused[i] { host.addSubview(c) }
            }
        }
        var scroll: [Double] = [], expand: [Double] = [], oldScroll: [Double] = [], oldExpand: [Double] = []
        let loadBefore = load()
        for r in 0..<rounds {
            let cells = CandidateCells()
            let bar = cells.update(candidates: Array(all.texts[0..<9]), notes: Array(all.notes[0..<9]), selected: 0, first: 0, columns: 0)
            host.subviews.forEach { $0.removeFromSuperview() }
            apply(bar)
            let o = output(0)
            expand.append(time { apply(cells.update(candidates: o.texts, notes: o.notes, selected: 0, first: 0, columns: 9)) })
            let n = output(9 * (1 + r % 20))
            // Scroll one row: the previous output is shifted by one row.
            let p = output(9 * (r % 20))
            _ = cells.update(candidates: p.texts, notes: p.notes, selected: 0, first: 9 * (r % 20), columns: 9)
            scroll.append(time { apply(cells.update(candidates: n.texts, notes: n.notes, selected: 9, first: 9 * (1 + r % 20), columns: 9)) })
            oldExpand.append(time { host.subviews.forEach { $0.removeFromSuperview() }
                for (i, t) in o.texts.enumerated() { host.addSubview(LegacyCell(number: String(i % 9 + 1), text: t, note: nil, selected: i == 0)) } })
            oldScroll.append(time { host.subviews.forEach { $0.removeFromSuperview() }
                for (i, t) in n.texts.enumerated() { host.addSubview(LegacyCell(number: String(i % 9 + 1), text: t, note: nil, selected: i == 9)) } })
        }
        print("BENCH load before \(loadBefore) after \(load()) (200 rounds, 45 cells)")
        print("BENCH new   one-row scroll:  \(stats(scroll))")
        print("BENCH new   45-cell expand:  \(stats(expand))")
        print("BENCH old   one-row scroll (rebuild 45 NSTextField cells): \(stats(oldScroll))")
        print("BENCH old   45-cell expand:  \(stats(oldExpand))")
    }
}
