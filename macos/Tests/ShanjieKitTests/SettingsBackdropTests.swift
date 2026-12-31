import AppKit
import ShanjieSettingsKit
import XCTest

/// docs/spec/macos-shell.md §9.1: the settings window's right column is opaque from the title bar down, the sidebar stays glass.
@MainActor
final class SettingsBackdropTests: XCTestCase {
    private let sidebar = SettingsLayout.sidebarWidth
    private let size = NSSize(width: SettingsLayout.sidebarWidth + SettingsLayout.formWidth, height: SettingsLayout.preferredHeight)

    private func laidOut(_ appearance: NSAppearance.Name) -> SettingsBackdrop {
        let v = SettingsBackdrop(sidebarWidth: sidebar)
        v.appearance = NSAppearance(named: appearance)
        v.frame = NSRect(origin: .zero, size: size)
        v.layoutSubtreeIfNeeded()
        return v
    }

    func testTheSheetCoversEverythingRightOfTheSidebarAndNothingOfIt() {
        let v = laidOut(.aqua)
        XCTAssertEqual(v.sheet.frame, NSRect(x: sidebar, y: 0, width: size.width - sidebar, height: size.height))
        XCTAssertEqual(v.glass.frame, v.bounds)
        XCTAssertEqual(v.glass.blendingMode, .behindWindow)
    }

    /// Drawn pixels, not the colour asked for: every corner of the sheet is fully opaque in both appearances, and the fill
    /// follows the appearance (light brighter than dark).
    func testTheSheetDrawsOpaqueInBothAppearances() throws {
        var brightness: [CGFloat] = []
        for name in [NSAppearance.Name.aqua, .darkAqua] {
            // Kept until the last pixel is read: the appearance is set on it, and a view does not own its superview.
            let backdrop = laidOut(name)
            defer { withExtendedLifetime(backdrop) {} }
            let sheet = backdrop.sheet
            let rep = try XCTUnwrap(sheet.bitmapImageRepForCachingDisplay(in: sheet.bounds))
            sheet.cacheDisplay(in: sheet.bounds, to: rep)
            for (x, y) in [(0, 0), (rep.pixelsWide - 1, 0), (0, rep.pixelsHigh - 1), (rep.pixelsWide - 1, rep.pixelsHigh - 1)] {
                let c = try XCTUnwrap(rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB))
                XCTAssertEqual(c.alphaComponent, 1, "\(name.rawValue) (\(x), \(y))")
            }
            brightness.append(try XCTUnwrap(rep.colorAt(x: 10, y: 10)?.usingColorSpace(.sRGB)).brightnessComponent)
        }
        XCTAssertGreaterThan(brightness[0], brightness[1])
    }
}
