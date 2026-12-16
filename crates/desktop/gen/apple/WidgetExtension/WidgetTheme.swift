import SwiftUI
import WidgetKit

/// theuth warm-ink-on-bone / soot-and-bone palette (`crates/desktop/ui/src/styles.css` & `ShareSheetView.swift`)
/// adapted for all WidgetKit rendering modes: `.fullColor`, `.accented` (tinted / Liquid Glass), and `.vibrant` (Lock Screen).
public struct WidgetTheme {
    public let colorScheme: ColorScheme
    public let renderingMode: WidgetRenderingMode

    public init(colorScheme: ColorScheme, renderingMode: WidgetRenderingMode) {
        self.colorScheme = colorScheme
        self.renderingMode = renderingMode
    }

    public var isFullColor: Bool { renderingMode == .fullColor }
    public var isAccented: Bool { renderingMode == .accented }
    public var isVibrant: Bool { renderingMode == .vibrant }

    // Surfaces (only painted in fullColor; accented/vibrant let iOS supply tint/glass/vibrancy).
    public var bgSurface: Color {
        colorScheme == .dark ? Color(hex: 0x161310) : Color(hex: 0xF1E7D7)
    }

    public var bgElevated: Color {
        if !isFullColor { return Color.primary.opacity(0.10) }
        return colorScheme == .dark ? Color(hex: 0x221D17) : Color(hex: 0xFAF4EA)
    }

    public var bgPill: Color {
        if !isFullColor { return Color.primary.opacity(0.12) }
        return colorScheme == .dark ? Color(hex: 0x2A241C) : Color(hex: 0xE2D4BC)
    }

    public var border: Color {
        if !isFullColor { return Color.primary.opacity(0.18) }
        return colorScheme == .dark ? Color(hex: 0x342D24) : Color(hex: 0xCFC0A4)
    }

    // Ink hierarchy
    public var fgPrimary: Color {
        if !isFullColor { return .primary }
        return colorScheme == .dark ? Color(hex: 0xE8DCC8) : Color(hex: 0x1A1612)
    }

    public var fgSecondary: Color {
        if !isFullColor { return .secondary }
        return colorScheme == .dark ? Color(hex: 0xC9B89A) : Color(hex: 0x6B5E4F)
    }

    public var fgTertiary: Color {
        if !isFullColor { return Color.primary.opacity(0.55) }
        return colorScheme == .dark ? Color(hex: 0x9A8B72) : Color(hex: 0x8F7F6A)
    }

    // Mineral accents (Egyptian blue, malachite, warm amber, carnelian)
    public var accent: Color {
        if !isFullColor { return .primary }
        return colorScheme == .dark ? Color(hex: 0x52A2CC) : Color(hex: 0x1D5F82)
    }

    public var success: Color {
        if !isFullColor { return .primary }
        return colorScheme == .dark ? Color(hex: 0x4F9C7C) : Color(hex: 0x265C47)
    }

    public var warning: Color {
        if !isFullColor { return .primary }
        return colorScheme == .dark ? Color(hex: 0xD99A2B) : Color(hex: 0xA86B14)
    }

    public var danger: Color {
        if !isFullColor { return .primary }
        return colorScheme == .dark ? Color(hex: 0xD95038) : Color(hex: 0x8F2F1F)
    }

    public var staleForeground: Color {
        if !isFullColor { return .secondary }
        return colorScheme == .dark ? Color(hex: 0xC99A4E) : Color(hex: 0x8A5D18)
    }

    public var staleBackground: Color {
        if !isFullColor { return Color.primary.opacity(0.08) }
        return staleForeground.opacity(colorScheme == .dark ? 0.14 : 0.12)
    }

    public func color(for tone: WidgetTone) -> Color {
        switch tone {
        case .default: return fgPrimary
        case .muted: return fgSecondary
        case .accent: return accent
        case .success: return success
        case .warning: return warning
        case .danger: return danger
        }
    }

    public func isAccentable(tone: WidgetTone) -> Bool {
        switch tone {
        case .accent, .success, .warning, .danger:
            return true
        case .default, .muted:
            return false
        }
    }

    /// Subtle linear surface wash for full-color mode so cards feel tactile without harsh gradients.
    @ViewBuilder
    public var containerBackgroundView: some View {
        if isFullColor {
            LinearGradient(
                colors: colorScheme == .dark
                    ? [Color(hex: 0x1A1612), Color(hex: 0x12100E)]
                    : [Color(hex: 0xF5EDE0), Color(hex: 0xE8DCC8)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
        } else {
            Color.clear
        }
    }
}

private extension Color {
    init(hex: UInt32) {
        let r = Double((hex >> 16) & 0xFF) / 255.0
        let g = Double((hex >> 8) & 0xFF) / 255.0
        let b = Double(hex & 0xFF) / 255.0
        self.init(.sRGB, red: r, green: g, blue: b, opacity: 1.0)
    }
}

/// Vector Theta moon mark matching `assets/brand/theta-mark-{light,dark}.svg` and `ShareSheetView.swift`.
public struct WidgetThetaMark: View {
    public let ringColor: Color
    public let barColor: Color
    public var size: CGFloat = 12

    public init(ringColor: Color, barColor: Color, size: CGFloat = 12) {
        self.ringColor = ringColor
        self.barColor = barColor
        self.size = size
    }

    public var body: some View {
        Canvas { ctx, sz in
            let scale = min(sz.width, sz.height) / 92.0
            func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint {
                CGPoint(x: (x - 14.0) * scale, y: (y - 14.0) * scale)
            }
            var ring = Path()
            let outerR = 42.0 * scale
            let outerC = pt(60, 60)
            ring.addEllipse(in: CGRect(x: outerC.x - outerR, y: outerC.y - outerR, width: outerR * 2, height: outerR * 2))
            let innerR = 37.0 * scale
            let innerC = pt(64, 60)
            ring.addEllipse(in: CGRect(x: innerC.x - innerR, y: innerC.y - innerR, width: innerR * 2, height: innerR * 2))
            ctx.fill(ring, with: .color(ringColor), style: FillStyle(eoFill: true))

            var bar = Path()
            bar.move(to: pt(24, 56.5))
            bar.addLine(to: pt(86, 56.5))
            bar.addLine(to: pt(101, 60))
            bar.addLine(to: pt(86, 63.5))
            bar.addLine(to: pt(24, 63.5))
            bar.closeSubpath()
            ctx.fill(bar, with: .color(barColor))
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

public extension View {
    /// Conditionally mark a view as accentable in WidgetKit `.accented` (tinted / Liquid Glass) mode.
    @ViewBuilder
    func widgetAccentableIf(_ condition: Bool) -> some View {
        if condition {
            self.widgetAccentable()
        } else {
            self
        }
    }
}
