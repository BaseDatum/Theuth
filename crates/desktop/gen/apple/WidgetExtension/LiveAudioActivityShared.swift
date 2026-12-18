import ActivityKit
import AppIntents
import CoreFoundation
import Foundation

// Compiled into BOTH `desktop_iOS` and `WidgetExtension` (like `WidgetSharedOpenIntent.swift`):
// ActivityKit matches the activity across the two processes by this attributes type, and a
// `LiveActivityIntent` must exist in both targets so the system runs `perform()` in the app.

/// The audio Live Activity: shown while the app's audio session is in use (dictation, talk, voice
/// note, read-aloud, call). Static attributes are empty; everything lives in the content state.
public struct TheuthAudioActivityAttributes: ActivityAttributes {
    public struct ContentState: Codable, Hashable {
        /// `LiveAudioMode.rawValue`.
        public var mode: String
        /// Chat title, already shortened; nil when unknown or hidden by the preview setting.
        public var title: String?
        /// Redact `title` while the device is locked.
        public var titlePrivate: Bool
        /// Chat session that owns the audio (tap opens `theuth://c/<id>`).
        public var sessionId: String?
        /// Start of the audio session; the elapsed timer counts from here.
        public var startedAt: Date

        public init(mode: String, title: String?, titlePrivate: Bool, sessionId: String?, startedAt: Date) {
            self.mode = mode
            self.title = title
            self.titlePrivate = titlePrivate
            self.sessionId = sessionId
            self.startedAt = startedAt
        }
    }

    public init() {}
}

public extension TheuthAudioActivityAttributes.ContentState {
    init(_ c: LiveAudioContent) {
        self.init(
            mode: c.mode.rawValue,
            title: c.title,
            titlePrivate: c.titlePrivate,
            sessionId: c.sessionId,
            startedAt: c.startedAt
        )
    }

    var audioMode: LiveAudioMode { LiveAudioMode(wire: mode) ?? .speak }
}

/// Darwin notification the Stop button posts when `perform()` does not run inside the app process;
/// `LiveAudioActivityBridge.swift` observes it.
public let theuthAudioStopDarwinName = "io.theuth.ios.liveAudioStop"

/// The Stop button on the expanded island and the Lock Screen card: ends the app's audio session.
public struct StopTheuthAudioIntent: LiveActivityIntent {
    public static var title: LocalizedStringResource = "Stop audio"
    public static var description = IntentDescription("Stops theuth's dictation, talk, recording or read-aloud.")
    public static var isDiscoverable: Bool = false

    public init() {}

    public func perform() async throws -> some IntentResult {
        // A LiveActivityIntent normally runs in the app process: the bridge's observer there runs the
        // stop synchronously, before iOS suspends the app again. Run anywhere else (the widget
        // extension), signal the app across processes instead.
        if Bundle.main.bundleURL.pathExtension == "appex" {
            CFNotificationCenterPostNotification(
                CFNotificationCenterGetDarwinNotifyCenter(),
                CFNotificationName(theuthAudioStopDarwinName as CFString),
                nil,
                nil,
                true
            )
        } else {
            await MainActor.run {
                NotificationCenter.default.post(name: Notification.Name(theuthAudioStopDarwinName), object: nil)
            }
        }
        return .result()
    }
}
