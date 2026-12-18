import Foundation

// The audio Live Activity's state machine (`LiveAudioActivityBridge.swift` in the app drives it;
// `LiveAudioActivityWidget.swift` in WidgetExtension renders what it decides). Foundation only, so
// `WidgetExtensionTests/LiveAudioActivityModelTests.swift` runs it on the macOS host with plain swiftc.
//
// Several producers claim the one audio session independently: the web view (`speech.ts` holders:
// read-aloud, dictation, voice note, web talk), the native CallKit call (`ios_call.rs`) and the native
// read-aloud player (`AudioHostBridge.swift`). Each source sets or clears its claim; the model shows ONE
// activity for the highest-priority claim and ends it as soon as no claim is left.

/// What the audio session is doing, highest priority first.
public enum LiveAudioMode: String, Codable, CaseIterable, Sendable {
    case call
    case talk
    case dictate
    case record
    case speak

    /// Higher wins when several sources claim the session at once.
    public var priority: Int {
        switch self {
        case .call: return 5
        case .talk: return 4
        case .dictate: return 3
        case .record: return 2
        case .speak: return 1
        }
    }

    /// The word the expanded island and the Lock Screen card show.
    public var label: String {
        switch self {
        case .call: return "Call"
        case .talk: return "Talking"
        case .dictate: return "Dictating"
        case .record: return "Recording"
        case .speak: return "Speaking"
        }
    }

    /// SF Symbol next to the label.
    public var symbol: String {
        switch self {
        case .call: return "phone.fill"
        case .talk: return "waveform"
        case .dictate: return "mic.fill"
        case .record: return "record.circle"
        case .speak: return "speaker.wave.2.fill"
        }
    }

    /// Lenient parse of what the bridges send (`"dictate"`, `"Dictating"`, …); unknown → nil.
    public init?(wire: String) {
        let w = wire.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if let m = LiveAudioMode(rawValue: w) {
            self = m
            return
        }
        switch w {
        case "calling": self = .call
        case "talking": self = .talk
        case "dictating", "dictation": self = .dictate
        case "recording", "voice_note", "note": self = .record
        case "speaking", "read_aloud", "playback": self = .speak
        default: return nil
        }
    }
}

/// Who claims the session. One claim per source; a new claim from the same source replaces the old one.
public enum LiveAudioSource: String, CaseIterable, Sendable {
    /// The WKWebView's `speech.ts` holders.
    case web
    /// The native CallKit Talk call.
    case call
    /// The native "Read aloud" notification player.
    case nativeSpeak = "native_speak"
}

public struct LiveAudioClaim: Equatable, Sendable {
    public var mode: LiveAudioMode
    /// Chat session that owns the audio, when known (opens `theuth://c/<id>` on tap).
    public var sessionId: String?
    /// Chat title, when known; shortened before it is shown.
    public var title: String?

    public init(mode: LiveAudioMode, sessionId: String? = nil, title: String? = nil) {
        self.mode = mode
        self.sessionId = LiveAudioActivityModel.clean(sessionId)
        self.title = LiveAudioActivityModel.clean(title)
    }
}

/// How much of the title the Lock Screen may show; follows the app's notification "Show Previews"
/// setting (iOS Settings › Notifications › theuth), the app's only lock-screen content control.
public enum LiveAudioTitlePolicy: Equatable, Sendable {
    /// Previews always: the title shows everywhere.
    case show
    /// Previews when unlocked: the title is marked privacy-sensitive, redacted while locked.
    case hideWhenLocked
    /// Previews never: no title is sent to the activity at all.
    case never
}

/// What one activity shows; the app maps it 1:1 onto the ActivityKit `ContentState`.
public struct LiveAudioContent: Equatable, Sendable {
    public var mode: LiveAudioMode
    public var sessionId: String?
    public var title: String?
    /// Title redacted while the device is locked (`.privacySensitive()`).
    public var titlePrivate: Bool
    /// Start of the continuous audio session; the elapsed timer counts from it.
    public var startedAt: Date

    public init(mode: LiveAudioMode, sessionId: String?, title: String?, titlePrivate: Bool, startedAt: Date) {
        self.mode = mode
        self.sessionId = sessionId
        self.title = title
        self.titlePrivate = titlePrivate
        self.startedAt = startedAt
    }
}

/// What the app must do to ActivityKit after a change.
public enum LiveAudioPlan: Equatable, Sendable {
    /// Nothing changed on screen.
    case keep
    /// No activity yet: request one.
    case start(LiveAudioContent)
    /// The running activity's content changed (mode, title, owner).
    case update(LiveAudioContent)
    /// No claim is left: end the activity now (dismissal `.immediate`).
    case end
}

public struct LiveAudioActivityModel: Sendable {
    /// Longest title shown (it is on the Lock Screen too).
    public static let maxTitleLength = 32
    /// `staleDate` distance: an activity the app stopped refreshing (killed, crashed) reads as ended after this.
    public static let staleAfter: TimeInterval = 10 * 60
    /// How often a live activity re-arms its `staleDate` while audio keeps running.
    public static let refreshEvery: TimeInterval = 4 * 60

    public private(set) var claims: [LiveAudioSource: LiveAudioClaim] = [:]
    /// What is on screen (or requested), nil when no activity runs.
    public private(set) var shown: LiveAudioContent?

    public init() {}

    /// Set (`claim != nil`) or clear a source's claim. Call `reconcile` afterwards.
    public mutating func set(_ source: LiveAudioSource, _ claim: LiveAudioClaim?) {
        if let claim {
            claims[source] = claim
        } else {
            claims.removeValue(forKey: source)
        }
    }

    /// Drop every claim (Stop pressed, app terminating, an error the source cannot report).
    public mutating func clearAll() {
        claims.removeAll()
    }

    /// The winning claim: highest priority; ties go to the claim carrying a session, then a title,
    /// then a stable source order so the result never flaps.
    public var winner: LiveAudioClaim? {
        let order: [LiveAudioSource] = [.call, .web, .nativeSpeak]
        var best: LiveAudioClaim?
        for source in order {
            guard let c = claims[source] else { continue }
            guard let b = best else {
                best = c
                continue
            }
            if c.mode.priority != b.mode.priority {
                if c.mode.priority > b.mode.priority { best = c }
                continue
            }
            if b.sessionId == nil, c.sessionId != nil {
                best = c
            } else if b.sessionId == c.sessionId, b.title == nil, c.title != nil {
                best = c
            }
        }
        guard var w = best else { return nil }
        // A native claim knows the session but not its title; the web view's claim for the same
        // session does. Borrow it.
        if w.title == nil, let sid = w.sessionId {
            w.title = claims.values.first(where: { $0.sessionId == sid && $0.title != nil })?.title
        }
        return w
    }

    /// The content that should be on screen now, or nil for none.
    public func desired(policy: LiveAudioTitlePolicy, now: Date) -> LiveAudioContent? {
        guard let w = winner else { return nil }
        let title: String?
        switch policy {
        case .never: title = nil
        case .show, .hideWhenLocked: title = Self.shorten(w.title)
        }
        // The timer counts the continuous audio session: a mode change (dictation → read-aloud)
        // keeps it; audio for another chat restarts it.
        let startedAt: Date
        if let s = shown, s.sessionId == w.sessionId {
            startedAt = s.startedAt
        } else {
            startedAt = now
        }
        return LiveAudioContent(
            mode: w.mode,
            sessionId: w.sessionId,
            title: title,
            titlePrivate: policy == .hideWhenLocked && title != nil,
            startedAt: startedAt
        )
    }

    /// Compare what should show with what shows, remember the new state, and say what to do.
    public mutating func reconcile(policy: LiveAudioTitlePolicy, now: Date) -> LiveAudioPlan {
        let next = desired(policy: policy, now: now)
        switch (shown, next) {
        case (nil, nil):
            return .keep
        case (nil, let n?):
            shown = n
            return .start(n)
        case (_?, nil):
            shown = nil
            return .end
        case (let s?, let n?):
            if s == n { return .keep }
            shown = n
            return .update(n)
        }
    }

    /// The activity the app had requested went away underneath it (the user dismissed it, the
    /// system ended it, `request` failed): forget it so the next claim starts a fresh one.
    public mutating func activityGone() {
        shown = nil
    }

    /// Activities to end at launch or on a reconcile: every one that is not the one this process owns.
    /// A relaunch owns none, so every activity a killed process left behind is ended.
    public static func orphans(existing: [String], owned: String?) -> [String] {
        existing.filter { $0 != owned }
    }

    /// `staleDate` for content sent at `now`.
    public static func staleDate(from now: Date) -> Date {
        now.addingTimeInterval(staleAfter)
    }

    /// `theuth://c/<session>` for the session that owns the audio (the app's chat route), else the app.
    public static func deepLink(sessionId: String?) -> URL {
        if let sid = clean(sessionId),
           sid.allSatisfy({ $0.isLetter || $0.isNumber || $0 == "-" || $0 == "_" }),
           let url = URL(string: "theuth://c/\(sid)") {
            return url
        }
        return URL(string: "theuth://")!
    }

    /// Trimmed, whitespace-collapsed, nil when empty.
    public static func clean(_ s: String?) -> String? {
        guard let s else { return nil }
        let collapsed = s.split(whereSeparator: { $0.isWhitespace || $0.isNewline }).joined(separator: " ")
        return collapsed.isEmpty ? nil : collapsed
    }

    /// At most `maxTitleLength` characters, cut at a word when one ends close enough, with an ellipsis.
    public static func shorten(_ s: String?) -> String? {
        guard let s = clean(s) else { return nil }
        guard s.count > maxTitleLength else { return s }
        let hard = String(s.prefix(maxTitleLength - 1))
        if let space = hard.lastIndex(of: " "), hard.distance(from: hard.startIndex, to: space) >= maxTitleLength / 2 {
            return String(hard[..<space]) + "…"
        }
        return hard + "…"
    }
}
