import CompanionCore
import SwiftUI

/// Settings › Agent & Point: the Agent key (⌃⇧Space) and Point & ask key (⌃S), screen capture options, and spoken replies.
struct VoiceKeyTab: View {
    @ObservedObject var model: SettingsModel
    @AppStorage(ModeKeySettings.agentKeyEnabledKey, store: Settings.defaults) private var agentEnabled = true
    @AppStorage(VoiceKeySettings.enabledKey, store: Settings.defaults) private var pointEnabled = true
    @AppStorage(VoiceKeySettings.includeScreenKey, store: Settings.defaults) private var includeScreen = true
    @AppStorage(VoiceKeySettings.accessibilityKey, store: Settings.defaults) private var accessibility = true
    @AppStorage(VoiceKeySettings.annotateMouseKey, store: Settings.defaults) private var annotateMouse = false
    @AppStorage(SpokenReplies.agentSpeakKey, store: Settings.defaults) private var speak = false
    @AppStorage(ModeKeySettings.gestureKey(.point), store: Settings.defaults) private var pointGesture = ModeKeySettings.Gesture.holdLock.rawValue

    var body: some View {
        Form {
            Toggle("Agent key", isOn: $agentEnabled).onChange(of: agentEnabled) { _, _ in PointController.hotkeyChanged() }
            KeyRow(binding: model.keys.binding(.agent), model: model).disabled(!agentEnabled)
            caption("Hold to speak or tap (< 250 ms) to type in the pill. Sends your current app, window, selection, and optional screen context to theuth — actions return a compact ✓/✗ confirmation; questions open an answer card.")
            Divider()
            Toggle("Point & ask key", isOn: $pointEnabled).onChange(of: pointEnabled) { _, _ in PointController.hotkeyChanged() }
            KeyRow(binding: model.keys.binding(.voiceKey), model: model).disabled(!pointEnabled)
            caption("Hold to draw or point on screen while speaking; ⎋ cancels. Routes through the same unified agent pipeline.")
            GesturePicker(gesture: $pointGesture)
            Divider()
            Toggle("Include the screen", isOn: $includeScreen)
            Toggle("Read what the pointer touched", isOn: $accessibility).disabled(!includeScreen)
            caption("Screenshots and the accessibility read happen in the engine (its Screen Recording and Accessibility grants); the trail is drawn on Point & ask captures and the PNGs go to the desk with your words.")
            Text("Draw the trail")
            Picker("Draw the trail", selection: $annotateMouse) {
                Text("Always").tag(false)
                Text("While the mouse button is held").tag(true)
            }
            .pickerStyle(.segmented).labelsHidden()
            Divider()
            Toggle("Speak replies aloud", isOn: $speak)
            caption("Off unless you turn it on. The desk's reply is read aloud by the engine's voice and played here; ⎋ on the answer card or a click on the speaker stops it.")
        }
        .padding(.trailing, 8)
    }

    private func caption(_ s: String) -> some View {
        Text(s).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
    }
}
