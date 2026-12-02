import CompanionCore
import SwiftUI

// MARK: - Pill Observable State

@MainActor
final class PillState: ObservableObject {
    @Published var content = PillContent(mode: .agent, label: "theuth", recording: false)
    @Published var features = AudioFeatures.zero
    @Published var isTyping = false
    @Published var typingText = ""
    @Published var typingPlaceholder = "Ask theuth…"
    @Published var focusToken = 0

    let engine = WaveformEngine()

    var onTypingSubmit: ((String) -> Void)?
    var onTypingCancel: (() -> Void)?
}

// MARK: - Pill View

/// Bottom-centre floating waveform pill content (Dialogue WaveformPillView ported to theuth colours).
struct PillView: View {
    @ObservedObject var state: PillState
    /// Non-nil in headless snapshot rendering (`ImageRenderer`) so a deterministic waveform frame renders without a live clock.
    var staticDisplacements: [CGFloat]? = nil
    @FocusState private var typingFocused: Bool

    var body: some View {
        VStack(spacing: 10) {
            if let error = state.content.error, !error.isEmpty {
                errorRow(error)
            } else {
                WaveformPillView(
                    engine: state.engine,
                    features: state.features,
                    isRecording: state.content.recording,
                    staticDisplacements: staticDisplacements
                )

                if !state.content.label.isEmpty {
                    modeLabel(mode: state.content.mode, text: state.content.label)
                        .transition(.opacity)
                }

                if !state.content.finals.isEmpty || !state.content.partial.isEmpty {
                    transcriptBubble(finals: state.content.finals, partial: state.content.partial)
                        .transition(.opacity)
                }

                if let status = state.content.status, !status.isEmpty {
                    statusLine(status)
                        .transition(.opacity)
                }

                if state.isTyping {
                    typingField
                        .transition(.opacity)
                }
            }
        }
        .padding(24)
        .animation(.easeInOut(duration: 0.15), value: state.content.error)
        .animation(.easeInOut(duration: 0.15), value: state.content.finals.isEmpty && state.content.partial.isEmpty)
        .animation(.easeInOut(duration: 0.15), value: state.isTyping)
    }

    // MARK: - Subviews

    private func errorRow(_ message: String) -> some View {
        HStack(spacing: 6) {
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 14))
                .foregroundStyle(.orange)
            Text(message)
                .font(.system(size: 12, weight: .medium, design: .rounded))
                .foregroundStyle(.primary.opacity(0.9))
                .multilineTextAlignment(.leading)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .frame(maxWidth: 320)
        .background {
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .fill(.regularMaterial)
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(Color.orange.opacity(0.1))
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(Color.orange.opacity(0.25), lineWidth: 0.5)
                )
        }
    }

    private func modeLabel(mode: PillMode, text: String) -> some View {
        HStack(spacing: 5) {
            Image(systemName: Self.symbol(for: mode))
                .font(.caption2)
            Text(text)
                .font(.caption2.weight(.medium))
                .lineLimit(1)
        }
        .foregroundStyle(.secondary)
        .padding(.horizontal, 10)
        .padding(.vertical, 4)
        .background(.regularMaterial, in: Capsule(style: .continuous))
        .overlay(
            Capsule(style: .continuous)
                .strokeBorder(Color.separator.opacity(0.6), lineWidth: 0.5)
        )
    }

    private func transcriptBubble(finals: String, partial: String) -> some View {
        let separator: String = {
            guard !finals.isEmpty, !partial.isEmpty else { return "" }
            if finals.last?.isWhitespace == true || partial.first?.isWhitespace == true { return "" }
            return " "
        }()

        return (
            Text(finals).foregroundColor(.primary)
            + Text(separator)
            + Text(partial).foregroundColor(.tertiary)
        )
        .font(.system(size: 13, weight: .regular, design: .rounded))
        .multilineTextAlignment(.center)
        .lineLimit(6)
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        .frame(maxWidth: 300)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(Color.separator.opacity(0.6), lineWidth: 0.5)
        )
    }

    private func statusLine(_ status: String) -> some View {
        Text(status)
            .font(.caption)
            .foregroundStyle(.secondary)
            .lineLimit(2)
            .multilineTextAlignment(.center)
            .padding(.horizontal, 10)
            .padding(.vertical, 3)
            .background(.regularMaterial, in: Capsule(style: .continuous))
    }

    private var typingField: some View {
        HStack(spacing: 6) {
            if staticDisplacements != nil {
                // Pure SwiftUI stand-in for `ImageRenderer` snapshots (AppKit `TextField` cannot render off-screen).
                let isEmpty = state.typingText.isEmpty
                HStack(spacing: 1) {
                    Text(isEmpty ? state.typingPlaceholder : state.typingText)
                        .font(.system(size: 13, weight: .regular, design: .rounded))
                        .foregroundColor(isEmpty ? .tertiary : .primary)
                        .lineLimit(1)
                    if !isEmpty {
                        Rectangle()
                            .fill(Color.accentColor)
                            .frame(width: 1.5, height: 14)
                    }
                    Spacer(minLength: 0)
                }
            } else {
                TextField(state.typingPlaceholder, text: $state.typingText)
                    .textFieldStyle(.plain)
                    .font(.system(size: 13, weight: .regular, design: .rounded))
                    .focused($typingFocused)
                    .onSubmit {
                        state.onTypingSubmit?(state.typingText)
                    }
                    .onExitCommand {
                        state.onTypingCancel?()
                    }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .frame(width: 280)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder((typingFocused || staticDisplacements != nil) ? Color.accentColor.opacity(0.85) : Color.separator, lineWidth: 1)
        )
        .onAppear {
            DispatchQueue.main.async { typingFocused = true }
        }
        .onChange(of: state.focusToken) { _, _ in
            DispatchQueue.main.async { typingFocused = true }
        }
    }

    static func symbol(for mode: PillMode) -> String {
        switch mode {
        case .dictation: return "text.cursor"
        case .agent: return "sparkles"
        case .point: return "hand.point.up.left"
        }
    }
}

// MARK: - Waveform Pill Capsule (180×28)

/// The 180×28 capsule with a single 56-point physics-driven waveform line at 60 fps.
struct WaveformPillView: View {
    let engine: WaveformEngine
    var features: AudioFeatures
    var isRecording: Bool
    var staticDisplacements: [CGFloat]? = nil

    @Environment(\.colorScheme) private var colorScheme

    static let pillWidth: CGFloat = 180
    static let pillHeight: CGFloat = 28

    private var isDark: Bool { colorScheme == .dark }

    var body: some View {
        if let fixed = staticDisplacements {
            capsule(displacements: fixed)
        } else {
            TimelineView(.animation(minimumInterval: 1.0 / 60.0, paused: false)) { timeline in
                let _ = engine.update(
                    features: features,
                    isRecording: isRecording,
                    time: timeline.date.timeIntervalSinceReferenceDate
                )
                let displacements = engine.displacements(
                    pointCount: WaveConst.pointCount,
                    maxDisplacement: max(0, Self.pillHeight / 2 - 3)
                )
                capsule(displacements: displacements)
            }
        }
    }

    private func capsule(displacements: [CGFloat]) -> some View {
        ZStack {
            Capsule(style: .continuous)
                .fill(PillPalette.fill(isDark: isDark))

            WaveformLineLayer(displacements: displacements, isDark: isDark)
                .padding(.horizontal, 4)
        }
        .frame(width: Self.pillWidth, height: Self.pillHeight)
        .clipShape(Capsule(style: .continuous))
        .shadow(color: .black.opacity(isDark ? 0.34 : 0.20), radius: 24, x: 0, y: 14)
        .shadow(color: .black.opacity(isDark ? 0.16 : 0.08), radius: 6, x: 0, y: 2)
    }
}

// MARK: - Waveform Line Layer (Canvas)

/// Canvas-drawn single-line quadratic Bezier waveform with Egyptian blue glow pass.
struct WaveformLineLayer: View {
    let displacements: [CGFloat]
    let isDark: Bool

    var body: some View {
        Canvas { context, size in
            guard size.width > 1, size.height > 1, displacements.count >= 3 else { return }

            let centerY = size.height * 0.5
            let pointCount = displacements.count
            var points: [CGPoint] = []
            points.reserveCapacity(pointCount)
            for i in 0..<pointCount {
                let x = (CGFloat(i) / CGFloat(pointCount - 1)) * size.width
                points.append(CGPoint(x: x, y: centerY + displacements[i]))
            }

            var path = Path()
            path.move(to: points[0])
            for i in 1..<(pointCount - 1) {
                let mid = CGPoint(
                    x: (points[i].x + points[i + 1].x) / 2,
                    y: (points[i].y + points[i + 1].y) / 2
                )
                path.addQuadCurve(to: mid, control: points[i])
            }
            path.addLine(to: points[pointCount - 1])

            let lineWidth: CGFloat = isDark ? 1.9 : 1.5
            let glowWidth: CGFloat = isDark ? 2.8 : 2.0
            let glowColor = PillPalette.glow(isDark: isDark)
            let waveColor = PillPalette.line(isDark: isDark)

            context.stroke(
                path,
                with: .color(glowColor),
                style: StrokeStyle(lineWidth: glowWidth, lineCap: .round, lineJoin: .round)
            )
            context.stroke(
                path,
                with: .color(waveColor),
                style: StrokeStyle(lineWidth: lineWidth, lineCap: .round, lineJoin: .round)
            )
        }
    }
}
