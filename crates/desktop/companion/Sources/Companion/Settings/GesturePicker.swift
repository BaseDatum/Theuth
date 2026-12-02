import CompanionCore
import SwiftUI

/// Per-mode gesture picker (`ModeKeySettings.gestureKey(mode)`).
struct GesturePicker: View {
    @Binding var gesture: String

    var body: some View {
        Text("Gesture")
        Picker("Gesture", selection: $gesture) {
            Text("Hold · double-tap locks").tag(ModeKeySettings.Gesture.holdLock.rawValue)
            Text("Automatic").tag(ModeKeySettings.Gesture.automatic.rawValue)
        }
        .pickerStyle(.segmented).labelsHidden()
        Text(gesture == ModeKeySettings.Gesture.automatic.rawValue
             ? "Tap (under 0.4 s) to start hands-free, press again to send; a longer press is push-to-talk. No double-tap lock."
             : "Hold to talk, release to send; tap twice to lock hands-free, tap again to send; ⎋ cancels.")
            .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
    }
}
