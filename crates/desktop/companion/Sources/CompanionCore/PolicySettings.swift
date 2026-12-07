import Foundation

/// Every Settings-window value (130 §4.6), one `UserDefaults` key each. W1's `undoDelay` and `railSide`
/// keys are kept verbatim so the Store and the rail keep reading them.
public struct CompanionSettings: Equatable, Sendable {
    public static let schemaVersionKey = "settingsSchemaVersion"
    public static let currentSchemaVersion = 3

    /// Dock edge: "left" | "right" (default) | "top" (`RailDock`).
    public var railSide = "right"
    /// Settings › Rail "Collapsed shape": sliver (default) or dot; used by both collapsing presences.
    public var railCollapsedShape = RailCollapsedShape.sliver
    public var railDock: RailDock { RailDock(side: railSide) }
    /// What the rail really does: Top and Dot degrade to right and sliver without Separate pills (the stored keys stay).
    public var effectiveRailDock: RailDock { RailGeometry.effectiveDock(railDock, separatePills: railPills) }
    public var effectiveRailShape: RailCollapsedShape { RailGeometry.effectiveShape(railCollapsedShape, separatePills: railPills) }
    /// `NSScreen.localizedName`; empty = the first screen.
    public var railDisplay = ""
    /// W6 (R2-3): expanded · sliver when quiet (W1's default) · always a sliver.
    public var railPresence = RailPresence.sliverWhenQuiet
    public var undoDelay: TimeInterval = 3
    public var notify = NotificationPrefs()
    public var launchAtLogin = false
    /// W6 (R2-4): every key binding's override, one table for the grammar, the legend and Settings › Keys.
    public var keys = KeyTable()
    /// 149 W1 (D1, §3.8): the rail as four separate pills; off = 130's one strip (the escape hatch, kept for a week).
    public var railPills = true

    public init() {}

    public enum Key: String, CaseIterable {
        case railSide, railDisplay, railCollapse, railPresence, undoDelay
        case notifyBlocking, notifyDeferrable, launchAtLogin, keyOverrides
        case railPills // 149 W1
        case railCollapsedShape // rail Dot (th#23)
    }

    /// One-time idempotent settings migration up to `currentSchemaVersion = 3`:
    /// - v2: `keyOverrides`: `openAskBar` → `agent`, else `command` → `agent`, else `openPanel` → `agent`; drops removed keys.
    ///   `agentSpeak = voiceKeySpeak || askSpeak` if unset.
    ///   `gesture.agent` from `gesture.command` else `holdLock`; `gesture.point` from `gesture.ask` if unset.
    /// - v3: `keyOverrides`: drops legacy `dictateAnywhere` defaults (`⌃D` or `⌃⌥D`) so the effective chord becomes `⌘D`.
    ///   Any other custom chord (or explicit unassigned `nil`) is kept.
    /// Returns `true` when migration ran (callers can also clear orphaned `KeyboardShortcuts_*` defaults).
    @discardableResult
    public static func migrate(in d: UserDefaults) -> Bool {
        let version = d.integer(forKey: schemaVersionKey)
        if version >= currentSchemaVersion { return false }

        if version < 2 {
            // 1. keyOverrides migration
            if let json = d.string(forKey: Key.keyOverrides.rawValue),
               let raw = try? JSONDecoder().decode([String: Chord?].self, from: Data(json.utf8)) {
                var table = KeyTable(json: json) // keeps only surviving KeyAction rawValues
                if raw[KeyAction.agent.rawValue] == nil {
                    // Priority: openAskBar → command → openPanel. Prefer a non-nil chord first; if none set, preserve explicit nil.
                    let legacyKeys = ["openAskBar", "command", "openPanel"]
                    if let chord = legacyKeys.compactMap({ raw[$0] ?? nil }).first {
                        table.set(chord, for: .agent)
                    } else if legacyKeys.contains(where: { raw.keys.contains($0) }) {
                        table.set(nil, for: .agent)
                    }
                }
                d.set(table.json, forKey: Key.keyOverrides.rawValue)
            }

            // 2. Spoken replies: agentSpeak = voiceKeySpeak || askSpeak if unset
            if d.object(forKey: SpokenReplies.agentSpeakKey) == nil {
                if d.object(forKey: SpokenReplies.legacyVoiceKeyKey) != nil || d.object(forKey: SpokenReplies.legacyAskKey) != nil {
                    let speak = d.bool(forKey: SpokenReplies.legacyVoiceKeyKey) || d.bool(forKey: SpokenReplies.legacyAskKey)
                    d.set(speak, forKey: SpokenReplies.agentSpeakKey)
                }
            }

            // 3. Gestures: gesture.agent from gesture.command else holdLock; gesture.point from gesture.ask if present
            if d.object(forKey: ModeKeySettings.gestureKey(.agent)) == nil {
                let g = d.string(forKey: "gesture.command").flatMap(ModeKeySettings.Gesture.init(rawValue:)) ?? .holdLock
                d.set(g.rawValue, forKey: ModeKeySettings.gestureKey(.agent))
            }
            if d.object(forKey: ModeKeySettings.gestureKey(.point)) == nil,
               let oldPoint = d.string(forKey: "gesture.ask").flatMap(ModeKeySettings.Gesture.init(rawValue:)) {
                d.set(oldPoint.rawValue, forKey: ModeKeySettings.gestureKey(.point))
            }
        }

        if version < 3 {
            if let json = d.string(forKey: Key.keyOverrides.rawValue) {
                var table = KeyTable(json: json)
                if let entry = table.overrides[.dictateAnywhere], let chord = entry, isLegacyDictateDefault(chord) {
                    table.reset(.dictateAnywhere)
                    d.set(table.json, forKey: Key.keyOverrides.rawValue)
                }
            }
        }

        d.set(currentSchemaVersion, forKey: schemaVersionKey)
        return true
    }

    private static func isLegacyDictateDefault(_ chord: Chord) -> Bool {
        let isD = chord.chars.lowercased() == "d" || (chord.chars.isEmpty && chord.keyCode == 2)
        return isD && (chord.modifiers == .control || chord.modifiers == [.control, .option])
    }

    public static func load(from d: UserDefaults) -> CompanionSettings {
        migrate(in: d)
        var s = CompanionSettings()
        s.railSide = RailDock(side: d.string(forKey: Key.railSide.rawValue) ?? s.railSide).rawValue
        s.railDisplay = d.string(forKey: Key.railDisplay.rawValue) ?? ""
        // W2's "collapse when quiet" toggle (`railCollapse`) migrates: off → expanded.
        if let p = d.string(forKey: Key.railPresence.rawValue).flatMap(RailPresence.init(rawValue:)) { s.railPresence = p }
        else if d.object(forKey: Key.railCollapse.rawValue) != nil, !d.bool(forKey: Key.railCollapse.rawValue) { s.railPresence = .expanded }
        if let v = d.object(forKey: Key.undoDelay.rawValue) as? Double { s.undoDelay = min(5, max(0, v)) }
        s.notify.blocking = mode(d, .notifyBlocking) ?? s.notify.blocking
        s.notify.deferrable = mode(d, .notifyDeferrable) ?? s.notify.deferrable
        s.launchAtLogin = d.bool(forKey: Key.launchAtLogin.rawValue)
        if let j = d.string(forKey: Key.keyOverrides.rawValue) { s.keys = KeyTable(json: j) }
        if d.object(forKey: Key.railPills.rawValue) != nil { s.railPills = d.bool(forKey: Key.railPills.rawValue) }
        if let c = d.string(forKey: Key.railCollapsedShape.rawValue).flatMap(RailCollapsedShape.init(rawValue:)) { s.railCollapsedShape = c }
        return s
    }

    public func save(to d: UserDefaults) {
        d.set(railSide, forKey: Key.railSide.rawValue)
        d.set(railDisplay, forKey: Key.railDisplay.rawValue)
        d.set(railPresence.rawValue, forKey: Key.railPresence.rawValue)
        d.set(min(5, max(0, undoDelay)), forKey: Key.undoDelay.rawValue)
        d.set(notify.blocking.rawValue, forKey: Key.notifyBlocking.rawValue)
        d.set(notify.deferrable.rawValue, forKey: Key.notifyDeferrable.rawValue)
        d.set(launchAtLogin, forKey: Key.launchAtLogin.rawValue)
        d.set(keys.json, forKey: Key.keyOverrides.rawValue)
        d.set(railPills, forKey: Key.railPills.rawValue)
        d.set(railCollapsedShape.rawValue, forKey: Key.railCollapsedShape.rawValue)
    }

    /// `~/.theuth/companion.json`, read by the Tauri shell at start (R1-2).
    public var loginItemJSON: Data {
        Data("{ \"launch_at_login\": \(launchAtLogin) }\n".utf8)
    }

    private static func mode(_ d: UserDefaults, _ k: Key) -> NotifyMode? {
        d.string(forKey: k.rawValue).flatMap(NotifyMode.init(rawValue:))
    }
}
