import ShanjieSettingsKit
import SwiftUI

// The tint slider's preview (docs/spec/macos-shell.md §8.7): the sample candidate bar over something to see through it. The
// page itself is one plain colour, on which the glass and its tint hardly show.

/// What is drawn behind the sample bar. Kept by the view only: not a setting, so it is neither stored nor sent to the input method.
private enum PreviewBackdrop: String, CaseIterable {
    case text = "文字"
    case colours = "色塊"
    case grid = "格線"
}

/// Looks of the preview, all first values picked by eye.
private enum PreviewMetrics {
    /// Room for two lines of text above the 28 pt bar and two below, so the bar is seen covering part of a page.
    static let height: CGFloat = 104
    /// Close to the grouped form's own cards, so the preview reads as an inset of its card.
    static let cornerRadius: CGFloat = 8
    /// The system's body size: what a candidate window covers in most apps.
    static let fontSize: CGFloat = 13
    /// Five lines of 13 pt text (16 pt each) then fill the height, and the middle one lies right under the bar.
    static let lineSpacing: CGFloat = 5
    /// A page margin on both sides: the text stays clear of the rounded corners. `MenuText.tintPreviewLines` fit between them.
    static let textInset: CGFloat = 10
    /// Trailing fade start near the right margin so wider/bold system glyphs soften instead of hard-clipping mid-character.
    static let textFadeStart: CGFloat = 0.96
    /// Over the page colour: soft in light and dark, still strong enough to tint the glass.
    static let colourOpacity = 0.6
    /// Two circles whose edges run under the bar: a hard edge shows the glass's blur, which a gradient alone does not.
    static let circleDiameter: CGFloat = 72
    static let circleOffset = CGSize(width: 58, height: 14)
    /// Under the bar's 28 pt height, so a line always crosses it. Closer, thinner lines (12 pt apart, 1 pt) blurred into one even
    /// tone behind the glass and showed nothing.
    static let gridStep: CGFloat = 20
    static let gridLineWidth: CGFloat = 2
    static let gridOpacity = 0.5
    /// Close enough for the control to read as part of the preview, not as a row of its own.
    static let controlSpacing: CGFloat = 8
}

struct TintPreview: View {
    let value: Double
    @State private var backdrop = PreviewBackdrop.text

    var body: some View {
        VStack(spacing: PreviewMetrics.controlSpacing) {
            ZStack {
                // Clipped by itself: a clip around the bar as well could cut the glass off from what is behind it.
                BackdropView(kind: backdrop)
                    .frame(maxWidth: .infinity)
                    .frame(height: PreviewMetrics.height)
                    .clipShape(RoundedRectangle(cornerRadius: PreviewMetrics.cornerRadius, style: .continuous))
                    .accessibilityHidden(true)
                // Its own size: a view from AppKit otherwise takes all the space the background has.
                SampleBar(value: value).fixedSize()
            }
            Picker("預覽背景", selection: $backdrop) {
                ForEach(PreviewBackdrop.allCases, id: \.self) { Text(verbatim: $0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            .controlSize(.small)
            .labelsHidden()
            .fixedSize()
        }
        .frame(maxWidth: .infinity)
    }
}

/// `SampleCandidateBar` in SwiftUI; the slider value goes in on every update, so it follows a drag.
private struct SampleBar: NSViewRepresentable {
    let value: Double

    func makeNSView(context: Context) -> SampleCandidateBar { SampleCandidateBar() }
    func updateNSView(_ bar: SampleCandidateBar, context: Context) { bar.setTint(value) }
}

/// Drawn with system colours only, so each one follows light and dark.
private struct BackdropView: View {
    let kind: PreviewBackdrop

    var body: some View {
        Color(nsColor: .textBackgroundColor).overlay(alignment: .leading) {
            switch kind {
            case .text:
                VStack(alignment: .leading, spacing: PreviewMetrics.lineSpacing) {
                    ForEach(MenuText.tintPreviewLines, id: \.self) { Text(verbatim: $0).font(.system(size: PreviewMetrics.fontSize)).lineLimit(1) }
                }
                .padding(.horizontal, PreviewMetrics.textInset)
                .frame(maxWidth: .infinity, alignment: .leading)
                .mask(
                    LinearGradient(
                        stops: [
                            .init(color: .black, location: 0),
                            .init(color: .black, location: PreviewMetrics.textFadeStart),
                            .init(color: .clear, location: 1),
                        ],
                        startPoint: .leading,
                        endPoint: .trailing
                    )
                )
            case .colours:
                ZStack {
                    // Fills the space, so the circles are placed from its centre.
                    LinearGradient(colors: [.teal, .blue, .purple, .pink, .orange], startPoint: .topLeading, endPoint: .bottomTrailing)
                    Circle().fill(.yellow).frame(width: PreviewMetrics.circleDiameter)
                        .offset(x: -PreviewMetrics.circleOffset.width, y: PreviewMetrics.circleOffset.height)
                    Circle().fill(.green).frame(width: PreviewMetrics.circleDiameter)
                        .offset(x: PreviewMetrics.circleOffset.width, y: -PreviewMetrics.circleOffset.height)
                }
                .opacity(PreviewMetrics.colourOpacity)
            case .grid:
                GridLines(step: PreviewMetrics.gridStep).stroke(Color.primary.opacity(PreviewMetrics.gridOpacity), lineWidth: PreviewMetrics.gridLineWidth)
            }
        }
    }
}

private struct GridLines: Shape {
    let step: CGFloat

    /// Measured from the centre, so the lines sit the same way under the bar at every width.
    func path(in rect: CGRect) -> Path {
        var p = Path()
        for x in stride(from: rect.midX.truncatingRemainder(dividingBy: step), through: rect.maxX, by: step) {
            p.move(to: CGPoint(x: x, y: rect.minY)); p.addLine(to: CGPoint(x: x, y: rect.maxY))
        }
        for y in stride(from: rect.midY.truncatingRemainder(dividingBy: step), through: rect.maxY, by: step) {
            p.move(to: CGPoint(x: rect.minX, y: y)); p.addLine(to: CGPoint(x: rect.maxX, y: y))
        }
        return p
    }
}
