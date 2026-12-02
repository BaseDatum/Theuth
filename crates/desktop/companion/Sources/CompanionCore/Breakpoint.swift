import Foundation

// 130 §5.5 breakpoint sources. Pure reducer; the AppKit source in `Companion/Breakpoints` only feeds it.

/// App switch or ≥ 20 s typing pause → one breakpoint each. The cap timer is the policy's own `tick`.
public struct BreakpointDetector: Sendable {
    public enum Signal: Equatable, Sendable {
        /// `NSWorkspace.didActivateApplicationNotification` with the new frontmost bundle id.
        case appActivated(String?)
        /// IOKit `HIDIdleTime` (or the CG fallback), sampled at 1 Hz.
        case idle(TimeInterval)
    }

    public static let typingPause: TimeInterval = 20

    private let own: String?
    private var frontmost: String?
    private var seeded = false
    private var idleFired = false

    /// `own`: the companion's bundle id — its own panel taking front is not a switch.
    public init(own: String?) { self.own = own }

    /// True when the signal is a breakpoint.
    public mutating func feed(_ s: Signal) -> Bool {
        switch s {
        case .appActivated(let id):
            if id == own && own != nil { return false }
            defer { frontmost = id; seeded = true }
            return seeded && id != frontmost
        case .idle(let t):
            if t >= Self.typingPause {
                if idleFired { return false }
                idleFired = true
                return true
            }
            idleFired = false
            return false
        }
    }
}
