import AppKit
import XCTest
@testable import ShanjieKit
@testable import ShanjieSettingsKit

/// docs/spec/keys-and-composition.md §9.4: the capsule of the 英/中 hint and of what Return did with a marked word.
@MainActor
final class HintCapsuleTests: XCTestCase {
    /// The capsule in a window of its size, laid out, never shown.
    private func shown(_ capsule: HintCapsule, _ text: String, in window: NSWindow) -> (size: NSSize, textInset: CGFloat) {
        let result = capsule.set(text)
        window.setFrame(NSRect(origin: .zero, size: result.size), display: false)
        window.contentView?.layoutSubtreeIfNeeded()
        return result
    }

    private func window(_ capsule: HintCapsule) -> NSWindow {
        let window = NSWindow(contentRect: .zero, styleMask: [.borderless], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        window.contentView = capsule.glass
        return window
    }

    /// What is in the glass is as tall as the candidate bar and has no height of its own, or `NSGlassEffectView` shrinks the glass to it.
    func testTheContentFillsTheCapsule() {
        let capsule = HintCapsule(), window = window(capsule)
        for text in ["已加入自訂詞", "英", "中", "已加入自訂詞"] {
            let (size, _) = shown(capsule, text, in: window)
            XCTAssertEqual(size.height, 28)
            XCTAssertEqual(capsule.glass.frame.size, size, text)
            XCTAssertEqual(capsule.content.frame, NSRect(origin: .zero, size: size), text)
            XCTAssertEqual(capsule.glass.contentView?.intrinsicContentSize.height, NSView.noIntrinsicMetric, text)
            XCTAssertEqual(capsule.glass.cornerRadius, 14)
            XCTAssertEqual(capsule.label.frame.midY, 14, accuracy: 0.01, text)
            // The panel shrinks its hidden window to 1 x 1 between two shows.
            window.setFrame(NSRect(x: 0, y: 0, width: 1, height: 1), display: false)
            window.contentView?.layoutSubtreeIfNeeded()
        }
    }

    /// `textInset` is where the field draws the text: its ink is that far from the left edge, but for the character's own side bearing.
    func testTheTextStartsAtItsInset() throws {
        let capsule = HintCapsule(), window = window(capsule)
        for text in ["已加入自訂詞", "英", "中"] {
            let (size, inset) = shown(capsule, text, in: window)
            let textWidth = NSAttributedString(string: text, attributes: [.font: CellMetrics.candidateFont]).size().width
            XCTAssertEqual(inset + textWidth + inset, size.width, accuracy: 0.01, "centred: \(text)")
            let ink = try inkColumns(capsule.label)
            XCTAssertEqual(ink.lowerBound, inset, accuracy: 2, text)
            XCTAssertGreaterThanOrEqual(ink.lowerBound, inset - 0.5, text)
            XCTAssertLessThanOrEqual(ink.upperBound, inset + textWidth + 0.5, text)
        }
    }

    /// The first and last column (in points) the field draws in.
    private func inkColumns(_ label: NSTextField) throws -> ClosedRange<CGFloat> {
        label.textColor = .black
        let rep = try XCTUnwrap(label.bitmapImageRepForCachingDisplay(in: label.bounds))
        label.cacheDisplay(in: label.bounds, to: rep)
        let columns = (0..<rep.pixelsWide).filter { x in (0..<rep.pixelsHigh).contains { (rep.colorAt(x: x, y: $0)?.alphaComponent ?? 0) > 0.3 } }
        let scale = CGFloat(rep.pixelsWide) / label.bounds.width
        return try CGFloat(XCTUnwrap(columns.first)) / scale...CGFloat(XCTUnwrap(columns.last) + 1) / scale
    }
}
