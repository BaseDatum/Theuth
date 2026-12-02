import Foundation
import TheuthKit

/// 153 §3.2 / §13: one ⌘D gesture's decisions, pure. Pure dictation (owner ruling 2026-12-02: no rewrite LLM):
/// the controller reads AX into `AXSnapshot`, resolves the `AppProfile` and asks this value what to do — refuse at
/// the press or dictate (direct insertion or the clipboard lease per utterance), replacing any selection at the cursor.
public struct AnyAppSession: Equatable, Sendable {
    /// §13.2: direct `kAXSelectedText` write, else §13.3's clipboard lease + ⌘V.
    public enum Method: Equatable, Sendable { case direct, lease }

    /// What the press opens.
    public enum Entry: Equatable, Sendable {
        /// §13.1 certainly-not / §13.8: no dictation; the pill shows `hint` for 2.5 s.
        case refused(hint: String)
        /// Yield to the frontmost app (theuth.app) so its own composer dictation handles the chord; no refusal hint.
        case yield
        /// Words are delivered as utterances close; `label` is the pill's copy ("Dictating into Mail").
        case dictate(label: String)
    }

    /// Pure routing decision for the companion's global Dictation hotkey (`KeyAction.dictateAnywhere`) given the
    /// frontmost app and configured chords.
    public enum HotkeyDecision: Equatable, Sendable {
        /// Temporarily disable `.dictateKey` in Carbon so the keystroke reaches the frontmost app (`theuth.app`) untouched.
        case yield
        /// Keep `.dictateKey` active and dictate into the frontmost app.
        case dictate
        /// Do not dictate: nothing in the frontmost window can dictate via Dictate Anywhere (or the main app is known
        /// to use a different composer dictate chord).
        case refuse(hint: String)
    }

    /// One closed utterance that went to the target.
    public struct Delivered: Equatable, Sendable {
        public var utterance: Int
        /// The payload as written (spacing included).
        public var text: String
        public var method: Method
        /// Read-back / verification said `landed`.
        public var verified: Bool
        public init(utterance: Int, text: String, method: Method, verified: Bool) {
            self.utterance = utterance; self.text = text; self.method = method; self.verified = verified
        }
    }

    /// §7.4 "scratch that" on the last delivery.
    public enum Scratch: Equatable, Sendable {
        /// Editable, delivered directly: select back `chars` through the AX range and replace with nothing.
        case selectBack(chars: Int)
        /// Pasted and verified: ⌫ × `chars`.
        case backspace(chars: Int)
        /// Not ours, not verified, or not the last line: nothing happens, the pill says why.
        case ignore(hint: String)
    }

    /// The main desktop app's bundle identifier (`theuth.app`, `crates/desktop/tauri.conf.json`).
    public static let mainAppBundleID = "io.theuth.mac"
    /// The companion's own bundle identifier (`scripts/bundle-companion.sh`).
    public static let companionBundleID = "io.theuth.mac.companion"
    /// The main app's default composer dictate shortcut (`Mod+D` → `⌘D` on macOS in `crates/desktop/ui/src/lib/shortcuts.ts`).
    public static let defaultAppDictateChord = Chord(chars: "d", keyCode: 2, modifiers: .command)

    /// Pure helper: whether `bundleId` belongs to ANY theuth main-app build (`io.theuth.mac` or a dev/variant
    /// build like `io.theuth.mac.glass198dev`), explicitly excluding the companion's own bundle ID
    /// (`io.theuth.mac.companion`).
    public static func isTheuthApp(
        bundleId: String?,
        mainAppBundleId: String = mainAppBundleID,
        companionBundleId: String? = companionBundleID
    ) -> Bool {
        guard let bundleId, !bundleId.isEmpty else { return false }
        if let companionBundleId, bundleId == companionBundleId { return false }
        return bundleId == mainAppBundleId || bundleId.hasPrefix(mainAppBundleId + ".")
    }

    /// The refusal copy (§3.2 state table / §13.8).
    public static let refusalPrefix = "Nothing to type into — "
    public static let ownWindowHint = "Use ⌘D here"
    public static let companionWindowHint = "Nothing to type into — companion window"
    public static let lockedHint = "Screen locked"
    public static let blindHint = "Accessibility off — pasting blind"
    public static let scratchHint = "Nothing of ours to scratch"
    /// §13.8: more than this in one gesture goes to the card, not the app.
    public static let maxCharsPerGesture = 20_000

    /// Refusal copy when `theuth.app` is frontmost and its composer dictate chord is known to differ from the companion's.
    public static func ownWindowHint(for appChord: Chord) -> String { "Use \(appChord.symbol) here" }

    /// Decide whether the companion's global Dictation hotkey should yield to the frontmost app, dictate into it,
    /// or refuse.
    ///
    /// When `appDictateChord` is `nil` (the main app keeps its `dictate` binding in WebView `localStorage`, not shared
    /// with the companion), the companion yields unconditionally while any theuth main-app build (`isTheuthApp`) is
    /// frontmost so any shared chord — default `⌘D` or user-rebound — reaches the main app untouched and can also be
    /// recorded in its Settings.
    public static func hotkeyDecision(
        frontmostBundleId: String?,
        companionChord: Chord?,
        appDictateChord: Chord? = nil,
        mainAppBundleId: String = mainAppBundleID,
        companionBundleId: String? = companionBundleID
    ) -> HotkeyDecision {
        guard let companionChord else { return .yield }
        if isTheuthApp(bundleId: frontmostBundleId, mainAppBundleId: mainAppBundleId, companionBundleId: companionBundleId) {
            guard let appDictateChord, companionChord != appDictateChord else { return .yield }
            return .refuse(hint: ownWindowHint(for: appDictateChord))
        }
        if let companionBundleId, frontmostBundleId == companionBundleId {
            return .refuse(hint: Self.companionWindowHint)
        }
        return .dictate
    }

    /// Whether `.dictateKey` should be temporarily disabled in Carbon right now for `frontmostBundleId`.
    public static func shouldYieldHotkey(
        frontmostBundleId: String?,
        companionChord: Chord?,
        appDictateChord: Chord? = nil,
        mainAppBundleId: String = mainAppBundleID,
        companionBundleId: String? = companionBundleID
    ) -> Bool {
        hotkeyDecision(
            frontmostBundleId: frontmostBundleId,
            companionChord: companionChord,
            appDictateChord: appDictateChord,
            mainAppBundleId: mainAppBundleId,
            companionBundleId: companionBundleId
        ) == .yield
    }

    public let snapshot: AXSnapshot
    public let profile: AppProfile
    public let verdict: DeliveryAssessment.Verdict
    /// `AXIsProcessTrusted()` at the press: without it the assessment is `unknown` and the pill says so.
    public let trusted: Bool
    public let selection: String
    /// Set when the target is refused (screen locked, companion's own window, or main app with a known different chord).
    public let refusal: String?
    /// True when the press should yield silently to `theuth.app` so its own composer dictation handles the chord.
    public let yieldsToMainApp: Bool
    /// §13.2: one failed read-back → the lease for every later utterance of the gesture.
    public private(set) var directFailed = false
    public private(set) var delivered: [Delivered] = []

    public init(snapshot: AXSnapshot, profile: AppProfile, selection: String? = nil, trusted: Bool = true,
                ownWindow: Bool = false, companionWindow: Bool = false, screenLocked: Bool = false,
                companionChord: Chord? = nil, appDictateChord: Chord? = nil) {
        self.snapshot = snapshot; self.profile = profile; self.trusted = trusted
        self.selection = selection ?? ""
        verdict = DeliveryAssessment.assess(snapshot, terminal: profile.terminal)
        if screenLocked {
            refusal = Self.lockedHint
            yieldsToMainApp = false
        } else if companionWindow {
            refusal = Self.companionWindowHint
            yieldsToMainApp = false
        } else if ownWindow {
            if let appDictateChord, let companionChord, companionChord != appDictateChord {
                refusal = Self.ownWindowHint(for: appDictateChord)
                yieldsToMainApp = false
            } else {
                refusal = nil
                yieldsToMainApp = true
            }
        } else {
            refusal = nil
            yieldsToMainApp = false
        }
    }

    public var entry: Entry {
        if let refusal { return .refused(hint: refusal) }
        if yieldsToMainApp { return .yield }
        if case .certainlyNot(let r) = verdict { return .refused(hint: Self.refusalPrefix + DeliveryAssessment.label(r)) }
        return .dictate(label: label)
    }

    /// The pill's label after the chord: the app and how the words get there.
    public var label: String {
        if !trusted { return Self.blindHint }
        switch verdict {
        case .editable: return "Dictating into \(profile.name)"
        case .unknown: return "\(profile.name) · unknown field — paste"
        case .certainlyNot: return Self.refusalPrefix
        }
    }

    /// §13.2: direct only while the verdict is `editable` and no read-back failed.
    public var method: Method { verdict == .editable && !directFailed ? .direct : .lease }

    /// What goes into the field for utterance `i`: a space joins it to a previous delivery of ours unless the text already
    /// starts with whitespace or closing punctuation.
    public func payload(_ text: String) -> String {
        guard !delivered.isEmpty, let first = text.first, first.isLetter || first.isNumber || first == "“" || first == "(" else { return text }
        return " " + text
    }

    /// The §13.8 cap over everything delivered plus `text`.
    public func exceedsCap(adding text: String) -> Bool {
        delivered.reduce(text.count) { $0 + $1.text.count } > Self.maxCharsPerGesture
    }

    public mutating func directFailedOnce() { directFailed = true }

    public mutating func record(utterance: Int, text: String, method: Method, verified: Bool) {
        delivered.append(Delivered(utterance: utterance, text: text, method: method, verified: verified))
    }

    public func isDelivered(_ utterance: Int) -> Bool { delivered.contains { $0.utterance == utterance } }

    /// §7.4 / §13.8: Return only into `editable` / `unknown` targets that are not secure.
    public var returnAllowed: Bool {
        if case .certainlyNot = verdict { return false }
        return DeliveryAssessment.assess(snapshot, payload: .returnKey, terminal: profile.terminal) != .certainlyNot(.secure)
    }

    /// "scratch that" for utterance `i`: only the last delivery of ours can go.
    public mutating func scratch(_ i: Int) -> Scratch {
        guard let last = delivered.last, last.utterance == i else { return .ignore(hint: Self.scratchHint) }
        switch last.method {
        case .direct:
            delivered.removeLast()
            return .selectBack(chars: last.text.count)
        case .lease:
            guard last.verified else { return .ignore(hint: Self.scratchHint) }
            delivered.removeLast()
            return .backspace(chars: last.text.count)
        }
    }

    /// "✓ 3 lines into Mail" (§3.2 done row).
    public var doneCopy: String {
        let n = delivered.count
        return "✓ \(n) \(n == 1 ? "line" : "lines") into \(profile.name)"
    }
}
