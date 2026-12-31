import AppKit
import ShanjieSettingsKit

/// A plain filled view (scroll thumb, separator). The colour is resolved in `updateLayer`, which
/// AppKit calls again when the effective appearance changes, so a dynamic colour follows light/dark
/// while the panel is open.
public final class FilledView: NSView {
    private let color: NSColor

    public init(frame: NSRect, color: NSColor, cornerRadius: CGFloat = 0) {
        self.color = color
        super.init(frame: frame)
        wantsLayer = true
        layer?.cornerRadius = cornerRadius
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    public override var wantsUpdateLayer: Bool { true }
    public override func updateLayer() { layer?.backgroundColor = color.cgColor }
}

/// The collapsed bar's expand mark (docs/spec/macos-shell.md §8.5): a separator line and a chevron, both secondary, at the bar's right end.
/// Display only: the bar expands with the down arrow; a click on it does nothing.
///
/// The two views are made once and only moved. For every `NSImageView` that was shown in a visible window AppKit keeps four
/// `NSKeyValueDependency` records (about 0.6 KB) after the image view itself is gone (macOS 26.6.2 and 27.2.1), and the bar is laid out on
/// nearly every key: a new image view each time grew the process for as long as it ran.
@MainActor
public final class BarMark {
    private let line = FilledView(frame: .zero, color: .separatorColor)
    private let chevron: NSImageView?

    public init() {
        let config = NSImage.SymbolConfiguration(pointSize: Metrics.chevronPointSize, weight: .medium)
        chevron = NSImage(systemSymbolName: "chevron.down", accessibilityDescription: nil)?.withSymbolConfiguration(config).map { NSImageView(image: $0) }
        chevron?.contentTintColor = .tertiaryLabelColor  // h-3: secondary and semibold were brighter than a-3
        // Decoration, so not for VoiceOver (docs/spec/macos-shell.md §8.8). The image view's cell is an element of its own.
        chevron?.setAccessibilityElement(false)
        chevron?.cell?.setAccessibilityElement(false)
    }

    /// The mark's views, placed for a bar of `barSize`: the same objects every time.
    public func views(barSize: NSSize) -> [NSView] {
        let left = barSize.width - Metrics.chevronArea
        move(line, to: NSRect(x: left + Metrics.chevronSeparatorInset, y: ((barSize.height - Metrics.chevronSeparatorHeight) / 2).rounded(),
                              width: 1, height: Metrics.chevronSeparatorHeight))
        guard let chevron else { return [line] }
        move(chevron, to: NSRect(x: left + Metrics.chevronImageInset, y: 0, width: Metrics.chevronArea - Metrics.chevronImageInset, height: barSize.height))
        return [line, chevron]
    }

    private func move(_ view: NSView, to frame: NSRect) {
        if view.frame != frame { view.frame = frame }
    }
}

/// The chevron/separator or scroll thumb views of the open panel (docs/spec/macos-shell.md §8.5). Every view that
/// `replace` or `flush` puts into the row is tracked until the next `replace` or `clear` removes it,
/// whichever path added it: at the start of a show, or when a running animation ends.
@MainActor
public final class DecorSet {
    private var views: [NSView] = []
    private var pending: [NSView] = []

    public init() {}

    /// Removes the current views and installs `new`: straight into `row`, or held back for `flush`. A view that is in both stays in
    /// `row` untouched (the bar's mark, on every key), unless `new` is held back.
    public func replace(with new: [NSView], deferred: Bool, in row: NSView) {
        if deferred {
            clear()
            pending = new
            return
        }
        views.forEach { old in if !new.contains(where: { $0 === old }) { old.removeFromSuperview() } }
        new.forEach { if $0.superview !== row { row.addSubview($0) } }
        views = new
        pending = []
    }

    /// The end of an animation: adds the held-back views. Views already in `row` stay tracked.
    public func flush(into row: NSView) {
        pending.forEach { row.addSubview($0) }
        views += pending
        pending = []
    }

    public func clear() {
        views.forEach { $0.removeFromSuperview() }
        views = []
        pending = []
    }
}
