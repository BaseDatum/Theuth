import ActivityKit
import AppIntents
import SwiftUI
import WidgetKit

/// The audio Live Activity's presentations: Dynamic Island (compact, minimal, expanded) and the
/// Lock Screen / banner card. The app starts, updates and ends it (`LiveAudioActivityBridge.swift`).
public struct TheuthAudioLiveActivity: Widget {
    public init() {}

    public var body: some WidgetConfiguration {
        ActivityConfiguration(for: TheuthAudioActivityAttributes.self) { context in
            LiveAudioLockScreenView(state: context.state, isStale: context.isStale)
                .activityBackgroundTint(LiveAudioPalette.surface)
                .activitySystemActionForegroundColor(LiveAudioPalette.bone)
                .widgetURL(LiveAudioActivityModel.deepLink(sessionId: context.state.sessionId))
        } dynamicIsland: { context in
            let state = context.state
            let stale = context.isStale
            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    LiveAudioIcon(size: 44)
                        .padding(.leading, 4)
                }
                DynamicIslandExpandedRegion(.trailing) {
                    LiveAudioElapsed(state: state, isStale: stale, font: .system(size: 15, weight: .medium, design: .monospaced))
                        .frame(maxWidth: 64, alignment: .trailing)
                        .padding(.trailing, 4)
                }
                DynamicIslandExpandedRegion(.center) {
                    LiveAudioHeadline(state: state, isStale: stale, titleColor: LiveAudioPalette.boneDim)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    if !stale {
                        LiveAudioStopButton()
                            .padding(.top, 4)
                    }
                }
            } compactLeading: {
                LiveAudioIcon(size: 22)
            } compactTrailing: {
                LiveAudioElapsed(state: state, isStale: stale, font: .system(size: 13, weight: .medium, design: .monospaced))
                    .frame(width: 42, alignment: .trailing)
            } minimal: {
                LiveAudioIcon(size: 22)
            }
            .widgetURL(LiveAudioActivityModel.deepLink(sessionId: state.sessionId))
            .keylineTint(LiveAudioPalette.carnelian)
        }
    }
}

/// theuth's soot-and-bone palette (`WidgetTheme.swift`, `ui/src/styles.css`). The island is always
/// black, so the activity is drawn dark everywhere.
enum LiveAudioPalette {
    static let surface = Color(red: 0x16 / 255, green: 0x13 / 255, blue: 0x10 / 255)
    static let pill = Color(red: 0x2A / 255, green: 0x24 / 255, blue: 0x1C / 255)
    static let bone = Color(red: 0xE8 / 255, green: 0xDC / 255, blue: 0xC8 / 255)
    static let boneDim = Color(red: 0xC9 / 255, green: 0xB8 / 255, blue: 0x9A / 255)
    static let ink3 = Color(red: 0x9A / 255, green: 0x8B / 255, blue: 0x72 / 255)
    static let carnelian = Color(red: 0xD9 / 255, green: 0x50 / 255, blue: 0x38 / 255)
}

/// The app icon artwork (`LiveActivityAssets.xcassets/TheuthLiveIcon`, a copy of the AppIcon).
struct LiveAudioIcon: View {
    let size: CGFloat

    var body: some View {
        Image("TheuthLiveIcon")
            .resizable()
            .interpolation(.high)
            .aspectRatio(contentMode: .fit)
            .frame(width: size, height: size)
            .clipShape(RoundedRectangle(cornerRadius: size * 0.225, style: .continuous))
            .accessibilityLabel("theuth")
    }
}

/// Elapsed time since the session started, ticking on its own (`Text(timerInterval:)`): the app
/// sends no per-second updates.
struct LiveAudioElapsed: View {
    let state: TheuthAudioActivityAttributes.ContentState
    let isStale: Bool
    let font: Font

    var body: some View {
        Group {
            if isStale {
                Image(systemName: "stop.fill")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(LiveAudioPalette.ink3)
            } else {
                Text(timerInterval: state.startedAt...Date.distantFuture, countsDown: false, showsHours: true)
                    .font(font)
                    .monospacedDigit()
                    .multilineTextAlignment(.trailing)
                    .foregroundStyle(LiveAudioPalette.bone)
                    .lineLimit(1)
            }
        }
    }
}

/// Mode (with its symbol) over the chat title.
struct LiveAudioHeadline: View {
    let state: TheuthAudioActivityAttributes.ContentState
    let isStale: Bool
    let titleColor: Color

    var body: some View {
        let mode = state.audioMode
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                Image(systemName: isStale ? "stop.circle" : mode.symbol)
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(isStale ? LiveAudioPalette.ink3 : LiveAudioPalette.carnelian)
                Text(isStale ? "Ended" : mode.label)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(LiveAudioPalette.bone)
                    .lineLimit(1)
            }
            if let title = state.title {
                if state.titlePrivate {
                    Text(title)
                        .font(.system(size: 13, weight: .regular, design: .monospaced))
                        .foregroundStyle(titleColor)
                        .lineLimit(1)
                        .privacySensitive()
                } else {
                    Text(title)
                        .font(.system(size: 13, weight: .regular, design: .monospaced))
                        .foregroundStyle(titleColor)
                        .lineLimit(1)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Stop: ends the audio session in the app (`StopTheuthAudioIntent`).
struct LiveAudioStopButton: View {
    var body: some View {
        Button(intent: StopTheuthAudioIntent()) {
            HStack(spacing: 6) {
                Image(systemName: "stop.fill")
                    .font(.system(size: 11, weight: .bold))
                Text("Stop")
                    .font(.system(size: 14, weight: .semibold))
            }
            .foregroundStyle(LiveAudioPalette.bone)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
            .background(
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .fill(LiveAudioPalette.pill)
            )
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Stop audio")
    }
}

/// The Lock Screen / banner card.
struct LiveAudioLockScreenView: View {
    let state: TheuthAudioActivityAttributes.ContentState
    let isStale: Bool

    var body: some View {
        HStack(alignment: .center, spacing: 12) {
            LiveAudioIcon(size: 40)
            LiveAudioHeadline(state: state, isStale: isStale, titleColor: LiveAudioPalette.boneDim)
            LiveAudioElapsed(state: state, isStale: isStale, font: .system(size: 17, weight: .medium, design: .monospaced))
                .frame(maxWidth: 72, alignment: .trailing)
            if !isStale {
                Button(intent: StopTheuthAudioIntent()) {
                    Image(systemName: "stop.fill")
                        .font(.system(size: 13, weight: .bold))
                        .foregroundStyle(LiveAudioPalette.bone)
                        .frame(width: 36, height: 36)
                        .background(Circle().fill(LiveAudioPalette.pill))
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Stop audio")
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 14)
    }
}

#if DEBUG
@available(iOS 17.0, *)
#Preview("Island compact", as: .dynamicIsland(.compact), using: TheuthAudioActivityAttributes()) {
    TheuthAudioLiveActivity()
} contentStates: {
    TheuthAudioActivityAttributes.ContentState(mode: "dictate", title: "Ship the Live Activity", titlePrivate: false, sessionId: "01a24229", startedAt: Date().addingTimeInterval(-74))
}

@available(iOS 17.0, *)
#Preview("Island expanded", as: .dynamicIsland(.expanded), using: TheuthAudioActivityAttributes()) {
    TheuthAudioLiveActivity()
} contentStates: {
    TheuthAudioActivityAttributes.ContentState(mode: "talk", title: "Ship the Live Activity", titlePrivate: false, sessionId: "01a24229", startedAt: Date().addingTimeInterval(-74))
}

@available(iOS 17.0, *)
#Preview("Lock Screen", as: .content, using: TheuthAudioActivityAttributes()) {
    TheuthAudioLiveActivity()
} contentStates: {
    TheuthAudioActivityAttributes.ContentState(mode: "speak", title: "Ship the Live Activity", titlePrivate: true, sessionId: "01a24229", startedAt: Date().addingTimeInterval(-74))
}
#endif
