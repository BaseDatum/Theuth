import AppKit
import CompanionCore
import SwiftUI
import TheuthKit
import UserNotifications

/// 130 §4.6 (D12): one small native window, `Settings…` ⌘, in the menu. Values live in `SettingsModel`
/// (UserDefaults); the Store, the rail and the policy read them live.
@MainActor
final class SettingsWindowController {
    private var window: NSWindow?
    private let notifier: Notifier
    private let store: Store

    init(store: Store, notifier: Notifier) {
        self.store = store; self.notifier = notifier
    }

    /// `activate`: a user asked (menu) — the window takes key. The probe shows it without activating anything.
    func show(activate: Bool) {
        if window == nil {
            let view = SettingsView(model: SettingsModel.shared, notifier: notifier, store: store)
            // The window owns its size: the user resizes it and the frame is remembered; SwiftUI's ideal size
            // never grows or shrinks it (a tall tab scrolls instead of pushing the tab bar out of the window).
            let host = NSHostingController(rootView: view)
            host.sizingOptions = []
            let w = NSWindow(contentViewController: host)
            w.title = "theuth Companion"
            w.styleMask = [.titled, .closable, .miniaturizable, .resizable]
            w.isReleasedWhenClosed = false
            w.contentMinSize = Self.minSize
            w.setContentSize(Self.defaultSize)
            if !w.setFrameUsingName(Self.frameName) { w.center() }
            w.setFrameAutosaveName(Self.frameName)
            w.sharingType = Flags.shareable ? .readOnly : .none
            window = w
        }
        notifier.refreshAuthorization()
        if activate {
            NSApp.activate(ignoringOtherApps: true)
            window?.makeKeyAndOrderFront(nil)
        } else {
            window?.orderFrontRegardless()
        }
    }

    func close() { window?.orderOut(nil) }
    var frame: NSRect { window?.frame ?? .zero }
    /// First-launch content size and the floor the user can shrink it to; the frame is saved under `frameName`.
    static let defaultSize = NSSize(width: 640, height: 540)
    static let minSize = NSSize(width: 540, height: 420)
    static let frameName = "theuth.companion.settings"
    var windowNumber: Int? { window.map(\.windowNumber) }
}

struct SettingsView: View {
    @ObservedObject var model: SettingsModel
    @ObservedObject var notifier: Notifier
    @ObservedObject var store: Store
    /// The probe opens on the tab it is about.
    @State private var tab = Flags.probeSettings ?? (Flags.probeNotify != nil ? "notifications" : "rail")
    @AppStorage(SpokenReplies.agentSpeakKey, store: Settings.defaults) private var agentSpeak = false

    var body: some View {
        TabView(selection: $tab) {
            rail.tabItem { Label("Rail", systemImage: "sidebar.right") }.tag("rail")
            keys.tabItem { Label("Keys", systemImage: "keyboard") }.tag("keys")
            notifications.tabItem { Label("Notifications", systemImage: "bell") }.tag("notifications")
            engine.tabItem { Label("Engine", systemImage: "network") }.tag("engine")
            IslandSettingsTab().tabItem { Label("Island", systemImage: "rectangle.topthird.inset.filled") }.tag("island")
            VoiceKeyTab(model: model).tabItem { Label("Agent & Point", systemImage: "waveform") }.tag("voiceKey")
            DictationSettingsTab().tabItem { Label("Dictation", systemImage: "text.cursor") }.tag("dictation")
        }
        .formStyle(.grouped) // every tab scrolls when taller than the window; the tab bar always stays in view
        .padding(16)
        .frame(minWidth: SettingsWindowController.minSize.width, minHeight: SettingsWindowController.minSize.height)
    }

    private var rail: some View {
        Form {
            // Top and Dot need Separate pills (`RailGeometry.availableDocks/Shapes`, the rule the live rail uses too).
            // While unavailable the pickers show the effective value; the stored keys are only written by a choice.
            let pills = model.value.railPills
            LabeledContent("Side") {
                SegmentedChoice(label: "Side",
                                options: [RailDock.right, .left, .top].map {
                                    .init(value: $0, title: $0.title, enabled: RailGeometry.availableDocks(separatePills: pills).contains($0))
                                },
                                selection: model.value.effectiveRailDock,
                                onSelect: { model.value.railSide = $0.rawValue })
            }
            if !pills {
                Text(RailGeometry.separatePillsCaption).font(.caption).foregroundStyle(.secondary)
            }
            if model.value.effectiveRailDock == .top {
                Text("Top: centred under the menu bar (below the notch on a notched display); popovers open downward.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Picker("Display", selection: $model.value.railDisplay) {
                Text("Main").tag("")
                ForEach(NSScreen.screens.map(\.localizedName), id: \.self) { Text($0).tag($0) }
            }
            Picker("Rail presence", selection: $model.value.railPresence) {
                ForEach(RailPresence.allCases, id: \.self) { Text($0.title).tag($0) }
            }
            LabeledContent("Collapsed shape") {
                SegmentedChoice(label: "Collapsed shape",
                                options: RailCollapsedShape.allCases.map {
                                    .init(value: $0, title: $0.title, enabled: RailGeometry.availableShapes(separatePills: pills).contains($0))
                                },
                                selection: model.value.effectiveRailShape,
                                onSelect: { model.value.railCollapsedShape = $0 })
            }
            if !pills {
                Text(RailGeometry.separatePillsCaption).font(.caption).foregroundStyle(.secondary)
            }
            let effective = model.value.effectiveRailShape
            let shape = effective == .dot ? "12 pt dot" : "4 pt sliver"
            Text(model.value.railPresence == .alwaysSliver
                 ? "The rail stays a \(shape); the menu bar's count is the indicator. Hover the \(effective.title.lowercased()) to see it."
                 : "Sliver when quiet: a \(shape) after 8 s with nothing needing you and nothing working; hover reveals it.")
                .font(.caption).foregroundStyle(.secondary)
            Text("Side and display apply on the next layout; the rail never takes focus.")
                .font(.caption).foregroundStyle(.secondary)
            Toggle("Separate pills", isOn: $model.value.railPills) // 149 W1: off = 130's one strip (D1 escape hatch)
            Section("Spoken replies") {
                Toggle("Speak agent replies aloud", isOn: $agentSpeak)
                Text("Read the desk's reply aloud after an Agent or Point & ask turn.").font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    /// W6: every row from the table, grouped by scope (Anywhere has exactly 3 rows: Dictation, Agent, Point & ask).
    private var keys: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                if let n = model.hotkeyNotice {
                    Text(n).font(.caption).foregroundStyle(.orange)
                }
                ForEach(KeyScope.allCases, id: \.self) { scope in
                    Text(scope.title).font(.caption.weight(.semibold)).foregroundStyle(.secondary).padding(.top, 4)
                    ForEach(model.keys.bindings(in: scope)) { b in KeyRow(binding: b, model: model) }
                }
                Text("Global keys need a modifier and are refused when macOS or another app holds them; local panel keys fire only while that surface is key, so they cannot collide with other apps.")
                    .font(.caption).foregroundStyle(.secondary)
                HStack {
                    Button("Reset all to defaults") { model.keys.resetAll(); model.rowNotice = [:] }.disabled(model.keys.overrides.isEmpty)
                    Spacer()
                }
                Divider()
                HStack {
                    Text("Undo delay")
                    Slider(value: $model.value.undoDelay, in: 0...5, step: 0.5)
                    Text(String(format: "%.1f s", model.value.undoDelay)).monospacedDigit().frame(width: 40, alignment: .trailing)
                }
                Text("Answers wait this long before they are sent; ⎋ undoes. 0 s sends at once.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            .padding(.trailing, 8)
        }
    }

    private var notifications: some View {
        Form {
            classPicker("Needs you (questions, approvals, reviews)", $model.value.notify.blocking)
            classPicker("Finished work", $model.value.notify.deferrable)
            Divider()
            HStack {
                Button("Enable notifications") { notifier.requestAuthorization() }
                    .disabled(notifier.authorization == .authorized)
                Text(authText).font(.caption).foregroundStyle(.secondary)
            }
            if notifier.authorization == .notDetermined {
                Text("Banners carry the agent's own buttons — Allow · Deny, the question's options, Reply… — so you answer without opening anything. Items that need you arrive at once; finished work waits for a pause in your typing or an app switch. Nothing is sent until you press a button.")
                    .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            if let until = notifier.pausedUntil {
                Text("Paused until \(until.formatted(date: .omitted, time: .shortened)) — the rail stays live.")
                    .font(.caption).foregroundStyle(.orange)
            }
            Divider()
            Toggle("Launch at login", isOn: $model.value.launchAtLogin)
            Text("theuth registers the companion as its login item the next time it starts (written to ~/.theuth/companion.json).")
                .font(.caption).foregroundStyle(.secondary)
        }
    }

    private func classPicker(_ title: String, _ sel: Binding<NotifyMode>) -> some View {
        Picker(title, selection: sel) {
            Text("Immediately").tag(NotifyMode.immediate)
            Text("At a break").tag(NotifyMode.atBreak)
            Text("Off").tag(NotifyMode.off)
        }
    }

    private var authText: String {
        switch notifier.authorization {
        case .authorized: return "on"
        case .denied: return "off in System Settings › Notifications"
        case .provisional: return "quiet (Notification Center only)"
        default: return "not asked yet"
        }
    }

    private var engine: some View {
        Form {
            LabeledContent("Engine", value: (try? EngineLocation.discover().url.absoluteString) ?? "not found")
            LabeledContent("Connection", value: "\(store.connection)")
            LabeledContent("Data dir", value: EngineLocation.dataDir().path)
            LabeledContent("Client", value: "companion")
            LabeledContent("Hub", value: store.meshStatus?.hubName ?? "—")
            LabeledContent("Items · desks · sessions", value: "\(store.items.count) · \(store.agents.count) · \(store.activity.count)")
        }
    }
}
