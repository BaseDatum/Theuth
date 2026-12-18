import ActivityKit
import CoreFoundation
import Foundation
import UIKit
import UserNotifications

/// Objective-C visible bridge compiled into `desktop_iOS` that owns the audio Live Activity
/// (`WidgetExtension/LiveAudioActivityWidget.swift` draws it). Every audio producer reports here:
/// - the web view's `speech.ts` holders through `crates/desktop/src/ios_live_activity.rs`
///   (`claimSource:mode:session:title:` with source `web`);
/// - the native CallKit call through `ios_call.rs` (source `call`);
/// - the native "Read aloud" player in `AudioHostBridge.swift` (source `native_speak`).
/// `LiveAudioActivityModel` decides what shows; this class only talks to ActivityKit. Everything runs
/// on the main queue. Where Live Activities are unavailable or switched off it does nothing.
@objc(TheuthLiveActivityBridge)
public final class TheuthLiveActivityBridge: NSObject {
    private static let shared = TheuthLiveActivityBridge()

    /// In-process twin of the Darwin notification, posted by `StopTheuthAudioIntent` in the app.
    static let stopNotification = Notification.Name(theuthAudioStopDarwinName)
    /// A release and a claim in the same breath (dictation → read-aloud) become one update.
    private static let coalesce: TimeInterval = 0.25

    private var model = LiveAudioActivityModel()
    private var activity: Activity<TheuthAudioActivityAttributes>?
    private var policy: LiveAudioTitlePolicy = .hideWhenLocked
    private var pending: DispatchWorkItem?
    private var refreshTimer: Timer?
    private var stopHandler: (@convention(c) () -> Void)?
    private var didSetup = false
    /// The user swiped the activity away: do not bring it back until this audio session ends.
    private var suppressed = false

    // MARK: - Objective-C surface

    /// Called once from Rust at launch with the C function that ends the audio session app-wide
    /// (stops a CallKit call, tells the web view to stop). Ends activities a killed process left behind.
    @objc(setupWithStopHandler:)
    public static func setup(stopHandler: UnsafeRawPointer?) {
        onMain { shared.setup(stopHandler) }
    }

    /// `source`: `web` | `call` | `native_speak`; `mode`: `call` | `talk` | `dictate` | `record` |
    /// `speak`, or empty to release the source's claim. Empty `session` / `title` mean unknown.
    @objc(claimSource:mode:session:title:)
    public static func claim(_ source: NSString, mode: NSString, session: NSString, title: NSString) {
        let src = LiveAudioSource(rawValue: source as String)
        let m = LiveAudioMode(wire: mode as String)
        let s = session as String
        let t = title as String
        onMain {
            guard let src else { return }
            shared.set(src, m.map { LiveAudioClaim(mode: $0, sessionId: s, title: t) })
        }
    }

    /// Same as `claim` for Swift callers in this target.
    static func set(_ source: LiveAudioSource, _ claim: LiveAudioClaim?) {
        onMain { shared.set(source, claim) }
    }

    /// Drop every claim and end the activity now (app exit paths).
    @objc public static func endAll() {
        onMain {
            shared.model.clearAll()
            shared.apply()
        }
    }

    /// The Stop button: end the audio session everywhere, then the activity.
    @objc public static func requestStop() {
        onMain { shared.stop() }
    }

    // MARK: - Lifecycle

    private func setup(_ handler: UnsafeRawPointer?) {
        if let handler {
            stopHandler = unsafeBitCast(handler, to: (@convention(c) () -> Void).self)
        }
        guard !didSetup else { return }
        didSetup = true

        // A relaunch owns no activity: whatever is still up belongs to a process that died.
        endOrphans()

        let nc = NotificationCenter.default
        nc.addObserver(forName: UIApplication.willTerminateNotification, object: nil, queue: .main) { _ in
            TheuthLiveActivityBridge.shared.terminate()
        }
        nc.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { _ in
            TheuthLiveActivityBridge.shared.refreshPolicy()
        }
        nc.addObserver(forName: Self.stopNotification, object: nil, queue: nil) { _ in
            TheuthLiveActivityBridge.requestStop()
        }
        CFNotificationCenterAddObserver(
            CFNotificationCenterGetDarwinNotifyCenter(),
            Unmanaged.passUnretained(self).toOpaque(),
            { _, _, _, _, _ in TheuthLiveActivityBridge.requestStop() },
            theuthAudioStopDarwinName as CFString,
            nil,
            .deliverImmediately
        )
        refreshPolicy()
    }

    private func set(_ source: LiveAudioSource, _ claim: LiveAudioClaim?) {
        model.set(source, claim)
        schedule()
    }

    private func stop() {
        stopHandler?()
        TheuthAudioBridge.stopPlayback()
        model.clearAll()
        apply()
    }

    private func terminate() {
        model.clearAll()
        pending?.cancel()
        pending = nil
        stopRefresh()
        activity = nil
        // The process is about to go: end synchronously (bounded) so nothing stale is left on screen.
        let all = Activity<TheuthAudioActivityAttributes>.activities
        guard !all.isEmpty else { return }
        let done = DispatchSemaphore(value: 0)
        Task.detached {
            for a in all {
                await a.end(nil, dismissalPolicy: .immediate)
            }
            done.signal()
        }
        _ = done.wait(timeout: .now() + 1.5)
    }

    private func endOrphans() {
        let owned = activity?.id
        let all = Activity<TheuthAudioActivityAttributes>.activities
        let ids = LiveAudioActivityModel.orphans(existing: all.map(\.id), owned: owned)
        let orphans = all.filter { ids.contains($0.id) }
        guard !orphans.isEmpty else { return }
        Task.detached {
            for a in orphans {
                await a.end(nil, dismissalPolicy: .immediate)
            }
        }
    }

    // MARK: - Reconcile

    private func schedule() {
        pending?.cancel()
        let work = DispatchWorkItem { [weak self] in self?.apply() }
        pending = work
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.coalesce, execute: work)
    }

    private func apply() {
        pending?.cancel()
        pending = nil
        if model.winner == nil { suppressed = false }
        let now = Date()
        switch model.reconcile(policy: policy, now: now) {
        case .keep:
            break
        case .start(let content):
            start(content, now: now)
        case .update(let content):
            if let a = activity {
                let next = ActivityContent(
                    state: TheuthAudioActivityAttributes.ContentState(content),
                    staleDate: LiveAudioActivityModel.staleDate(from: now)
                )
                Task { await a.update(next) }
            } else {
                start(content, now: now)
            }
        case .end:
            endActivity()
        }
    }

    private func start(_ content: LiveAudioContent, now: Date) {
        guard !suppressed, ActivityAuthorizationInfo().areActivitiesEnabled else {
            model.activityGone()
            return
        }
        do {
            let a = try Activity.request(
                attributes: TheuthAudioActivityAttributes(),
                content: ActivityContent(
                    state: TheuthAudioActivityAttributes.ContentState(content),
                    staleDate: LiveAudioActivityModel.staleDate(from: now)
                ),
                pushType: nil
            )
            activity = a
            startRefresh()
            watch(a)
        } catch {
            // Not in the foreground, too many activities, disabled per app: degrade silently.
            NSLog("TheuthLiveActivityBridge: request failed: %@", error.localizedDescription)
            model.activityGone()
        }
    }

    private func watch(_ a: Activity<TheuthAudioActivityAttributes>) {
        let id = a.id
        Task {
            for await state in a.activityStateUpdates {
                guard state == .dismissed || state == .ended else { continue }
                await MainActor.run {
                    let me = TheuthLiveActivityBridge.shared
                    guard me.activity?.id == id else { return }
                    me.activity = nil
                    me.stopRefresh()
                    me.model.activityGone()
                    if state == .dismissed { me.suppressed = true }
                }
                break
            }
        }
    }

    private func endActivity() {
        stopRefresh()
        guard let a = activity else { return }
        activity = nil
        Task { await a.end(nil, dismissalPolicy: .immediate) }
    }

    /// Re-arm `staleDate` while audio keeps running; a process that stops refreshing (killed,
    /// crashed) leaves an activity that reads as ended within `staleAfter`.
    private func startRefresh() {
        stopRefresh()
        let t = Timer(timeInterval: LiveAudioActivityModel.refreshEvery, repeats: true) { _ in
            let me = TheuthLiveActivityBridge.shared
            guard let a = me.activity, let shown = me.model.shown else { return }
            let next = ActivityContent(
                state: TheuthAudioActivityAttributes.ContentState(shown),
                staleDate: LiveAudioActivityModel.staleDate(from: Date())
            )
            Task { await a.update(next) }
        }
        RunLoop.main.add(t, forMode: .common)
        refreshTimer = t
    }

    private func stopRefresh() {
        refreshTimer?.invalidate()
        refreshTimer = nil
    }

    /// The app's lock-screen content control is iOS's notification "Show Previews" for theuth.
    private func refreshPolicy() {
        UNUserNotificationCenter.current().getNotificationSettings { settings in
            let next: LiveAudioTitlePolicy
            switch settings.showPreviewsSetting {
            case .always: next = .show
            case .never: next = .never
            case .whenAuthenticated: next = .hideWhenLocked
            @unknown default: next = .hideWhenLocked
            }
            DispatchQueue.main.async {
                let me = TheuthLiveActivityBridge.shared
                guard me.policy != next else { return }
                me.policy = next
                me.schedule()
            }
        }
    }

    private static func onMain(_ body: @escaping () -> Void) {
        if Thread.isMainThread {
            body()
        } else {
            DispatchQueue.main.async(execute: body)
        }
    }
}
