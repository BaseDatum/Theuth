import Testing
import Foundation
import TheuthKit
@testable import CompanionCore

// `#expect` captures its operands as immutable values, so every mutating reducer call is hoisted into a `let`.

private let t0 = Date(timeIntervalSince1970: 1_791_448_800)

/// An attention item without an `alert` (must never notify).
private func unalerted(_ id: String, _ kind: AttentionKind, agent: String = "w2", detail: String? = nil, engineDecides: Bool = false) -> AttentionItem {
    AttentionItem(id: id, kind: kind, title: "title \(id)", detail: detail, atMs: 1_791_448_000_000, agent: agent,
                  approval: kind == .approval ? "ap-\(id)" : nil, alert: nil, engineDecides: engineDecides)
}

/// An attention item carrying an engine `alert` (or explicitly blanked).
private func alerted(_ id: String, _ kind: AttentionKind, _ cls: AlertClass = .needsYou, episode: UInt64 = 1,
                     blanked: Bool = false, agent: String = "w2", session: String = "s1", detail: String? = nil) -> AttentionItem {
    AttentionItem(id: id, kind: kind, title: "title \(id)", detail: detail, atMs: 1_791_448_000_000, agent: agent, session: session,
                  approval: kind == .approval ? "ap-\(id)" : nil,
                  alert: blanked ? nil : Alert(id: "\(id)@\(episode)", cls: cls, why: "why \(id)", atMs: episode),
                  engineDecides: true)
}

private func at(_ s: TimeInterval) -> Date { t0.addingTimeInterval(s) }

/// A policy primed with an empty list so every later item is "new".
private func primed(_ prefs: NotificationPrefs = NotificationPrefs()) -> NotificationPolicy {
    var p = NotificationPolicy(prefs: prefs)
    _ = p.update(items: [], now: at(-1))
    return p
}

struct PolicyClassTests {
    @Test func onlyAlertBearingItemsNotify() {
        // Without an alert, every kind maps to `.never` and never posts — regardless of `engineDecides`.
        let allKinds: [AttentionKind] = [.approval, .ask, .decision, .secret, .handoff, .review, .hire, .finished, .blocked, .budget, .node, .show, .resume, .other("later")]
        #expect(allKinds.allSatisfy { NotificationPolicy.classOf(unalerted("x", $0)) == .never })
        #expect(allKinds.allSatisfy { NotificationPolicy.classOf(unalerted("x", $0, engineDecides: true)) == .never })
        #expect(NotificationPolicy.classOf(unalerted("b", .budget, detail: "paused at the cap")) == .never)

        var p = primed()
        let items = allKinds.enumerated().map { i, k in unalerted("\(k.rawValue):\(i)", k, detail: k == .budget ? "paused at the cap" : nil) }
        #expect(p.update(items: items, now: t0).isEmpty)
        #expect(p.heldCount == 0 && !p.inFlood)
        #expect(p.breakpoint(now: at(1)).isEmpty)
        #expect(p.tick(now: at(130)).isEmpty)

        // With an alert, the engine's AlertClass rules: needs_you → blocking, finished → deferrable.
        #expect(NotificationPolicy.classOf(alerted("review:1", .review, .needsYou)) == .blocking)
        #expect(NotificationPolicy.classOf(alerted("budget:1", .budget, .needsYou, detail: "paused at the cap")) == .blocking)
        #expect(NotificationPolicy.classOf(alerted("finished:1", .finished, .finished)) == .deferrable)
        #expect(NotificationPolicy.classOf(alerted("ask:1", .ask, .finished)) == .deferrable)
    }

    @Test func blockingAlertIsImmediateActiveSilent() throws {
        var p = primed()
        let out = p.update(items: [alerted("ask:1", .ask, .needsYou), unalerted("approval:1", .approval), unalerted("show:1", .show)], now: t0)
        #expect(out.post.count == 1)
        let b = try #require(out.post.first)
        #expect(b.id == "ask:1@1" && b.body == "why ask:1" && b.category == .question && b.level == .active && b.sound == false && b.thread == "w2" && b.itemIds == ["ask:1"])
        #expect(out.withdraw.isEmpty)
    }

    @Test func firstSnapshotIsSeededNotPosted() {
        var p = NotificationPolicy()
        let seed = p.update(items: [alerted("ask:old", .ask, .needsYou), alerted("finished:old", .finished, .finished)], now: t0)
        #expect(seed.isEmpty)
        let out = p.update(items: [alerted("ask:old", .ask, .needsYou), alerted("finished:old", .finished, .finished), alerted("ask:new", .ask, .needsYou)], now: at(1))
        #expect(out.post.map(\.id) == ["ask:new@1"], "only the genuinely new alert posts")
    }
}

struct PolicyDeferralTests {
    @Test func heldUntilBreakpointThenOneBatch() throws {
        var prefs = NotificationPrefs()
        prefs.blocking = .atBreak
        var p = primed(prefs)
        let a = p.update(items: [alerted("review:1", .review, .needsYou)], now: t0)
        let b2 = p.update(items: [alerted("review:1", .review, .needsYou), alerted("finished:1", .finished, .finished, agent: "w1")], now: at(10))
        #expect(a.isEmpty && b2.isEmpty && p.heldCount == 2)
        let early = p.tick(now: at(60))
        #expect(early.isEmpty, "the cap has not elapsed")
        let out = p.breakpoint(now: at(70))
        #expect(out.post.count == 1)
        let b = try #require(out.post.first)
        #expect(b.category == .batch && b.level == .passive && b.sound == false && b.body == "1 for later · 1 finished")
        #expect(Set(b.itemIds) == ["review:1", "finished:1"])
        #expect(p.heldCount == 0)
    }

    @Test func blankingAHeldItemsAlertDropsItFromTheBatch() {
        var p = primed()
        _ = p.update(items: [alerted("finished:1", .finished, .finished), alerted("finished:2", .finished, .finished)], now: t0)
        #expect(p.heldCount == 2)
        // Engine blanks alert on finished:1 (e.g. user viewed the session) before the breakpoint.
        _ = p.update(items: [alerted("finished:1", .finished, .finished, blanked: true), alerted("finished:2", .finished, .finished)], now: at(5))
        #expect(p.heldCount == 1)
        let out = p.breakpoint(now: at(10))
        #expect(out.post.map(\.id) == ["finished:2@1"] && out.post.map(\.itemIds) == [["finished:2"]])
    }

    @Test func singleHeldItemKeepsItsOwnCategory() {
        var p = primed()
        _ = p.update(items: [alerted("finished:1", .finished, .finished)], now: t0)
        let out = p.breakpoint(now: at(5))
        #expect(out.post.map(\.category) == [.finished] && out.post.map(\.level) == [.passive] && out.post.map(\.sound) == [false])
    }

    @Test func twoMinuteCapReleasesWithoutBreakpoint() {
        var p = primed()
        _ = p.update(items: [alerted("finished:1", .finished, .finished)], now: t0)
        let before = p.tick(now: at(119))
        let after = p.tick(now: at(120))
        #expect(before.isEmpty && after.post.map(\.id) == ["finished:1@1"])
    }

    @Test func steadyStateOneDeferrablePerTwoMinutes() {
        var p = primed()
        _ = p.update(items: [alerted("finished:1", .finished, .finished)], now: t0)
        let first = p.breakpoint(now: at(1))
        #expect(first.post.count == 1)
        _ = p.update(items: [alerted("finished:1", .finished, .finished), alerted("finished:2", .finished, .finished)], now: at(30))
        let inWindow = p.breakpoint(now: at(40))
        #expect(inWindow.isEmpty, "held even at a breakpoint inside the rate window")
        let edge = p.tick(now: at(120))
        let past = p.tick(now: at(121))
        #expect(edge.isEmpty && past.post.map(\.id) == ["finished:2@1"], "the pending breakpoint releases once the window passes")
    }

    @Test func perClassModesOverrideTheDefaults() {
        var prefs = NotificationPrefs()
        prefs.blocking = .atBreak
        prefs.deferrable = .immediate
        var p = primed(prefs)
        let out = p.update(items: [alerted("ask:1", .ask, .needsYou), alerted("finished:1", .finished, .finished)], now: t0)
        #expect(out.post.map(\.id) == ["finished:1@1"] && out.post.map(\.level) == [.passive])
        #expect(p.heldCount == 1)
        let released = p.breakpoint(now: at(1))
        #expect(released.post.map(\.id) == ["ask:1@1"])
    }
}

struct PolicyFloodPauseWithdrawTests {
    @Test func floodOnlyCountsAlertBearingNeedsYouItems() {
        var p = primed()
        // 12 unalerted items must never enter flood or post a summary banner.
        let unalertedItems = (1...12).map { unalerted("ask:\($0)", .ask, agent: "w\($0)") }
        #expect(p.update(items: unalertedItems, now: t0).isEmpty && !p.inFlood)

        // 12 alert-bearing needs_you items enter flood with one summary banner.
        var items = (1...11).map { alerted("ask:\($0)", .ask, .needsYou, agent: "w\($0)") }
        let enter = p.update(items: items, now: at(1))
        #expect(enter.post.map(\.id) == [Banner.floodId])
        #expect(enter.post.first?.body == "11 agents need you — open the panel")
        #expect(p.inFlood)
        items.append(alerted("ask:12", .ask, .needsYou))
        let more = p.update(items: items, now: at(2))
        #expect(more.isEmpty, "no per-item banners while flooded")
        let refreshed = p.breakpoint(now: at(3))
        #expect(refreshed.post.map(\.body) == ["12 agents need you — open the panel"], "the count refreshes at a breakpoint")
        let drained = p.update(items: Array(items.prefix(5)), now: at(4))
        #expect(drained.withdraw == [Banner.floodId] && !p.inFlood)
    }

    @Test func floodStaysSilentWhenBlockingIsOff() {
        var prefs = NotificationPrefs()
        prefs.blocking = .off
        var p = primed(prefs)
        let items = (1...12).map { alerted("ask:\($0)", .ask, .needsYou, agent: "w\($0)") }
        #expect(p.update(items: items, now: t0).isEmpty && !p.inFlood)
    }

    @Test func answeredElsewhereWithdrawsItsBanner() throws {
        var p = primed()
        _ = p.update(items: [alerted("ask:1", .ask, .needsYou), alerted("ask:2", .ask, .needsYou)], now: t0)
        let out = p.update(items: [alerted("ask:2", .ask, .needsYou)], now: at(1))
        #expect(out.withdraw == ["ask:1@1"] && out.post.isEmpty)
        // A held item that disappears is dropped silently; a batch is withdrawn once every item is gone.
        _ = p.update(items: [alerted("ask:2", .ask, .needsYou), alerted("finished:1", .finished, .finished), alerted("finished:2", .finished, .finished)], now: at(2))
        let batch = try #require(p.breakpoint(now: at(3)).post.first)
        let partial = p.update(items: [alerted("ask:2", .ask, .needsYou), alerted("finished:2", .finished, .finished)], now: at(4))
        let gone = p.update(items: [alerted("ask:2", .ask, .needsYou)], now: at(5))
        #expect(partial.withdraw.isEmpty && gone.withdraw == [batch.id])
    }

    @Test func pauseDeliversNothingAndEndsOnTick() {
        var p = primed()
        p.pause(until: at(3600))
        let a = p.update(items: [alerted("ask:1", .ask, .needsYou), alerted("finished:1", .finished, .finished)], now: t0)
        let b = p.breakpoint(now: at(1))
        #expect(a.isEmpty && b.isEmpty)
        #expect(p.isPaused(now: at(3599)) && !p.isPaused(now: at(3600)))
        _ = p.tick(now: at(3600))
        #expect(p.pausedUntil == nil)
        let after = p.update(items: [alerted("ask:1", .ask, .needsYou), alerted("ask:2", .ask, .needsYou)], now: at(3601))
        #expect(after.post.map(\.id) == ["ask:2@1"], "the item that arrived during the pause was seen")
    }
}

struct BreakpointDetectorTests {
    @Test func appSwitchFiresOncePerChangeAndIgnoresSelf() {
        var d = BreakpointDetector(own: "io.theuth.mac.companion")
        let r = [d.feed(.appActivated("io.theuth.mac")), d.feed(.appActivated("com.apple.Safari")),
                 d.feed(.appActivated("com.apple.Safari")), d.feed(.appActivated("io.theuth.mac.companion")),
                 d.feed(.appActivated("io.theuth.mac"))]
        #expect(r == [false, true, false, false, true], "seed · switch · same app · our own panel · switch")
    }

    @Test func idleFiresOncePerStretch() {
        var d = BreakpointDetector(own: nil)
        let r = [d.feed(.idle(19.9)), d.feed(.idle(20)), d.feed(.idle(21)), d.feed(.idle(90)), d.feed(.idle(0.3)), d.feed(.idle(20.5))]
        #expect(r == [false, true, false, false, false, true], "once per pause; typing resumed → a new pause fires again")
    }
}

struct SettingsPersistenceTests {
    @Test func roundTripAndDefaults() throws {
        let suite = "io.theuth.mac.companion.tests.\(UUID().uuidString)"
        let d = try #require(UserDefaults(suiteName: suite))
        defer { d.removePersistentDomain(forName: suite) }
        #expect(CompanionSettings.load(from: d) == CompanionSettings(), "empty defaults = the design's defaults")
        var s = CompanionSettings()
        s.railSide = "left"; s.railPresence = .alwaysSliver; s.undoDelay = 7
        s.keys.set(Chord(chars: "n", keyCode: 45), for: .next)
        s.notify.blocking = .atBreak; s.notify.deferrable = .off; s.launchAtLogin = true
        s.save(to: d)
        var back = CompanionSettings.load(from: d)
        #expect(back.undoDelay == 5, "clamped 0–5")
        back.undoDelay = 7
        #expect(back == s)
        // W1's keys are the ones the Store and the rail already read.
        #expect(d.string(forKey: "railSide") == "left" && d.double(forKey: "undoDelay") == 5)
        #expect(String(decoding: s.loginItemJSON, as: UTF8.self) == "{ \"launch_at_login\": true }\n")
    }

    @Test func railDotAndTopAreOffByDefaultAndOldInstallsReadAsDefaults() throws {
        let suite = "io.theuth.mac.companion.tests.\(UUID().uuidString)"
        let d = try #require(UserDefaults(suiteName: suite))
        defer { d.removePersistentDomain(forName: suite) }
        // An install that predates the setting: only the keys it already wrote.
        d.set("left", forKey: "railSide")
        d.set("alwaysSliver", forKey: "railPresence")
        d.set(true, forKey: "railPills")
        let old = CompanionSettings.load(from: d)
        #expect(old.railCollapsedShape == .sliver)
        #expect(old.railSide == "left" && old.railDock == .left)
        #expect(CompanionSettings().railCollapsedShape == .sliver && CompanionSettings().railDock == .right)
        #expect(d.object(forKey: "railCollapsedShape") == nil, "loading never writes the new key")
    }

    @Test func railDotAndTopRoundTripUnderTheirOwnKeys() throws {
        let suite = "io.theuth.mac.companion.tests.\(UUID().uuidString)"
        let d = try #require(UserDefaults(suiteName: suite))
        defer { d.removePersistentDomain(forName: suite) }
        var s = CompanionSettings()
        s.railCollapsedShape = .dot
        s.railSide = "top"
        s.save(to: d)
        #expect(d.string(forKey: "railCollapsedShape") == "dot" && d.string(forKey: "railSide") == "top")
        let back = CompanionSettings.load(from: d)
        #expect(back == s && back.railDock == .top && back.railCollapsedShape == .dot)
        // An unknown stored value is the default, not a crash or a hidden rail.
        d.set("bottom", forKey: "railSide")
        d.set("blob", forKey: "railCollapsedShape")
        let junk = CompanionSettings.load(from: d)
        #expect(junk.railSide == "right" && junk.railCollapsedShape == .sliver)
    }

    @Test func w2CollapseToggleMigratesToPresence() throws {
        let suite = "io.theuth.mac.companion.tests.\(UUID().uuidString)"
        let d = try #require(UserDefaults(suiteName: suite))
        defer { d.removePersistentDomain(forName: suite) }
        d.set(false, forKey: "railCollapse")
        #expect(CompanionSettings.load(from: d).railPresence == .expanded)
        d.set(true, forKey: "railCollapse")
        #expect(CompanionSettings.load(from: d).railPresence == .sliverWhenQuiet)
        d.set("alwaysSliver", forKey: "railPresence")
        #expect(CompanionSettings.load(from: d).railPresence == .alwaysSliver, "the new key wins")
    }

    @Test func schemaV2MigrationPriorityAndIdempotency() throws {
        let c1 = Chord(chars: "1", keyCode: 18, modifiers: [.control, .option])
        let c2 = Chord(chars: "2", keyCode: 19, modifiers: [.control, .option])
        let c3 = Chord(chars: "3", keyCode: 20, modifiers: [.control, .option])
        let dictChord = Chord(chars: "x", keyCode: 7, modifiers: [.control, .option])
        func encode(_ map: [String: Chord?]) throws -> String {
            String(decoding: try JSONEncoder().encode(map), as: UTF8.self)
        }

        // Case 1: openAskBar wins over command and openPanel; removed keys dropped; dictateAnywhere preserved
        do {
            let suite = "io.theuth.mac.companion.migrate1.\(UUID().uuidString)"
            let d = try #require(UserDefaults(suiteName: suite))
            defer { d.removePersistentDomain(forName: suite) }
            d.set(try encode([
                "openAskBar": c1,
                "command": c2,
                "openPanel": c3,
                "openAgents": c3,
                "meetingPtt": c3,
                "dictateAnywhere": dictChord,
            ]), forKey: CompanionSettings.Key.keyOverrides.rawValue)
            d.set(true, forKey: SpokenReplies.legacyAskKey)
            d.set("automatic", forKey: "gesture.command")
            d.set("automatic", forKey: "gesture.ask")

            let s = CompanionSettings.load(from: d)
            #expect(d.integer(forKey: CompanionSettings.schemaVersionKey) == CompanionSettings.currentSchemaVersion)
            #expect(s.keys.chord(for: .agent) == c1, "openAskBar wins")
            #expect(s.keys.chord(for: .dictateAnywhere) == dictChord, "dictateAnywhere preserved")
            let rawAfter = try JSONDecoder().decode([String: Chord?].self, from: Data((d.string(forKey: "keyOverrides") ?? "{}").utf8))
            #expect(rawAfter["openAskBar"] == nil && rawAfter["command"] == nil && rawAfter["openPanel"] == nil && rawAfter["openAgents"] == nil && rawAfter["meetingPtt"] == nil)
            #expect(SpokenReplies.agent(d) == true && d.bool(forKey: SpokenReplies.agentSpeakKey) == true)
            #expect(ModeKeySettings.gesture(.agent, d) == .automatic)
            #expect(ModeKeySettings.gesture(.point, d) == .automatic)

            // Idempotent: a second migrate() does nothing even if user changes agentSpeak to false
            d.set(false, forKey: SpokenReplies.agentSpeakKey)
            #expect(CompanionSettings.migrate(in: d) == false)
            #expect(SpokenReplies.agent(d) == false)
        }

        // Case 2: command wins over openPanel when openAskBar is absent
        do {
            let suite = "io.theuth.mac.companion.migrate2.\(UUID().uuidString)"
            let d = try #require(UserDefaults(suiteName: suite))
            defer { d.removePersistentDomain(forName: suite) }
            d.set(try encode(["command": c2, "openPanel": c3]), forKey: "keyOverrides")
            d.set(true, forKey: SpokenReplies.legacyVoiceKeyKey)
            let s = CompanionSettings.load(from: d)
            #expect(s.keys.chord(for: .agent) == c2, "command wins over openPanel")
            #expect(SpokenReplies.agent(d) == true)
            #expect(ModeKeySettings.gesture(.agent, d) == .holdLock, "defaults to holdLock when gesture.command unset")
        }

        // Case 3: openPanel migrates when neither openAskBar nor command was customized
        do {
            let suite = "io.theuth.mac.companion.migrate3.\(UUID().uuidString)"
            let d = try #require(UserDefaults(suiteName: suite))
            defer { d.removePersistentDomain(forName: suite) }
            d.set(try encode(["openPanel": c3]), forKey: "keyOverrides")
            let s = CompanionSettings.load(from: d)
            #expect(s.keys.chord(for: .agent) == c3, "openPanel migrates to agent")
        }
    }

    @Test func schemaV3DictateAnywhereMigrationAndIdempotency() throws {
        let cmdD = Chord(chars: "d", keyCode: 2, modifiers: .command)
        let ctrlD = Chord(chars: "d", keyCode: 2, modifiers: .control)
        let ctrlOptD = Chord(chars: "d", keyCode: 2, modifiers: [.control, .option])
        let customChord = Chord(chars: "d", keyCode: 2, modifiers: .option)
        func encode(_ map: [String: Chord?]) throws -> String {
            String(decoding: try JSONEncoder().encode(map), as: UTF8.self)
        }

        // Case 1: v2 stored ⌃D → dropped so effective chord is ⌘D; idempotent after
        do {
            let suite = "io.theuth.mac.companion.migrate3.ctrld.\(UUID().uuidString)"
            let d = try #require(UserDefaults(suiteName: suite))
            defer { d.removePersistentDomain(forName: suite) }
            d.set(2, forKey: CompanionSettings.schemaVersionKey)
            d.set(try encode(["dictateAnywhere": ctrlD]), forKey: CompanionSettings.Key.keyOverrides.rawValue)

            let s = CompanionSettings.load(from: d)
            #expect(d.integer(forKey: CompanionSettings.schemaVersionKey) == 3)
            #expect(s.keys.chord(for: .dictateAnywhere) == cmdD)
            #expect(s.keys.overrides[.dictateAnywhere] == nil, "override dropped so default ⌘D applies")

            // Idempotent: rebinding back to ⌃D after v3 is preserved
            var rebound = s
            rebound.keys.set(ctrlD, for: .dictateAnywhere)
            rebound.save(to: d)
            #expect(CompanionSettings.migrate(in: d) == false)
            #expect(CompanionSettings.load(from: d).keys.chord(for: .dictateAnywhere) == ctrlD)
        }

        // Case 2: v2 stored ⌃⌥D → dropped so effective chord is ⌘D
        do {
            let suite = "io.theuth.mac.companion.migrate3.ctrloptd.\(UUID().uuidString)"
            let d = try #require(UserDefaults(suiteName: suite))
            defer { d.removePersistentDomain(forName: suite) }
            d.set(2, forKey: CompanionSettings.schemaVersionKey)
            d.set(try encode(["dictateAnywhere": ctrlOptD]), forKey: CompanionSettings.Key.keyOverrides.rawValue)

            let s = CompanionSettings.load(from: d)
            #expect(d.integer(forKey: CompanionSettings.schemaVersionKey) == 3)
            #expect(s.keys.chord(for: .dictateAnywhere) == cmdD)
            #expect(s.keys.overrides[.dictateAnywhere] == nil)
        }

        // Case 3: v2 stored custom chord (⌥D) → kept
        do {
            let suite = "io.theuth.mac.companion.migrate3.custom.\(UUID().uuidString)"
            let d = try #require(UserDefaults(suiteName: suite))
            defer { d.removePersistentDomain(forName: suite) }
            d.set(2, forKey: CompanionSettings.schemaVersionKey)
            d.set(try encode(["dictateAnywhere": customChord]), forKey: CompanionSettings.Key.keyOverrides.rawValue)

            let s = CompanionSettings.load(from: d)
            #expect(d.integer(forKey: CompanionSettings.schemaVersionKey) == 3)
            #expect(s.keys.chord(for: .dictateAnywhere) == customChord)
        }

        // Case 4: v2 stored explicit nil (unassigned) → kept unassigned
        do {
            let suite = "io.theuth.mac.companion.migrate3.nil.\(UUID().uuidString)"
            let d = try #require(UserDefaults(suiteName: suite))
            defer { d.removePersistentDomain(forName: suite) }
            d.set(2, forKey: CompanionSettings.schemaVersionKey)
            d.set(try encode(["dictateAnywhere": nil]), forKey: CompanionSettings.Key.keyOverrides.rawValue)

            let s = CompanionSettings.load(from: d)
            #expect(d.integer(forKey: CompanionSettings.schemaVersionKey) == 3)
            #expect(s.keys.chord(for: .dictateAnywhere) == nil)
        }

        // Case 5: v0/v1 with legacy openAskBar + ⌃⌥D runs both v2 and v3 migrations
        do {
            let suite = "io.theuth.mac.companion.migrate3.fromv1.\(UUID().uuidString)"
            let d = try #require(UserDefaults(suiteName: suite))
            defer { d.removePersistentDomain(forName: suite) }
            let agentChord = Chord(chars: "1", keyCode: 18, modifiers: [.control, .option])
            d.set(try encode(["openAskBar": agentChord, "dictateAnywhere": ctrlOptD]), forKey: CompanionSettings.Key.keyOverrides.rawValue)

            let s = CompanionSettings.load(from: d)
            #expect(d.integer(forKey: CompanionSettings.schemaVersionKey) == 3)
            #expect(s.keys.chord(for: .agent) == agentChord)
            #expect(s.keys.chord(for: .dictateAnywhere) == cmdD)
        }
    }
}

// 155 §7.6 / §11 + push-only desktop fallback: only items carrying an `alert` notify.
struct PolicyAlertTests {
    @Test func oneBannerPerAlertIdWithWhyAsBody() throws {
        var p = primed()
        let first = p.update(items: [alerted("ask:1", .ask, .needsYou), alerted("show:1", .show, .needsYou, blanked: true)], now: t0)
        let b = try #require(first.post.first)
        #expect(first.post.count == 1 && b.id == "ask:1@1" && b.body == "why ask:1" && b.category == .question && b.level == .active && b.itemIds == ["ask:1"])
        let again = p.update(items: [alerted("ask:1", .ask, .needsYou)], now: at(5))
        #expect(again.isEmpty, "the same episode never posts twice")
        // Blanked by the engine (the session is in view there) → nothing; back with the same id → still nothing.
        let blanked = p.update(items: [alerted("ask:1", .ask, .needsYou, blanked: true)], now: at(6))
        let back = p.update(items: [alerted("ask:1", .ask, .needsYou)], now: at(7))
        #expect(blanked.isEmpty && back.isEmpty)
        // A new episode (the item left and returned) is a new id.
        let gone = p.update(items: [], now: at(8))
        #expect(gone.withdraw == ["ask:1@1"])
        let episode2 = p.update(items: [alerted("ask:1", .ask, .needsYou, episode: 9)], now: at(9))
        #expect(episode2.post.map(\.id) == ["ask:1@9"])
    }

    @Test func engineClassRulesAndAbsentAlertNeverNotifies() {
        var p = primed()
        // A finished alert is deferrable: held, not posted; a needs-you alert on review is blocking.
        let out = p.update(items: [alerted("finished:s1:t", .finished, .finished), alerted("review:1", .review, .needsYou)], now: t0)
        #expect(out.post.map(\.id) == ["review:1@1"] && p.heldCount == 1)
        // An item without an alert (whether blanked or from an older engine) never notifies.
        let quiet = p.update(items: [alerted("approval:9", .approval, .needsYou, blanked: true), unalerted("ask:9", .ask), unalerted("node:9", .node)], now: at(1))
        #expect(quiet.post.isEmpty)
    }

    @Test func pausedPostsNothing() {
        var p = primed()
        p.pause(until: at(3600))
        let during = p.update(items: [alerted("ask:1", .ask, .needsYou)], now: at(10))
        #expect(during.isEmpty && p.isPaused(now: at(10)))
        _ = p.tick(now: at(3601))
        #expect(!p.isPaused(now: at(3601)))
        let after = p.update(items: [alerted("ask:1", .ask, .needsYou), alerted("ask:2", .ask, .needsYou)], now: at(3602))
        #expect(after.post.map(\.id) == ["ask:2@1"], "what arrived during the pause stays quiet; what arrives after posts")
    }
}
