import Foundation
import TheuthKit

/// The one answer card's state (153 §12, D12/D13; unified agent ruling 2026-12-02): what it shows, which generation
/// it belongs to, when it may hide. Every agent turn attaches a `CommandCard` so tool `purpose` step rows show; reply
/// shape (`CommandCard.parseVerdict`) picks compact confirmation (`✓`/`✗` one-liner, auto-dismiss) vs expanded markdown.
public struct AnswerCardState: Equatable, Sendable {
    /// §12.4 rows, in order of a gesture's life. "speaking" is the parallel `speaking` flag (a glyph, not a phase).
    public enum Phase: String, Equatable, Sendable { case listening, finishing, thinking, answer, failed }
    /// Unified agent kind (owner ruling 2026-12-02); `point` marks turns opened via ⌃S Point & ask.
    public enum Kind: String, Equatable, Sendable { case agent }

    /// One request in the thread (§12.2 session dots): the question, the streamed answer, the tool chips, the command rows.
    public struct Turn: Equatable, Sendable {
        public var question: String
        public var text = ""
        public var tools: [String] = []
        /// 192 P3: the turn's streamed reasoning.
        public var thinking = Thinking()
        /// Attached to every agent turn: the step rows (`purpose`) and the ✓/✗ vs prose verdict.
        public var command: CommandCard?
        public init(question: String, command: CommandCard? = nil) { self.question = question; self.command = command }
    }

    /// §10.6: the desk's pending approval, shown inside the card until answered.
    public struct Approval: Equatable, Sendable {
        public enum Outcome: Equatable, Sendable { case allowed, denied, timedOut }
        public var id: String
        public var tool: String
        /// The exact target (the args' command/path/script, clipped).
        public var target: String
        public var risk: String
        /// The 8 s spoken-approval window is open.
        public var listening = false
        /// The last utterance matched nothing ("didn't catch that — ⏎ or ⎋").
        public var missed = false
        public var outcome: Outcome?
        public init(id: String, tool: String, target: String, risk: String) {
            self.id = id; self.tool = tool; self.target = target; self.risk = risk
        }
    }

    /// §12.4: the answer hides this long after `TurnFinished` — only when collapsed and not speaking.
    public static let doneMs = 6_000
    /// Selection excerpt cap inside `[context …]` so huge selections never bloat the prompt.
    public static let maxSelectionContextChars = 2_000

    public var phase: Phase = .listening
    public var kind: Kind = .agent
    /// True when the turn was initiated by ⌃S Point & ask (for UI chrome).
    public var point = false
    /// The desk session the thread lives in (O opens it; follow-ups go to it).
    public var session: String?
    public var turns: [Turn] = []
    /// The turn on view (J/K move it); reducers write the last one.
    public var current = 0
    /// The copy column of §12.4 ("finishing…", "thinking · code_refs · 4 s", "couldn't reply — ‹why›").
    public var status = ""
    /// `thinking` entered at this wall time: the view ticks the elapsed seconds so the card never looks frozen.
    public var thinkingSince: Date?
    public var expanded = false
    public var speaking = false
    public var turnFinished = false
    public var visible = false
    public var approval: Approval?
    /// Bumped by every `begin`/`followUp`; a `hide(generation:)` older than it is ignored (the 149f rule).
    public private(set) var generation = 0

    public init() {}

    public var question: String { turns.last?.question ?? "" }
    public var text: String {
        get { turns.last?.text ?? "" }
        set { if !turns.isEmpty { turns[turns.count - 1].text = newValue } }
    }
    public var tools: [String] {
        get { turns.last?.tools ?? [] }
        set { if !turns.isEmpty { turns[turns.count - 1].tools = newValue } }
    }
    public var command: CommandCard? {
        get { turns.last?.command }
        set { if !turns.isEmpty { turns[turns.count - 1].command = newValue } }
    }
    public var thinking: Thinking {
        get { turns.last?.thinking ?? Thinking() }
        set { if !turns.isEmpty { turns[turns.count - 1].thinking = newValue } }
    }
    public var failed: Bool { phase == .failed }

    /// Unified agent prefix: `[command, N s] ` when spoken (`durationMs != nil`), `[command] ` when typed (`durationMs == nil`).
    public static func marker(durationMs: UInt64?) -> String {
        guard let durationMs else { return "[command] " }
        let secs = max(1, (durationMs + 999) / 1000)
        return "[command, \(secs) s] "
    }

    /// Compact `[context …]` line built from `AXSnapshot` + optional front-app display name + selection (redacted on secure fields).
    public static func contextLine(snapshot: AXSnapshot, appName: String? = nil, selection: String? = nil) -> String? {
        var parts: [String] = []
        let app = appName?.trimmingCharacters(in: .whitespacesAndNewlines)
        if let app, !app.isEmpty {
            parts.append("app=\"\(sanitizeContext(app, cap: 120))\"")
        } else if let bundle = snapshot.appBundleId, !bundle.isEmpty {
            parts.append("app=\"\(sanitizeContext(bundle, cap: 120))\"")
        }
        if let title = snapshot.windowTitle?.trimmingCharacters(in: .whitespacesAndNewlines), !title.isEmpty {
            parts.append("window=\"\(sanitizeContext(title, cap: 160))\"")
        }
        if let role = snapshot.role, !role.isEmpty {
            parts.append("role=\(role)")
        }
        if !snapshot.secure, let sel = selection?.trimmingCharacters(in: .whitespacesAndNewlines), !sel.isEmpty {
            let clipped = sel.count > maxSelectionContextChars ? String(sel.prefix(maxSelectionContextChars)) + "…" : sel
            parts.append("selection=\"\(sanitizeContext(clipped, cap: maxSelectionContextChars + 1))\"")
        }
        guard !parts.isEmpty else { return nil }
        return "[context \(parts.joined(separator: " · "))]"
    }

    /// Build the unified desk message: `[command, N s] <text>` or `[command] <text>` plus optional context & `[screen …]` lines.
    public static func composeMessage(text: String, durationMs: UInt64?, contextLine: String? = nil, screenLines: [String] = []) -> String {
        var lines = [marker(durationMs: durationMs) + text]
        if let contextLine, !contextLine.isEmpty { lines.append(contextLine) }
        lines.append(contentsOf: screenLines)
        return lines.joined(separator: "\n")
    }

    private static func sanitizeContext(_ s: String, cap: Int) -> String {
        let single = s.replacingOccurrences(of: "\r\n", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
            .replacingOccurrences(of: "\r", with: " ")
            .replacingOccurrences(of: "\"", with: "'")
        return single.count > cap ? String(single.prefix(cap - 1)) + "…" : single
    }

    /// `✓`/`✗` one-liner → compact command confirmation (auto-dismiss); prose or multi-line → expanded markdown card.
    public static func isCompactVerdict(_ verdict: CommandCard.Verdict) -> Bool {
        switch verdict {
        case .ok(let t), .failed(let t): return !t.contains("\n")
        case .replied: return false
        }
    }

    /// True when the active turn resolved to a single-line ✓/✗ command verdict.
    public var isCompactConfirmation: Bool {
        guard let v = command?.verdict else { return false }
        return Self.isCompactVerdict(v)
    }

    /// Update `expanded` from the reply's shape: prose streams and finishes expanded; a ✓/✗ one-liner stays compact.
    public mutating func applyReplyShape(text: String, finished: Bool) {
        if finished, let v = command?.verdict {
            expanded = !Self.isCompactVerdict(v)
            return
        }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        if !trimmed.hasPrefix("✓"), !trimmed.hasPrefix("✗") {
            expanded = true
        } else if trimmed.contains("\n") {
            expanded = true
        }
    }

    /// A new agent gesture: resets state, bumps generation, attaches a `CommandCard` so tool `purpose` rows always render.
    public mutating func begin(question: String, kind: Kind = .agent, point: Bool = false) {
        var fresh = Self()
        fresh.generation = generation + 1
        fresh.kind = kind
        fresh.point = point
        fresh.turns = [Turn(question: question, command: CommandCard(request: question))]
        fresh.visible = true
        fresh.expanded = false
        fresh.phase = .thinking
        fresh.thinkingSince = Date()
        self = fresh
    }

    /// 189 F7: what the markdown body renders for turn `i` — the last turn's text with `MarkdownLines.holdBack` while it
    /// is unfinished, every finished turn whole.
    public func markdownText(turn i: Int) -> String {
        guard turns.indices.contains(i) else { return "" }
        return i == turns.count - 1 && !turnFinished ? MarkdownLines.holdBack(turns[i].text) : turns[i].text
    }

    /// §10.5 / §12.2: a follow-up in the same thread — a new block under the previous answer, the dots advance.
    public mutating func followUp(question: String) {
        generation += 1
        turns.append(Turn(question: question, command: CommandCard(request: question)))
        current = turns.count - 1
        phase = .thinking
        thinkingSince = Date()
        status = ""
        turnFinished = false
        approval = nil
        visible = true
    }

    /// Hide only when `generation` is the latest; a stale timer's hide is ignored. Answers whether it applied.
    @discardableResult
    public mutating func hide(generation g: Int) -> Bool {
        guard g == generation else { return false }
        visible = false
        return true
    }

    /// §12.4 arming rule: `doneMs` runs only after `TurnFinished` *and* speech ended *and* collapsed; never in `failed`,
    /// never while an approval waits.
    public var armsDone: Bool {
        phase == .answer && turnFinished && !speaking && !expanded && (approval == nil || approval?.outcome != nil)
    }

    /// J/K: move the viewed turn; clamped.
    public mutating func move(_ delta: Int) {
        current = min(max(0, current + delta), max(0, turns.count - 1))
    }
}

/// 192 P3: the reasoning a turn streamed (`ReasoningDelta`) — live while the model thinks, collapsed to "Thought for N s"
/// once the answer's first text arrives or the turn ends. No reasoning at all: nothing (the card's spinner stays).
public struct Thinking: Equatable, Sendable {
    public var text = ""
    public var startedAt: Date?
    public var endedAt: Date?
    /// `ReasoningDone.ms` summed: the engine's own measure, preferred to the wall clock.
    public var ms: UInt64 = 0

    public init() {}

    /// Reasoning has streamed and the answer has not started.
    public var live: Bool { startedAt != nil && endedAt == nil }
    /// The collapsed line's seconds once ended (at least 1); `nil` while live or with no reasoning.
    public var seconds: Int? {
        guard let s = startedAt, let e = endedAt else { return nil }
        let t = ms > 0 ? Double(ms) / 1000 : e.timeIntervalSince(s)
        return max(1, Int(t.rounded()))
    }
    public var summary: String? { seconds.map { "Thought for \($0) s" } }

    /// A `ReasoningDelta`. After the answer started (a later model call thinking again) the text still grows, collapsed.
    public mutating func add(_ fragment: String, now: Date) {
        guard !fragment.isEmpty else { return }
        if startedAt == nil { startedAt = now }
        text += fragment
    }

    /// A `ReasoningDone`.
    public mutating func done(ms: UInt64) { self.ms += ms }

    /// The first `TextDelta`, or the turn ended: collapse (no-op without reasoning or once ended).
    public mutating func end(now: Date) {
        guard startedAt != nil, endedAt == nil else { return }
        endedAt = now
    }
}
