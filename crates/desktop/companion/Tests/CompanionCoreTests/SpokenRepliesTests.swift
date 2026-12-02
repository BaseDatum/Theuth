import Testing
import Foundation
@testable import CompanionCore

/// Records the engine calls; `gate` holds the `speak` reply until the test releases it.
private actor FakeSpeechClient: SpeechClient {
    var speaks: [(session: String, text: String)] = []
    var stops: [String?] = []
    private var gate: CheckedContinuation<Void, Never>?
    private var gated = false
    private var n = 0

    func hold() { gated = true }
    func release() { gated = false; gate?.resume(); gate = nil }

    func speak(session: String, text: String) async throws -> String {
        speaks.append((session, text))
        if gated { await withCheckedContinuation { gate = $0 } }
        n += 1
        return "sp-\(n)"
    }

    func stopSpeaking(id: String?) async throws { stops.append(id) }

    /// The Speaker's `stop_speaking` runs in its own Task; wait for it (bounded, so a missing stop fails instead of hanging).
    func awaitStops(_ n: Int) async -> [String?] {
        for _ in 0..<2000 where stops.count < n { await Task.yield() }
        return stops
    }
}

@MainActor
private final class FakeSink: SpeechSink {
    var expected: [String] = []
    /// Mirrors `SpeechPlayer.expecting`: set by `expect`, cleared by `stop`.
    var expecting: String?
    var stops = 0
    func expect(session: String) { expected.append(session); expecting = session }
    func stop() { stops += 1; expecting = nil }
}

private func reply(_ text: String, finished: Bool, failure: String? = nil) -> AskReply {
    var r = AskReply(session: "desk")
    r.text = text; r.finished = finished; r.failure = failure
    return r
}

struct SpokenRepliesSettingsTests {
    @Test func offUntilSetAndFallsBackToLegacyKeys() throws {
        let suite = "io.theuth.mac.companion.tests.\(UUID().uuidString)"
        let d = try #require(UserDefaults(suiteName: suite))
        defer { d.removePersistentDomain(forName: suite) }
        #expect(SpokenReplies.agent(d) == false)
        d.set(true, forKey: "voiceKeySpeak")
        #expect(SpokenReplies.agent(d) == true, "legacy voiceKeySpeak ORs in until agentSpeak is explicitly set")
        d.set(false, forKey: SpokenReplies.agentSpeakKey)
        #expect(SpokenReplies.agent(d) == false, "explicit agentSpeak wins over legacy keys")
        d.set(true, forKey: SpokenReplies.agentSpeakKey)
        #expect(SpokenReplies.agent(d) == true)
    }

    @Test func askSpeakDecision() {
        let final = reply("All green.", finished: true)
        #expect(SpokenReplies.shouldSpeak(enabled: true, reply: final))
        #expect(!SpokenReplies.shouldSpeak(enabled: false, reply: final), "off: nothing is spoken")
        #expect(!SpokenReplies.shouldSpeak(enabled: true, reply: reply("All gr", finished: false)), "partials wait")
        #expect(!SpokenReplies.shouldSpeak(enabled: true, reply: reply("", finished: true)), "empty says nothing")
        #expect(!SpokenReplies.shouldSpeak(enabled: true, reply: reply("partial", finished: true, failure: "the turn failed")), "a failure says nothing")
    }
}

@MainActor
struct SpeakerTests {
    @Test func speaksThenStopsTheEngineUtteranceById() async {
        let client = FakeSpeechClient(), sink = FakeSink()
        let s = Speaker(sink: sink); s.client = client
        await s.speak("All green.", on: "desk", from: .agent).value
        #expect(s.surface == .agent && s.id == "sp-1")
        #expect(sink.expected == ["desk"])
        let spoke = await client.speaks
        #expect(spoke.count == 1 && spoke[0].text == "All green." && spoke[0].session == "desk")
        s.stop()
        #expect(s.surface == nil && s.id == nil && sink.stops >= 1)
        #expect(await client.awaitStops(1) == ["sp-1"], "Esc / a new ask stops the current id, nothing else")
        s.stop()
        #expect(await client.awaitStops(2) == ["sp-1"], "nothing speaking: no second stop")
    }

    @Test func aNewSpeakSilencesThePreviousOneFirst() async {
        let client = FakeSpeechClient(), sink = FakeSink()
        let s = Speaker(sink: sink); s.client = client
        await s.speak("first reply", on: "desk", from: .agent).value
        await s.speak("second reply", on: "desk", from: .agent).value
        #expect(await client.awaitStops(1) == ["sp-1"])
        #expect(s.surface == .agent && s.id == "sp-2")
    }

    @Test func anIdLandingAfterStopIsStoppedAtOnce() async {
        let client = FakeSpeechClient(), sink = FakeSink()
        let s = Speaker(sink: sink); s.client = client
        await client.hold()
        let t = s.speak("late", on: "desk", from: .agent)
        var spins = 0
        while await client.speaks.isEmpty, spins < 2000 { spins += 1; await Task.yield() }
        s.stop()
        #expect(s.surface == nil)
        #expect(await client.stops.isEmpty)
        await client.release()
        await t.value
        #expect(s.id == nil && s.surface == nil, "the late id is not adopted")
        #expect(await client.awaitStops(1) == ["sp-1"], "…but the engine is told to stop it")
    }

    @Test func playbackEndingClearsTheSurface() async {
        let client = FakeSpeechClient(), sink = FakeSink()
        let s = Speaker(sink: sink); s.client = client
        await s.speak("done soon", on: "desk", from: .agent).value
        s.ended("other-id")
        #expect(s.surface == .agent, "a foreign id is not ours")
        s.ended("sp-1")
        #expect(s.surface == nil && s.id == nil)
        #expect(await client.awaitStops(1).isEmpty, "a natural end sends no stop_speaking")
    }

    @Test func speakFailureGoesQuiet() async {
        struct Refusing: SpeechClient {
            func speak(session: String, text: String) async throws -> String { throw URLError(.cannotConnectToHost) }
            func stopSpeaking(id: String?) async throws {}
        }
        let sink = FakeSink()
        let s = Speaker(sink: sink); s.client = Refusing()
        await s.speak("x", on: "desk", from: .agent).value
        #expect(s.surface == nil && s.id == nil && sink.expecting == nil, "no utterance will come: the sink stops waiting for one")
    }
}
