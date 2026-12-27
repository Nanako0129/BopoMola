import AppKit

// SETTINGS-PROC-1 §1.1: the candidate bar's metrics, its glass and the settings window's sample bar, shared by the input method
// (the candidate panels) and the settings program (the tint preview on the 外觀 page). AppKit only.

/// The settings window's look, read by both programs: the frosted material is also the candidate glass before macOS 26.
public enum SettingsWindowStyle {
    /// The window's background material (Liquid Glass was too see-through; a flatter glass).
    /// `.popover` was picked by eye on the system's list, not measured; a device check passed.
    public static let backgroundMaterial: NSVisualEffectView.Material = .popover
}

/// Layout values of the candidate bar (docs/spec/macos-shell.md §8.2). The "Apple"
/// column was measured on 1x screenshots (1 px = 1 pt) of Apple Zhuyin, kept in main's scratchpad;
/// these are first values, to be corrected against our own screenshots.
public enum Metrics {
    /// docs/spec/macos-shell.md §8.2, "candidate bar": the view height (the corner radius is half the panel height). Measured
    /// 2026-10-08 in a light app at 1 px = 1 pt: Apple's bar is 30 pt rim to rim (lap-4; a-3 and la-3 only said
    /// "about 30"); at 30 ours drew 32 (msj-6, 4 pt above and below the 24 pt capsule against Apple's 3), so
    /// something about 1 pt wide shows outside the view on each side (inferred, cause not measured; possibly
    /// the window shadow). At 28 the same light window measured 30 rim to rim; a dark window (same day, forced
    /// appearance) matched Apple's height as well.
    public static let barHeight: CGFloat = 28
    /// docs/spec/macos-shell.md §8.2, "selection capsule": 24 pt tall (a-3, la-3), centred in the bar. The cell's own
    /// spacing and fonts are `CellMetrics` in ShanjieKit.
    public static let capsuleHeight = CellMetrics.capsuleHeight
    /// docs/spec/macos-shell.md §8.2: the capsule's left edge is about 3 pt from the bar's (a-3).
    public static let barInset: CGFloat = 3
    /// docs/spec/macos-shell.md §8.2, "cell pitch": 41 pt per single-character cell against a 37 pt capsule (a-3), so
    /// 4 pt between capsules.
    public static let cellSpacing: CGFloat = 4 - 2  // our unselected cells measured 2 pt wider apart than a-3 (s-7)

    // Expanded grid (docs/spec/macos-shell.md §8.1, §8.4). The grid constants below are first values for main's
    // on-device tuning against a-4; none was measured against a screenshot (docs/spec/macos-shell.md §8.2 and §8.4
    // hold no a-4 row-pitch or inset data). Column widths come from the cells (`GridLayout`).
    /// One grid row: the 24 pt capsule (docs/spec/macos-shell.md §8.2) plus a 4 pt gap, the bar's capsule spacing. Derived
    /// from those values, first value, not measured against a screenshot.
    public static let gridRowPitch: CGFloat = 28
    /// Top and bottom padding of the grid inside the glass, and its corner radius. Both are first values,
    /// not measured against a screenshot.
    public static let gridInset: CGFloat = 5
    public static let gridCornerRadius: CGFloat = 16
    /// Scroll indicator (a-4): a thin pill at the right edge, in a gutter beside the last column. The
    /// gutter's 9 pt is a first value, not measured against a screenshot.
    public static let scrollGutter: CGFloat = 9
    /// About 5 pt wide in a-4 (measured at 2x zoom); 3 was thinner than Apple's.
    public static let scrollThumbWidth: CGFloat = 5
    /// The thumb's shortest height, so a long list still leaves a visible pill: first value, not measured
    /// against a screenshot.
    public static let scrollThumbMinHeight: CGFloat = 12
    /// The collapsed bar's expand mark (a-3): a thin separator after the last cell, then a chevron;
    /// the area from the last cell to the bar's end is about 28 pt.
    public static let chevronArea: CGFloat = 28
    public static let chevronSeparatorHeight: CGFloat = 18
    public static let chevronPointSize: CGFloat = 11
    /// The separator sits 2 pt right of the chevron area's left edge (a-3 leaves a thin gap after the
    /// last cell's capsule), and the chevron 3 pt, so the chevron's ink is centred in the rest of the area.
    public static let chevronSeparatorInset: CGFloat = 2
    public static let chevronImageInset: CGFloat = 3
    /// The vertical panel's row separators (docs/spec/macos-shell.md §8.6, appearance round 1): one device pixel thick. Measured on
    /// Apple Zhuyin at 1x (1 px = 1 pt); the thickness at 2x is inferred, not measured.
    public static let separatorPixels: CGFloat = 1
    /// Their colour is the system's `separatorColor`, which follows light and dark. Apple's line measured about +12 brightness
    /// over its glass in dark mode (41 -> 53); ours was not compared with that number, and light mode was not measured at all.
    public static var separatorColor: NSColor { .separatorColor }
    /// docs/spec/macos-shell.md §8.4: a column widening while the grid is open, the system's default 0.2 s.
    public static let widenDuration: TimeInterval = 0.2
    /// bv.mov 420-438: about 0.3 s, system default timing (no custom curve).
    public static let expandDuration: TimeInterval = 0.3
    /// cv.mov 499-514 (Apple, 60 fps): the grid folds back into the bar in about 15 frames.
    public static let collapseDuration: TimeInterval = 0.25
}

/// The panels' glass: `NSGlassEffectView` from macOS 26, `FallbackGlass` before it (the macOS 14 port). The three properties
/// are the ones the panels set.
@MainActor
public protocol GlassSurface: NSView {
    var contentView: NSView? { get set }
    var cornerRadius: CGFloat { get set }
    var tintColor: NSColor? { get set }
}

@available(macOS 26, *)
extension NSGlassEffectView: GlassSurface {}

@MainActor
public func makeGlass() -> any GlassSurface {
    if #available(macOS 26, *) { return NSGlassEffectView() }
    return FallbackGlass(frame: .zero)
}

extension GlassSurface {
    /// Assigns what `GlassTint.Applier` decided: a colour, nil to remove, or nothing.
    public func apply(_ change: GlassTint.Change?) {
        switch change {
        case .set(let t)?: tintColor = NSColor(white: t.black ? 0 : 1, alpha: t.opacity)
        case .clear?: tintColor = nil
        case nil: break
        }
    }
}

/// Before macOS 26 (the macOS 14 port), in place of Liquid Glass: the frosted material the settings window uses
/// (`SettingsWindowStyle.backgroundMaterial`), rounded by a mask image, tinted by a colour view between the material and
/// the content. The content view is placed by its caller, as the panels already place the glass's. Not compared with the
/// macOS 26 look on a device.
public final class FallbackGlass: NSVisualEffectView, GlassSurface {
    private let tint = NSView()

    public override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        material = SettingsWindowStyle.backgroundMaterial
        blendingMode = .behindWindow
        state = .active
        tint.wantsLayer = true
        tint.layer?.cornerCurve = .circular
        tint.layer?.masksToBounds = true
        tint.frame = bounds
        tint.autoresizingMask = [.width, .height]
        addSubview(tint)
    }

    public required init?(coder: NSCoder) { fatalError("not used") }

    public var contentView: NSView? {
        didSet {
            guard contentView !== oldValue else { return }
            oldValue?.removeFromSuperview()
            if let contentView { addSubview(contentView) }
        }
    }

    public var cornerRadius: CGFloat = 0 {
        didSet {
            if cornerRadius != oldValue {
                maskImage = cornerRadius > 0 ? Self.mask(radius: cornerRadius) : nil
                tint.layer?.cornerRadius = cornerRadius
            }
        }
    }

    public var tintColor: NSColor? {
        didSet { tint.layer?.backgroundColor = tintColor?.cgColor }
    }

    /// A rounded rectangle that stretches in the middle and keeps `r` at the corners (`capInsets`).
    private static func mask(radius r: CGFloat) -> NSImage {
        let side = 2 * r + 1
        let image = NSImage(size: NSSize(width: side, height: side), flipped: false) { rect in
            NSColor.black.setFill()
            NSBezierPath(roundedRect: rect, xRadius: r, yRadius: r).fill()
            return true
        }
        image.capInsets = NSEdgeInsets(top: r, left: r, bottom: r, right: r)
        image.resizingMode = .stretch
        return image
    }
}

/// The glass capsule of the 英/中 hint, of the simplified output's on and off, and of what Return did with a marked word: one short line
/// in the candidate window's material (docs/spec/keys-and-composition.md §9.4). The panel in the input method owns the window; this
/// owns what is in it.
@MainActor
public final class HintCapsule {
    /// The candidate bar's height, so both read as the same material.
    public static let height = Metrics.barHeight
    /// The candidate's size (`CellMetrics.candidateFont`).
    static let font = CellMetrics.candidateFont
    /// Room on each side of the text field: `CellMetrics.trailing` 7 plus `Metrics.barInset` 3. Kept as it was on 2026-12-27, when the
    /// distance from the rim to the text measured the same, 14.5 pt, here and in the candidate window's one-line hint (macOS VM at 2x).
    static let sidePadding: CGFloat = 10

    public let glass = makeGlass()
    /// As tall as the capsule. `NSGlassEffectView` shrinks its glass to a content view that has a height of its own: with the text field
    /// itself in the glass the capsule was 20 pt tall instead of 28 and its bottom 4 pt too high (macOS VM, 2026-12-27). A plain view has
    /// none, like the candidate bar's `GridView`.
    let content = NSView()
    let label = NSTextField(labelWithString: "")

    public init() {
        label.font = Self.font
        label.alignment = .center
        content.addSubview(label)
        glass.contentView = content
        glass.cornerRadius = Self.height / 2
    }

    /// Puts `text` in the capsule. `size` is the capsule's; `textInset` is how far the text starts from its left edge, worked out from the
    /// text's own width, so it also holds for a text so short that the capsule is a circle around it.
    public func set(_ text: String) -> (size: NSSize, textInset: CGFloat) {
        label.stringValue = text
        let field = label.intrinsicContentSize
        let size = NSSize(width: max(ceil(field.width) + 2 * Self.sidePadding, Self.height), height: Self.height)
        content.frame = NSRect(origin: .zero, size: size)
        label.frame = NSRect(x: 0, y: (size.height - field.height) / 2, width: size.width, height: field.height)
        let textWidth = NSAttributedString(string: text, attributes: [.font: Self.font]).size().width
        return (size, (size.width - textWidth) / 2)
    }
}

/// The settings window's sample of the candidate bar (docs/spec/macos-shell.md §8.7): the same
/// glass, the same cells (`CandidateCells`), the same bar metrics, corner radius and tint decision
/// (`GlassTint.Applier`) as the real panel's collapsed bar. The real bar's expand chevron is left out
/// (the sample has nothing to expand). It follows its own effective appearance. The glass is its one
/// subview, as the glass cannot be its superclass before macOS 26.
@MainActor
public final class SampleCandidateBar: NSView {
    private let glass = makeGlass()
    private var applier = GlassTint.Applier()
    private var value = 0.0
    private let size: NSSize

    public init() {
        let row = GridView()
        let update = CandidateCells().update(candidates: ["善", "解", "輸入法"], notes: [nil, nil, nil], selected: 0, first: 0, columns: 0)
        var x = Metrics.barInset
        for cell in update.cells {
            cell.setFrameOrigin(NSPoint(x: x, y: (Metrics.barHeight - Metrics.capsuleHeight) / 2))
            row.addSubview(cell)
            x += cell.contentWidth + Metrics.cellSpacing
        }
        size = NSSize(width: x - Metrics.cellSpacing + Metrics.barInset, height: Metrics.barHeight)
        row.frame = NSRect(origin: .zero, size: size)
        super.init(frame: NSRect(origin: .zero, size: size))
        glass.frame = bounds
        glass.autoresizingMask = [.width, .height]
        glass.contentView = row
        glass.cornerRadius = size.height / 2
        // The panels blur what is behind their window; this bar has to blur what the settings window draws behind it. Liquid Glass
        // does so by itself.
        (glass as? FallbackGlass)?.blendingMode = .withinWindow
        addSubview(glass)
    }

    public required init?(coder: NSCoder) { fatalError("not used") }

    public override var intrinsicContentSize: NSSize { size }

    public func setTint(_ v: Double) {
        value = v
        glass.apply(applier.update(value: v, dark: GlassTint.isDark(effectiveAppearance)))
    }

    public override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        glass.apply(applier.update(value: value, dark: GlassTint.isDark(effectiveAppearance)))
    }
}

/// The glass's one content view. Flipped, so cells are placed from the top-left and a window that
/// grows downward leaves the first row where it was.
public final class GridView: NSView {
    public override var isFlipped: Bool { true }
}

