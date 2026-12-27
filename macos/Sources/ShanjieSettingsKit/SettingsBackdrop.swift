import AppKit

/// What the settings window's content sits on (docs/spec/macos-shell.md §9.1): the frosted glass over the whole window, and an
/// opaque sheet over everything right of the sidebar, title bar included, as in System Settings. On a low-density display the text
/// behind the window showed through the glass and made the form hard to read.
@MainActor
public final class SettingsBackdrop: NSView {
    public let glass = NSVisualEffectView()
    /// The opaque column. An `NSBox` because its fill follows the appearance on its own; a layer's `CGColor` would not.
    public let sheet = NSBox()

    public init(sidebarWidth: CGFloat) {
        super.init(frame: .zero)
        glass.material = SettingsWindowStyle.backgroundMaterial
        glass.blendingMode = .behindWindow
        glass.state = .active
        sheet.boxType = .custom
        sheet.titlePosition = .noTitle
        sheet.borderWidth = 0
        sheet.cornerRadius = 0
        // The system's own window background, the colour an ordinary window has behind a form.
        sheet.fillColor = .windowBackgroundColor
        for (v, leading) in [(glass, 0), (sheet, sidebarWidth)] as [(NSView, CGFloat)] {
            v.translatesAutoresizingMaskIntoConstraints = false
            addSubview(v)
            NSLayoutConstraint.activate([
                v.leadingAnchor.constraint(equalTo: leadingAnchor, constant: leading), v.trailingAnchor.constraint(equalTo: trailingAnchor),
                v.topAnchor.constraint(equalTo: topAnchor), v.bottomAnchor.constraint(equalTo: bottomAnchor),
            ])
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not used") }
}
