import Foundation

/// Standalone Swift test runner for `WidgetExtension/LiveAudioActivityModel.swift`, the audio Live
/// Activity's start / update / end state machine (compiles and runs directly on macOS via `swiftc`).
@main
struct LiveAudioActivityModelTests {
    static var passed = 0
    static var failed = 0

    static func expect(_ cond: @autoclosure () -> Bool, _ msg: String, file: String = #file, line: Int = #line) {
        if cond() {
            passed += 1
        } else {
            failed += 1
            fputs("FAIL \(file):\(line): \(msg)\n", stderr)
        }
    }

    static let t0 = Date(timeIntervalSince1970: 1_766_052_000)

    static func content(_ plan: LiveAudioPlan) -> LiveAudioContent? {
        switch plan {
        case .start(let c), .update(let c): return c
        case .keep, .end: return nil
        }
    }

    static func testNothingClaimedNothingShown() {
        var m = LiveAudioActivityModel()
        expect(m.reconcile(policy: .show, now: t0) == .keep, "no claim, no activity → keep")
        expect(m.shown == nil, "nothing shown")
    }

    static func testAudioStartsThenStopsEndsActivity() {
        var m = LiveAudioActivityModel()
        m.set(.web, LiveAudioClaim(mode: .dictate, sessionId: "s1", title: "Groceries"))
        let p1 = m.reconcile(policy: .show, now: t0)
        guard case .start(let c) = p1 else {
            expect(false, "first claim starts an activity, got \(p1)")
            return
        }
        expect(c.mode == .dictate && c.sessionId == "s1" && c.title == "Groceries", "start carries mode, session, title")
        expect(c.startedAt == t0, "timer starts at the claim")
        expect(m.reconcile(policy: .show, now: t0.addingTimeInterval(1)) == .keep, "same claim again → keep (no update spam)")

        // Audio stops → the activity ends at once.
        m.set(.web, nil)
        expect(m.reconcile(policy: .show, now: t0.addingTimeInterval(5)) == .end, "audio stops → activity ends")
        expect(m.shown == nil, "nothing shown after end")
        expect(m.reconcile(policy: .show, now: t0.addingTimeInterval(6)) == .keep, "end is reported once")
    }

    static func testModeChangeUpdatesAndKeepsTimer() {
        var m = LiveAudioActivityModel()
        m.set(.web, LiveAudioClaim(mode: .dictate, sessionId: "s1"))
        _ = m.reconcile(policy: .show, now: t0)
        m.set(.web, LiveAudioClaim(mode: .speak, sessionId: "s1"))
        let p = m.reconcile(policy: .show, now: t0.addingTimeInterval(30))
        guard case .update(let c) = p else {
            expect(false, "mode change updates, got \(p)")
            return
        }
        expect(c.mode == .speak, "updated mode is speak")
        expect(c.startedAt == t0, "same session: elapsed timer keeps counting from the first start")

        m.set(.web, LiveAudioClaim(mode: .speak, sessionId: "s2"))
        let p2 = m.reconcile(policy: .show, now: t0.addingTimeInterval(40))
        expect(content(p2)?.startedAt == t0.addingTimeInterval(40), "audio for another chat restarts the timer")
    }

    static func testPriorityAcrossSources() {
        var m = LiveAudioActivityModel()
        m.set(.nativeSpeak, LiveAudioClaim(mode: .speak))
        m.set(.web, LiveAudioClaim(mode: .record, sessionId: "s1", title: "Notes"))
        expect(m.winner?.mode == .record, "record beats speak")
        m.set(.call, LiveAudioClaim(mode: .call, sessionId: "s1"))
        expect(m.winner?.mode == .call, "call beats everything")
        expect(m.winner?.title == "Notes", "the native call borrows the web view's title for the same session")

        _ = m.reconcile(policy: .show, now: t0)
        m.set(.call, nil)
        expect(content(m.reconcile(policy: .show, now: t0))?.mode == .record, "call ends → falls back to the next claim, not end")
        m.set(.web, nil)
        expect(content(m.reconcile(policy: .show, now: t0))?.mode == .speak, "then to native read-aloud")
        m.set(.nativeSpeak, nil)
        expect(m.reconcile(policy: .show, now: t0) == .end, "last claim gone → end")
    }

    static func testClearAllIsTheStopButton() {
        var m = LiveAudioActivityModel()
        m.set(.web, LiveAudioClaim(mode: .talk, sessionId: "s1"))
        m.set(.call, LiveAudioClaim(mode: .call, sessionId: "s1"))
        _ = m.reconcile(policy: .show, now: t0)
        m.clearAll()
        expect(m.reconcile(policy: .show, now: t0) == .end, "Stop / app termination drops every claim → end")
    }

    static func testTitlePrivacyFollowsPreviewSetting() {
        var m = LiveAudioActivityModel()
        m.set(.web, LiveAudioClaim(mode: .talk, sessionId: "s1", title: "Salary negotiation"))
        let shown = m.desired(policy: .show, now: t0)
        expect(shown?.title == "Salary negotiation" && shown?.titlePrivate == false, "previews always → title shown")
        let locked = m.desired(policy: .hideWhenLocked, now: t0)
        expect(locked?.title == "Salary negotiation" && locked?.titlePrivate == true, "previews when unlocked → redacted while locked")
        let never = m.desired(policy: .never, now: t0)
        expect(never?.title == nil && never?.titlePrivate == false, "previews never → no title sent at all")

        _ = m.reconcile(policy: .show, now: t0)
        expect(content(m.reconcile(policy: .never, now: t0))?.title == nil, "a policy change updates the running activity")
    }

    static func testTitleShortening() {
        expect(LiveAudioActivityModel.shorten("  short   title ") == "short title", "whitespace collapsed")
        expect(LiveAudioActivityModel.shorten("   ") == nil, "blank → nil")
        let long = "Implement the iOS Live Activity for every audio session now"
        let s = LiveAudioActivityModel.shorten(long)!
        expect(s.count <= LiveAudioActivityModel.maxTitleLength, "shortened to at most the limit (\(s.count))")
        expect(s.hasSuffix("…"), "ellipsis on a cut title")
        expect(!s.dropLast().hasSuffix(" "), "cut at a word, no trailing space")
        let noSpaces = String(repeating: "x", count: 80)
        expect(LiveAudioActivityModel.shorten(noSpaces)!.count == LiveAudioActivityModel.maxTitleLength, "hard cut without spaces")
    }

    static func testOrphansOnRelaunch() {
        // A relaunch owns no activity: every activity a killed process left behind is ended.
        expect(LiveAudioActivityModel.orphans(existing: ["a", "b"], owned: nil) == ["a", "b"], "relaunch: all existing activities are orphans")
        expect(LiveAudioActivityModel.orphans(existing: ["a", "b"], owned: "b") == ["a"], "the owned activity survives")
        expect(LiveAudioActivityModel.orphans(existing: [], owned: nil).isEmpty, "nothing to end")
    }

    static func testActivityGoneRestartsOnNextClaim() {
        var m = LiveAudioActivityModel()
        m.set(.web, LiveAudioClaim(mode: .dictate))
        _ = m.reconcile(policy: .show, now: t0)
        m.activityGone() // request failed / system ended it
        guard case .start = m.reconcile(policy: .show, now: t0) else {
            expect(false, "after the activity is gone, a live claim starts a new one")
            return
        }
        expect(true, "restart after gone")
    }

    static func testStaleDateAndDeepLink() {
        expect(LiveAudioActivityModel.staleDate(from: t0) == t0.addingTimeInterval(600), "stale after 10 minutes without refresh")
        expect(LiveAudioActivityModel.refreshEvery < LiveAudioActivityModel.staleAfter, "refresh before it goes stale")
        expect(LiveAudioActivityModel.deepLink(sessionId: "01a24229-195c-7768") .absoluteString == "theuth://c/01a24229-195c-7768", "chat deep link")
        expect(LiveAudioActivityModel.deepLink(sessionId: nil).absoluteString == "theuth://", "no session → open the app")
        expect(LiveAudioActivityModel.deepLink(sessionId: "../etc").absoluteString == "theuth://", "unsafe id rejected")
    }

    static func testWireModeParsing() {
        expect(LiveAudioMode(wire: "dictate") == .dictate, "raw value")
        expect(LiveAudioMode(wire: " Talking ") == .talk, "label")
        expect(LiveAudioMode(wire: "") == nil, "empty → release")
        expect(LiveAudioMode(wire: "bogus") == nil, "unknown → nil")
        expect(LiveAudioSource(rawValue: "native_speak") == .nativeSpeak, "native source wire name")
    }

    static func main() {
        testNothingClaimedNothingShown()
        testAudioStartsThenStopsEndsActivity()
        testModeChangeUpdatesAndKeepsTimer()
        testPriorityAcrossSources()
        testClearAllIsTheStopButton()
        testTitlePrivacyFollowsPreviewSetting()
        testTitleShortening()
        testOrphansOnRelaunch()
        testActivityGoneRestartsOnNextClaim()
        testStaleDateAndDeepLink()
        testWireModeParsing()

        if failed > 0 {
            fputs("LiveAudioActivityModelTests: \(passed) passed, \(failed) failed\n", stderr)
            exit(1)
        }
        print("LiveAudioActivityModelTests: all \(passed) assertions passed")
    }
}
