import AppKit
import CompanionCore
import IOKit

/// Feeds `BreakpointDetector` (130 §5.5, R1-3): `NSWorkspace.didActivateApplicationNotification`, and IOKit
/// `HIDIdleTime` (hardware input only; `CGEventSource.secondsSinceLastEventType` when the registry entry is
/// missing) sampled by a 1 Hz `.common`-mode `Timer` — exact ticks, never `asyncAfter` (spike SB §4). The
/// same tick drives the policy's 2-minute cap. Permission-free (SB run C).
@MainActor
final class BreakpointSource {
    var onBreakpoint: (() -> Void)?
    var onTick: ((Date) -> Void)?

    private var detector = BreakpointDetector(own: Bundle.main.bundleIdentifier)
    private var observer: NSObjectProtocol?
    private var timer: Timer?

    func start() {
        observer = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
        ) { [weak self] note in
            let id = (note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.bundleIdentifier
            MainActor.assumeIsolated { self?.feed(.appActivated(id)) }
        }
        let t = Timer(timeInterval: 1, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.feed(.idle(Self.idleSeconds()))
                self.onTick?(Date())
            }
        }
        RunLoop.main.add(t, forMode: .common)
        timer = t
    }

    func stop() {
        if let o = observer { NSWorkspace.shared.notificationCenter.removeObserver(o) }
        timer?.invalidate()
        observer = nil; timer = nil
    }

    private func feed(_ s: BreakpointDetector.Signal) {
        if detector.feed(s) { onBreakpoint?() }
    }

    /// IOKit `HIDIdleTime` (ns) from `IOHIDSystem`; CG's any-input counter as the fallback.
    static func idleSeconds() -> TimeInterval {
        let entry = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOHIDSystem"))
        defer { if entry != 0 { IOObjectRelease(entry) } }
        if entry != 0,
           let v = IORegistryEntryCreateCFProperty(entry, "HIDIdleTime" as CFString, kCFAllocatorDefault, 0)?
               .takeRetainedValue() as? NSNumber {
            return v.doubleValue / 1e9
        }
        return CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: CGEventType(rawValue: ~0)!)
    }
}
