import AppKit

/// docs/spec/macos-shell.md §8.3: which of the line rectangles a client reports can place a panel, and how many of its indexes are asked for one.
/// Pure (no client, no NSScreen), so it is testable without either. Coordinates are AppKit's (origin bottom-left, y up).
public enum LineRect {
    /// How far outside every screen a line may start and still be used: a window dragged partly off an edge. A guess, not measured.
    public static let screenTolerance: CGFloat = 64
    /// The most indexes asked for one rectangle; each is a synchronous IPC on the key path. A guess, not measured.
    public static let maxIndexes = 4

    /// `rect` when a panel can be placed by it, else `nil`. AppKit raises on a window frame that is not finite. A width of 0 is a normal
    /// insertion point. `screens`: every screen's full frame; with none, that check is left out.
    public static func usable(_ rect: NSRect, screens: [NSRect]) -> NSRect? {
        // `size.width`, not `width`, which hides a negative one (the height too).
        guard [rect.origin.x, rect.origin.y, rect.size.width, rect.size.height].allSatisfy(\.isFinite),
              rect.origin != .zero,  // what a client without an answer leaves untouched
              rect.size.width >= 0, rect.size.height >= 1 else { return nil }
        // `NSRect.infinite` is made of finite numbers; only its origin, far from every screen, gives it away. The bounds are closed, unlike
        // `NSRect.contains`: a caret at the right edge has x == maxX.
        guard screens.isEmpty || screens.contains(where: { screen in
            let near = screen.insetBy(dx: -screenTolerance, dy: -screenTolerance)
            return (near.minX...near.maxX).contains(rect.origin.x) && (near.minY...near.maxY).contains(rect.origin.y)
        }) else { return nil }
        return rect
    }

    /// The indexes to ask, in order, within marked text of `length` UTF-16 units: the character before the cursor and back from there, at most
    /// `maxIndexes`, the last one always 0 (the start of the composition, the likeliest to be laid out already).
    public static func indexes(cursor: Int, length: Int) -> [Int] {
        guard length > 0 else { return [] }
        let start = min(max(cursor - 1, 0), length - 1)
        let near = (0..<(maxIndexes - 1)).map { start - $0 }.filter { $0 >= 0 }
        return near.last == 0 ? near : near + [0]
    }

    /// The first usable rectangle `ask` gives for `indexes`; nothing is asked after it.
    public static func first(cursor: Int, length: Int, screens: [NSRect], ask: (Int) -> NSRect) -> NSRect? {
        for index in indexes(cursor: cursor, length: length) {
            if let rect = usable(ask(index), screens: screens) { return rect }
        }
        return nil
    }
}
