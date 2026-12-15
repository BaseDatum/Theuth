import Foundation
import TheuthKit

/// Kind of structured card produced by `TranscriptFilter` for non-bubble transcript rows.
public enum TranscriptCardKind: String, Equatable, Sendable {
    case peer
    case subagent
    case job
    case jobIdle
    case schedule
    case reminder
    case desk
    case wake
    case anomaly
    case advisory
    case engineNotice
    case resume
    case childLost
    case childState
    case autoresearch
    case cellResult
    case moved
    case engineRestart
    case contactInbox
    case contactMessage
    case file
    case vision
    case parentView
    case meeting
    case broadcast
    case appInput
    case boardAsk
    case sharedMessage
}

/// Compact metadata chip attached to a user message row (skills, attachments, screen context, channel origin, etc.).
public struct TranscriptChip: Equatable, Sendable {
    public enum Kind: String, Equatable, Sendable {
        case skill
        case attachment
        case screen
        case image
        case document
        case channel
    }

    public var kind: Kind
    public var label: String
    public var detail: String?

    public init(kind: Kind, label: String, detail: String? = nil) {
        self.kind = kind
        self.label = label
        self.detail = detail
    }
}

/// One display-ready transcript row for the companion's chat panel.
/// Mirrors the desktop app's `injected.ts` (the wake regex `reWake` must stay textually identical to its `WAKE`), `time.ts`, `reduce.ts`, `Message.tsx`, and `MessageUser.tsx`.
public enum TranscriptRow: Equatable, Sendable {
    case user(text: String, chips: [TranscriptChip] = [], caption: String? = nil)
    case assistant(text: String)
    case tool(name: String, summary: String, isError: Bool? = nil)
    case card(kind: TranscriptCardKind, title: String, subtitle: String? = nil, body: String? = nil)
    case info(title: String, detail: String? = nil)
    case error(text: String)
}

/// Pure transcript classifier and visibility filter ported from the desktop UI (`crates/desktop/ui`).
public enum TranscriptFilter {
    /// Engine notices hidden by default (`showNudges == false`) and rendered as cards when `showNudges == true`.
    /// Note: `surface_error` also lives in `hiddenTags`, which takes precedence over `engineNotices` (matching `injected.ts`).
    public static let engineNotices: [String: String] = [
        "todo_continue": "Nudge",
        "rounds": "Tool rounds",
        "context_pressure": "Context pressure",
        "recovery": "Recovery",
        "continue": "Continuation",
        "steer": "Tool correction",
        "surface_error": "Display correction",
        "todo": "Todo reminder",
        "knowledge": "Knowledge reminder",
        "vision": "Images unseen",
        "nudge": "Nudge",
        "journal": "Journal",
        "budget": "Budget spent",
    ]

    /// Wrappers that are always dropped, even when `showNudges == true`, regardless of attributes.
    public static let hiddenTags: Set<String> = [
        "context_summary",
        "runtime",
        "surface_error",
        "notebook",
        "cell_error",
        "notebook_changes",
        "whiteboard",
        "whiteboard_changes",
        "task_graph",
    ]

    /// Bare harness notes after a turn's input (`endless_ext` / `log_index`), rendered as muted info lines.
    public static let harnessNotes: [String: String] = [
        "ledger": "Ledger updated",
        "recall": "Recalled from earlier",
        "log_hits": "Recalled from log",
        "tools": "Tools changed",
    ]

    /// Self-closing wrapper notes classified into cards (matching `injected.ts` `SELF`).
    public static let selfClosingTags: Set<String> = [
        "session_moved",
        "engine_restart",
        "contact_inbox",
        "message_file",
    ]

    /// Special wrapper names classified directly outside the tables above (matching `injected.ts` `isClassified`).
    /// `sibling` and `stream` are the single-line stream notes (`<sibling sN> …`, `<stream sN done> …`, 238 P4); the
    /// companion shows each as one info row instead of the desktop's stream-note card.
    public static let specialClassifiedTags: Set<String> = [
        "budget",
        "resume_handoff",
        "skill",
        "memory",
        "contact_message",
        "sibling",
        "stream",
    ]

    /// Wrappers that become cards, keyed by the required attribute prefix (matching `injected.ts` `CARD`).
    private static let cardAttrKey: [String: String] = [
        "subagent_result": "name=\"",
        "message": "from=\"",
        "job_result": "id=\"",
        "job_idle": "id=\"",
        "schedule": "name=\"",
        "reminder": "id=\"",
        "desk": "agent=\"",
        "advisory": "severity=\"",
        "child_lost": "name=\"",
        "child_stalled": "child=\"",
        "peer_state": "child=\"",
        "autoresearch": "slug=\"",
        "cell_result": "run=\"",
    ]

    /// Card wrapper tag names (keys of `CARD` in `injected.ts`).
    public static let cardTags: Set<String> = Set(cardAttrKey.keys)

    /// Every wrapper tag name known to `TranscriptFilter` (mirrors `injected.ts` `isClassified`).
    public static let knownTags: Set<String> = Set(engineNotices.keys)
        .union(hiddenTags)
        .union(harnessNotes.keys)
        .union(cardTags)
        .union(selfClosingTags)
        .union(specialClassifiedTags)

    private static let attachKindLabel: [String: String] = [
        "note": "Note",
        "knowledge": "Knowledge",
        "artifact": "Artifact",
        "session": "Chat",
        "meeting": "Meeting",
        "notebook": "Notebook",
        "source": "Source",
        "whiteboard": "Whiteboard",
        "file": "File",
        "terminal": "Terminal",
    ]

    // MARK: - Public entry point

    /// Convert raw `HistoryEntry` rows into display-ready `TranscriptRow` items.
    public static func rows(from entries: [HistoryEntry], showNudges: Bool = false) -> [TranscriptRow] {
        var out: [TranscriptRow] = []
        for entry in entries {
            if entry.context?.removed == true { continue }
            out.append(contentsOf: convert(entry, showNudges: showNudges))
        }
        return out
    }

    /// Compact one-line summary for a tool call, matching `PanelChatView.toolSummary`.
    public static func toolSummary(name: String?, args: JSONValue?) -> String {
        let toolName = name ?? "tool"
        var detail = ""
        if case .object(let dict) = args {
            let priorityKeys = ["command", "cmd", "path", "file_path", "query", "pattern", "url", "title", "name"]
            for key in priorityKeys {
                if let s = dict[key]?.string?.trimmingCharacters(in: .whitespacesAndNewlines), !s.isEmpty {
                    detail = s.replacingOccurrences(of: "\n", with: " ")
                    break
                }
            }
            if detail.isEmpty {
                for (_, val) in dict.sorted(by: { $0.key < $1.key }) {
                    if let s = val.string?.trimmingCharacters(in: .whitespacesAndNewlines), !s.isEmpty {
                        detail = s.replacingOccurrences(of: "\n", with: " ")
                        break
                    }
                }
            }
        }
        if detail.count > 64 {
            detail = String(detail.prefix(63)) + "…"
        }
        return detail.isEmpty ? "▸ \(toolName)" : "▸ \(toolName)  \(detail)"
    }

    // MARK: - Per-entry conversion

    private static func convert(_ entry: HistoryEntry, showNudges: Bool) -> [TranscriptRow] {
        switch entry.role {
        case "user":
            return convertUser(entry, showNudges: showNudges)
        case "assistant":
            guard let text = entry.text, !trim(text).isEmpty else { return [] }
            return [.assistant(text: text)]
        case "tool":
            var out: [TranscriptRow] = []
            if let rawOut = entry.resultOutput, let restart = splitRestart(rawOut).restart {
                out.append(restartCard(restart))
            }
            let toolName = entry.name ?? "tool"
            let summary = toolSummary(name: entry.name, args: entry.args)
            out.append(.tool(name: toolName, summary: summary, isError: entry.resultIsError))
            return out
        case "error":
            return convertError(entry.text ?? "")
        case "reasoning":
            return []
        case "compacted":
            return [convertCompacted(entry)]
        case "interrupted":
            let detail = entry.text.flatMap { nonEmpty(trim($0)) }
            return [.info(title: "Interrupted — resuming", detail: detail)]
        case "advisory":
            return convertTypedAdvisory(entry.advisory)
        case "moved":
            if let moved = entry.moved {
                return [movedCard(movedNote(from: moved))]
            }
            return [.info(title: "Session moved", detail: nil)]
        default:
            return []
        }
    }

    private static func convertError(_ raw: String) -> [TranscriptRow] {
        let trimmedStart = trimStart(raw)
        if trimmedStart.hasPrefix("<message_file") {
            if let file = parseFileNotice(raw) {
                return [fileCard(file, ended: true)]
            }
            return [.error(text: "File notice (unreadable)")]
        }
        guard !trim(raw).isEmpty else { return [] }
        return [.error(text: raw)]
    }

    private static func convertCompacted(_ entry: HistoryEntry) -> TranscriptRow {
        let style = entry.style ?? ""
        let title: String
        if let epoch = entry.epoch {
            if style == "clear" {
                title = "Context cleared (epoch \(epoch))"
            } else if !style.isEmpty {
                title = "Context compacted (epoch \(epoch) · \(style))"
            } else {
                title = "Context compacted (epoch \(epoch))"
            }
        } else {
            title = style == "clear" ? "Context cleared" : "Context compacted"
        }
        let detail = entry.summary.flatMap { nonEmpty(trim($0)) }
        return .info(title: title, detail: detail)
    }

    private static func convertTypedAdvisory(_ advisory: HistoryAdvisory?) -> [TranscriptRow] {
        let notes = advisory?.notes ?? []
        let isConsultation = advisory?.kind == "consultation" || advisory?.question != nil
        let title: String
        if isConsultation {
            title = advisory?.question.flatMap { nonEmpty(trim($0)) }.map { "Consulted · \($0)" } ?? "Consulted"
        } else if notes.count == 1 {
            title = "Advisor note"
        } else {
            title = "Advisor notes (\(notes.count))"
        }
        let worst = worstSeverity(notes.map(\.severity))
        let body: String?
        if notes.isEmpty {
            body = nil
        } else if notes.count == 1 {
            body = nonEmpty(trim(notes[0].note))
        } else {
            body = notes.map { "[\($0.severity)] \(trim($0.note))" }.joined(separator: "\n")
        }
        return [.card(kind: .advisory, title: title, subtitle: worst, body: body)]
    }

    // MARK: - User rows

    private static func convertUser(_ entry: HistoryEntry, showNudges: Bool) -> [TranscriptRow] {
        let raw = entry.text ?? ""
        var prefixRows: [TranscriptRow] = []

        // 1. Leading `<chat>…</chat>` (parent view) + residual `<time …/>`.
        var text = raw
        if let pv = splitParentView(raw) {
            let lineWord = pv.lines.count == 1 ? "line" : "lines"
            prefixRows.append(.card(
                kind: .parentView,
                title: "Parent's context",
                subtitle: "\(pv.lines.count) \(lineWord)",
                body: nil
            ))
            text = trimStart(pv.rest)
        }
        text = splitTime(text)

        // 2. Vision consultation row (typed metadata wins over prose).
        if let vision = entry.vision ?? entry.context?.vision {
            let stripped = stripVisionEnvelope(text)
            let count = vision.observations?.count ?? 0
            let subtitle = count > 0 ? "\(count) \(count == 1 ? "image" : "images")" : nil
            return [.card(
                kind: .vision,
                title: "Vision observation · \(vision.visionModel)",
                subtitle: subtitle,
                body: nonEmpty(trim(stripped))
            )]
        }

        // 3. Peer-originated row (`peer != nil`).
        if let peer = entry.peer {
            let unwrapped = unwrapPeerBody(text)
            var subtitleParts: [String] = []
            if let contact = unwrapped.contact {
                if !contact.machine.isEmpty { subtitleParts.append(contact.machine) }
                if !contact.cap.isEmpty { subtitleParts.append(capWords(contact.cap)) }
                if !contact.export.isEmpty { subtitleParts.append(contact.export) }
            } else if let mode = peer.contactMode, !mode.isEmpty {
                subtitleParts.append(mode)
            }
            var out: [TranscriptRow] = [
                .card(
                    kind: .peer,
                    title: "Message from \(peer.from)",
                    subtitle: nonEmpty(subtitleParts.joined(separator: " · ")),
                    body: nonEmpty(trim(unwrapped.text))
                )
            ]
            for file in unwrapped.files {
                out.append(fileCard(file, ended: false))
            }
            return out
        }

        // 4. Peel leading `<cell_result>` blocks before classifying the remainder.
        let split = splitLeadingCellResults(text)
        for cell in split.cells {
            prefixRows.append(cellResultCard(cell))
        }
        text = split.rest
        if !split.cells.isEmpty && trim(text).isEmpty {
            return prefixRows
        }

        // 4b. Peel trailing bare harness notes (`<ledger>`, `<recall>`, `<log_hits>`, `<tools>`)
        // appended after a turn's input in the same row, keeping their document order.
        let trailing = splitTrailingHarnessNotes(text)
        let suffixRows: [TranscriptRow] = trailing.notes.map { note in
            .info(title: harnessNotes[note.note] ?? note.note, detail: nonEmpty(note.text))
        }
        text = trailing.rest
        if !trailing.notes.isEmpty && trim(text).isEmpty {
            return prefixRows + suffixRows
        }

        // 5. Classify harness wrappers (`injected.ts` `classify`).
        if let classified = classify(text) {
            var rows = prefixRows
            var advisories: [(severity: String, note: String)] = []
            for block in classified {
                switch block {
                case .advisory(let severity, let body):
                    advisories.append((severity, body))
                case .skill(let names, let words):
                    let chips = names.map { TranscriptChip(kind: .skill, label: $0) }
                    rows.append(contentsOf: convertUserBubble(
                        words,
                        channel: entry.channel,
                        context: entry.context,
                        leadingChips: chips
                    ))
                case .engineNotice(let notice, let body):
                    if showNudges {
                        let title = engineNotices[notice] ?? notice
                        rows.append(.card(kind: .engineNotice, title: title, subtitle: nil, body: nonEmpty(body)))
                    }
                case .peer(let from, let body):
                    rows.append(.card(kind: .peer, title: "Message from \(from)", subtitle: nil, body: nonEmpty(body)))
                case .subagent(let name, let body):
                    rows.append(.card(kind: .subagent, title: name, subtitle: "Subagent", body: nonEmpty(body)))
                case .job(let id, let command, let exit, let secs, let pty, let body):
                    let title = command.isEmpty ? "Job \(id)" : "\(id) · \(command)"
                    let subParts = [
                        exit.isEmpty ? nil : "exit \(exit)",
                        secs.isEmpty ? nil : "\(secs)s",
                        pty ? "pty" : nil,
                    ].compactMap { $0 }
                    rows.append(.card(kind: .job, title: title, subtitle: nonEmpty(subParts.joined(separator: " · ")), body: nonEmpty(body)))
                case .jobIdle(let id, let command, let name, let quiet, let why, let body):
                    var titleParts = ["\(id) idle \(quiet)s"]
                    if let name, !name.isEmpty { titleParts.append(name) }
                    else if !command.isEmpty { titleParts.append(command) }
                    rows.append(.card(kind: .jobIdle, title: titleParts.joined(separator: " · "), subtitle: nonEmpty(why ?? ""), body: nonEmpty(body)))
                case .schedule(let name, let at, let quiet, let body):
                    let clock = hhmm(at)
                    let title = clock.isEmpty ? name : "\(name) · \(clock)"
                    rows.append(.card(kind: .schedule, title: title, subtitle: quiet ? "quiet" : nil, body: nonEmpty(body)))
                case .reminder(let id, let after, let late, let body):
                    let afterStr = after.isEmpty ? "" : "after \(humanSecs(after))"
                    let sub = [afterStr, late ? "late" : ""].filter { !$0.isEmpty }.joined(separator: " · ")
                    rows.append(.card(kind: .reminder, title: "Reminder \(id)", subtitle: nonEmpty(sub), body: nonEmpty(body)))
                case .desk(let agent, _, _, _):
                    rows.append(.card(kind: .desk, title: "Desk · \(agent)", subtitle: "Charter & journal", body: nil))
                case .wake(let task, let title, let reason, let count, let state, let body, let comments, let anomaly):
                    if let anomaly {
                        rows.append(anomalyCard(anomaly, task: task, count: count))
                        continue
                    }
                    var titleParts = ["Wake"]
                    if let title, !title.isEmpty { titleParts.append(title) }
                    else if let task, !task.isEmpty { titleParts.append("task \(task)") }
                    else { titleParts.append(reason) }
                    let subParts = [
                        reason.isEmpty ? nil : reason,
                        count.map { "×\($0)" },
                        state.flatMap { nonEmpty($0) },
                    ].compactMap { $0 }
                    // The comment block (`format_wake_comments`) follows the task body, as the desktop card's Comments section does.
                    let shown = [
                        body.flatMap { nonEmpty(trim($0)) },
                        comments.flatMap { nonEmpty(trim($0)) }.map { "Comments\n\($0)" },
                    ].compactMap { $0 }
                    rows.append(.card(
                        kind: .wake,
                        title: titleParts.joined(separator: " · "),
                        subtitle: nonEmpty(subParts.joined(separator: " · ")),
                        body: nonEmpty(shown.joined(separator: "\n\n"))
                    ))
                case .resume(let restored, let clock, let working, let previous, let summary):
                    let title = restored ? "Resumed after restart" : "Restarted fresh"
                    let subParts = [
                        clock.isEmpty ? nil : clock,
                        previous.map { "previous \($0)" },
                    ].compactMap { $0 }
                    rows.append(.card(
                        kind: .resume,
                        title: title,
                        subtitle: nonEmpty(subParts.joined(separator: " · ")),
                        body: nonEmpty(working ?? summary)
                    ))
                case .childLost(let name, let clock, let why, let body):
                    let subParts = [nonEmpty(why), nonEmpty(clock)].compactMap { $0 }
                    rows.append(.card(
                        kind: .childLost,
                        title: "Subagent lost · \(name)",
                        subtitle: nonEmpty(subParts.joined(separator: " · ")),
                        body: nonEmpty(body)
                    ))
                case .childState(let stalled, let child, let word, let secs, let last, let clock, let body):
                    let wordStr = childWord(word)
                    let secsStr = secs.isEmpty ? nil : "\(stalled ? "quiet" : "waited") \(humanSecs(secs))"
                    let subParts = [secsStr, nonEmpty(clock), last.flatMap { nonEmpty("last: \($0)") }].compactMap { $0 }
                    rows.append(.card(
                        kind: .childState,
                        title: "\(child) · \(wordStr)",
                        subtitle: nonEmpty(subParts.joined(separator: " · ")),
                        body: nonEmpty(body)
                    ))
                case .autoresearch(let slug, let event, let body):
                    rows.append(.card(
                        kind: .autoresearch,
                        title: "Autoresearch · \(slug)",
                        subtitle: nonEmpty(event),
                        body: nonEmpty(body)
                    ))
                case .cellResult(let cell):
                    rows.append(cellResultCard(cell))
                case .memory(let body):
                    rows.append(.info(title: nonEmpty(body) ?? "Context trimmed", detail: nil))
                case .streamNote(let title, let body):
                    rows.append(.info(title: title, detail: body))
                case .harnessNote(let note, let body):
                    rows.append(.info(title: harnessNotes[note] ?? note, detail: nonEmpty(body)))
                case .moved(let note):
                    rows.append(movedCard(note))
                case .engineRestart(let note):
                    rows.append(restartCard(note))
                case .contactInbox(let contact, let note, let message):
                    let subParts = [nonEmpty(contact.machine), nonEmpty(capWords(contact.cap)), nonEmpty(contact.export)].compactMap { $0 }
                    rows.append(.card(
                        kind: .contactInbox,
                        title: "Inbox for \(contact.contact.isEmpty ? "a contact" : contact.contact)",
                        subtitle: nonEmpty(subParts.joined(separator: " · ")),
                        body: nonEmpty(message ?? note)
                    ))
                case .contactMessage(let contact, _, let body):
                    let subParts = [nonEmpty(contact.machine), nonEmpty(capWords(contact.cap)), nonEmpty(contact.export)].compactMap { $0 }
                    rows.append(.card(
                        kind: .contactMessage,
                        title: contact.contact.isEmpty ? "Contact message" : contact.contact,
                        subtitle: nonEmpty(subParts.joined(separator: " · ")),
                        body: nonEmpty(body)
                    ))
                case .file(let file, let ended):
                    rows.append(fileCard(file, ended: ended))
                }
            }
            if !advisories.isEmpty {
                let title = advisories.count == 1 ? "Advisor note" : "Advisor notes (\(advisories.count))"
                let worst = worstSeverity(advisories.map(\.severity))
                let body = advisories.count == 1
                    ? nonEmpty(advisories[0].note)
                    : advisories.map { "[\($0.severity)] \($0.note)" }.joined(separator: "\n")
                rows.append(.card(kind: .advisory, title: title, subtitle: worst, body: body))
            }
            return rows + suffixRows
        }

        // 6. Plain user row: check special card-level prefixes (`Message.tsx`: meeting, broadcast, app).
        if let meeting = parseMeetingLine(text) {
            return prefixRows + [.card(kind: .meeting, title: "Meeting · \(meeting.label)", subtitle: nil, body: nonEmpty(trim(meeting.body)))] + suffixRows
        }
        if let broadcast = parseBroadcast(text) {
            let word = broadcast.count == 1 ? "session" : "sessions"
            return prefixRows + [.card(kind: .broadcast, title: "Broadcast · \(broadcast.id)", subtitle: "\(broadcast.count) \(word)", body: nonEmpty(trim(broadcast.text)))] + suffixRows
        }
        if let app = parseAppInput(text) {
            let sub = app.action.map { "action \(String($0.prefix(8)))" }
            return prefixRows + [.card(kind: .appInput, title: "App · \(app.name) v\(app.version)", subtitle: sub, body: nonEmpty(trim(app.message)))] + suffixRows
        }

        // 7. Standard user bubble with prefix/token parsers (`MessageUser.tsx`).
        return prefixRows + convertUserBubble(text, channel: entry.channel, context: entry.context, leadingChips: []) + suffixRows
    }

    private static func convertUserBubble(
        _ rawText: String,
        channel: HistoryChannel?,
        context: HistoryContext?,
        leadingChips: [TranscriptChip]
    ) -> [TranscriptRow] {
        var chips = leadingChips

        // Channel origin (`channel-origin.ts`).
        let origin = originOf(text: rawText, channel: channel)
        if let origin {
            chips.append(TranscriptChip(kind: .channel, label: originLabel(origin)))
        }
        let afterChannel = shownText(text: rawText, channel: channel)

        // Leading `[attached …]` / `[doc …]` lines (`attach.ts`).
        let (attachRefs, afterAttach) = parseAttachments(afterChannel)
        for ref in attachRefs {
            let kindLabel = attachKindLabel[ref.kind] ?? ref.kind.capitalized
            let detail = ref.meta.isEmpty ? kindLabel : "\(kindLabel) · \(ref.meta)"
            chips.append(TranscriptChip(kind: .attachment, label: ref.title, detail: detail))
        }

        // Voice note / spoken / command caption (`voice-note.ts`, `injected.ts`, `AnswerCardState.swift`).
        var caption: String?
        var body = afterAttach
        if let note = parseVoiceNote(afterAttach) {
            caption = "Voice note · \(note.secs) s"
            body = note.body
        } else if let spoken = parseSpoken(afterAttach) {
            caption = "Spoken · \(spoken.secs) s\(spoken.interrupted ? " · cut in" : "")"
            body = spoken.text
        } else if let cmd = parseCommand(afterAttach) {
            caption = cmd.secs.map { "Command · \($0) s" } ?? "Command"
            body = cmd.body
        }

        // Board ask (`board-ask.ts`) when no voice/spoken/command caption matched.
        if caption == nil, let ask = parseBoardAsk(body) {
            let place = formatBoardPlace(ask.ref)
            return [.card(
                kind: .boardAsk,
                title: "Board · \(place)",
                subtitle: ask.quote.flatMap { nonEmpty(trim($0)) },
                body: nonEmpty(ask.question)
            )]
        }

        // Screen lines & `[image: …]` / `[document: …]` tokens (`screen-context.ts`).
        let parsedScreen = parseScreenLines(body)
        for token in parsedScreen.tokens {
            chips.append(TranscriptChip(kind: token.isDocument ? .document : .image, label: token.name))
        }
        for screen in parsedScreen.screens {
            chips.append(TranscriptChip(kind: .screen, label: screen.label, detail: screen.detail))
        }

        // Context attachments fallback when no binary tokens were in the text.
        if parsedScreen.tokens.isEmpty, let attachments = context?.attachments {
            for att in attachments where att.removed != true {
                if let name = att.name, !name.isEmpty {
                    let isImg = att.mime?.hasPrefix("image/") == true
                    chips.append(TranscriptChip(kind: isImg ? .image : .attachment, label: name))
                }
            }
        }

        let words = parsedScreen.body

        // Slack shared/forwarded/linked message segments (`channel-origin.ts`).
        if !words.isEmpty && (origin?.via == "slack" || containsSharedHeader(words)) {
            let segments = parseShared(words, allowAttachment: origin?.via == "slack")
            let hasStructured = segments.contains {
                if case .text = $0 { return false }
                return true
            }
            if hasStructured {
                var out: [TranscriptRow] = []
                var pendingChips = chips
                var pendingCaption = caption
                for seg in segments {
                    switch seg {
                    case .text(let t):
                        let cleaned = trim(t)
                        if !cleaned.isEmpty {
                            out.append(.user(text: cleaned, chips: pendingChips, caption: pendingCaption))
                            pendingChips = []
                            pendingCaption = nil
                        }
                    case .shared(let m):
                        if !pendingChips.isEmpty || pendingCaption != nil {
                            out.append(.user(text: "", chips: pendingChips, caption: pendingCaption))
                            pendingChips = []
                            pendingCaption = nil
                        }
                        let prefix = m.forwarded ? "Forwarded" : "Linked"
                        let subParts = [
                            m.channel.map { "#\($0)" },
                            m.time,
                            m.files.map { "files: \($0)" },
                        ].compactMap { $0 }
                        out.append(.card(
                            kind: .sharedMessage,
                            title: "\(prefix) · \(m.author)",
                            subtitle: nonEmpty(subParts.joined(separator: " · ")),
                            body: nonEmpty(cleanMrkdwn(m.body))
                        ))
                    case .attachment(let from, let text):
                        let label = [from, nonEmpty(text) ?? "attachment"].compactMap { $0 }.joined(separator: " · ")
                        pendingChips.append(TranscriptChip(kind: .attachment, label: label))
                    }
                }
                if !pendingChips.isEmpty || pendingCaption != nil {
                    out.append(.user(text: "", chips: pendingChips, caption: pendingCaption))
                }
                return out
            }
        }

        if words.isEmpty && chips.isEmpty && caption == nil {
            return []
        }
        return [.user(text: words, chips: chips, caption: caption)]
    }

    // MARK: - Internal classified types

    private struct CellResult {
        var run: String
        var name: String?
        var label: String?
        var cell: String?
        var exit: String
        var secs: String
        var text: String
    }

    private struct ContactMeta {
        var contact: String
        var machine: String
        var export: String
        var cap: String
    }

    private struct FileNote {
        var from: String
        var message: String
        var name: String
        var type: String
        var state: String
        var holder: String
        var id: String
        var bytes: Int?
        var saved: String?
        var reason: String?
    }

    private struct MovedNote {
        var to: String
        var from: String
        var os: String
        var cwd: String
        var cwdMissing: Bool
        var cwdWas: String?
        var clock: String
        var jobsLeft: Int
        var runtime: String
        var approvals: String
        var messaging: Bool
        var pending: Bool
    }

    private struct RestartNote {
        var clock: String
        var after: Int
        var cause: String
        var from: String?
        var to: String?
        var replayed: Int
        var interrupted: Int
    }

    private struct AnomalyFields {
        var agent: String
        var rule: String
        var value: Int
        var threshold: Int
        var windowMs: Int
        var sessions: [String]
        var staleDoing: [String]
    }

    private struct AnomalyBlock {
        var text: String
        var fields: AnomalyFields?
    }

    private enum ClassifiedBlock {
        case skill(names: [String], words: String)
        case peer(from: String, text: String)
        case subagent(name: String, text: String)
        case job(id: String, command: String, exit: String, secs: String, pty: Bool, text: String)
        case jobIdle(id: String, command: String, name: String?, quiet: String, why: String?, text: String)
        case schedule(name: String, at: String, quiet: Bool, text: String)
        case reminder(id: String, after: String, late: Bool, text: String)
        case desk(agent: String, charter: String, journal: String, manual: String)
        case wake(task: String?, title: String?, reason: String, count: Int?, state: String?, body: String?, comments: String?, anomaly: AnomalyBlock?)
        case advisory(severity: String, text: String)
        case engineNotice(notice: String, text: String)
        case resume(restored: Bool, clock: String, working: String?, previous: String?, summary: String)
        case childLost(name: String, clock: String, why: String, text: String)
        case childState(stalled: Bool, child: String, word: String, secs: String, last: String?, clock: String, text: String)
        case autoresearch(slug: String, event: String, text: String)
        case cellResult(CellResult)
        case memory(text: String)
        case streamNote(title: String, text: String)
        case harnessNote(note: String, text: String)
        case moved(MovedNote)
        case engineRestart(RestartNote)
        case contactInbox(contact: ContactMeta, note: String, message: String?)
        case contactMessage(contact: ContactMeta, note: String, text: String)
        case file(FileNote, ended: Bool)
    }

    // MARK: - Core classifier (`injected.ts` `classify`)

    private static func classify(_ text: String) -> [ClassifiedBlock]? {
        var rest = trimStart(text)
        if rest.isEmpty { return nil }

        // `<skill name="…">…</skill>` prefix(es) + remaining user words.
        if rest.hasPrefix("<skill name=\"") {
            var names: [String] = []
            while rest.hasPrefix("<skill name=\"") {
                let nameStart = rest.index(rest.startIndex, offsetBy: "<skill name=\"".count)
                guard let at = rest.range(of: "\">", range: nameStart..<rest.endIndex),
                      let end = rest.range(of: "</skill>", range: at.upperBound..<rest.endIndex)
                else {
                    return nil
                }
                names.append(String(rest[nameStart..<at.lowerBound]))
                rest = trimStart(String(rest[end.upperBound...]))
            }
            return [.skill(names: names, words: trim(rest))]
        }

        var out: [ClassifiedBlock] = []
        while !rest.isEmpty {
            // 238 P4: `<sibling sN> …` / `<stream sN done> …` single-line notes, one per line (`parseStreamNote`).
            if rest.hasPrefix("<sibling ") || rest.hasPrefix("<stream ") {
                let nl = rest.firstIndex(of: "\n")
                let line = nl.map { String(rest[..<$0]) } ?? rest
                guard let note = parseStreamNote(line) else { return nil }
                out.append(note)
                rest = nl.map { trimStart(String(rest[rest.index(after: $0)...])) } ?? ""
                continue
            }
            // Desk wake (last block, not tag-wrapped).
            if rest.hasPrefix("Wake: ") {
                guard let w = parseWake(trimEnd(rest)) else { return nil }
                out.append(w)
                break
            }

            // Self-closing notes: `<session_moved …/>`, `<engine_restart …/>`, `<contact_inbox …/>`, `<message_file …/>`.
            if let selfName = firstCapture(regex: reSelfClosing, in: rest) {
                guard let end = rest.range(of: "/>") else { return nil }
                let tag = String(rest[..<end.upperBound])
                rest = trimStart(String(rest[end.upperBound...]))
                switch selfName {
                case "message_file":
                    guard let file = parseFileTag(tag) else { return nil }
                    let hintMatch = firstMatch(regex: reFileHint, in: rest)
                    let hint = hintMatch.map { String(rest[$0]) } ?? ""
                    let isEnded = firstMatch(regex: reFileEnded, in: hint) != nil
                    out.append(.file(file, ended: isEnded))
                    if let hintMatch {
                        rest = trimStart(String(rest[hintMatch.upperBound...]))
                    }
                case "contact_inbox":
                    let noteMatch = firstMatch(regex: reInboxNote, in: rest)
                    let note = noteMatch.map { trim(String(rest[$0])) } ?? ""
                    if let noteMatch {
                        rest = trimStart(String(rest[noteMatch.upperBound...]))
                    }
                    let words = rest.hasPrefix("<") ? nil : nonEmpty(trimEnd(rest))
                    out.append(.contactInbox(contact: parseContactMeta(tag), note: note, message: words))
                    if words != nil { rest = "" }
                case "session_moved":
                    out.append(.moved(parseMovedTag(tag)))
                case "engine_restart":
                    out.append(.engineRestart(parseRestartTag(tag)))
                default:
                    return nil
                }
                continue
            }

            // `<contact_message …>…</contact_message>` — match LAST closing tag so untrusted body can't forge wrappers.
            if rest.hasPrefix("<contact_message ") {
                let close = "</contact_message>"
                guard let gt = rest.firstIndex(of: ">"),
                      let end = rest.range(of: close, options: .backwards),
                      end.lowerBound > gt
                else {
                    return nil
                }
                let tag = String(rest[...gt])
                var body = String(rest[rest.index(after: gt)..<end.lowerBound])
                if body.hasPrefix("\n") { body.removeFirst() }
                body = trimEnd(body)
                let noteMatch = firstMatch(regex: reMessageNote, in: body)
                let note = noteMatch.map { trim(String(body[$0])) } ?? ""
                let words = noteMatch.map { String(body[$0.upperBound...]) } ?? body
                out.append(.contactMessage(contact: parseContactMeta(tag), note: note, text: words))
                rest = trimStart(String(rest[end.upperBound...]))
                continue
            }

            guard rest.hasPrefix("<"), let gt = rest.firstIndex(of: ">") else { return nil }
            let open = String(rest[rest.index(after: rest.startIndex)..<gt])
            let name = open.split(separator: " ", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? ""
            let key = cardAttrKey[name]
            let isHidden = hiddenTags.contains(name)
            let notice: String? = (engineNotices[open] != nil) ? open : (name == "budget" ? "budget" : nil)
            let isMemory = open == "memory"
            let harnessNote = harnessNotes[open] != nil ? open : nil

            if key == nil && !isHidden && notice == nil && name != "resume_handoff" && !isMemory && harnessNote == nil {
                return nil
            }

            let close = "</\(name)>"
            guard let end = rest.range(of: close, range: rest.index(after: gt)..<rest.endIndex) else { return nil }

            // Hidden wrappers win over same-named notices, regardless of attributes.
            if isHidden {
                rest = trimStart(String(rest[end.upperBound...]))
                continue
            }

            let rawInner = String(rest[rest.index(after: gt)..<end.lowerBound])

            if let notice {
                var body = trim(rawInner)
                if notice == "todo_continue" {
                    body = body
                        .replacingOccurrences(of: "&lt;", with: "<")
                        .replacingOccurrences(of: "&gt;", with: ">")
                        .replacingOccurrences(of: "&amp;", with: "&")
                }
                out.append(.engineNotice(notice: notice, text: body))
            } else if isMemory {
                out.append(.memory(text: trim(rawInner)))
            } else if let harnessNote {
                out.append(.harnessNote(note: harnessNote, text: trim(rawInner)))
            } else if name == "resume_handoff" {
                out.append(parseResume(trim(rawInner)))
            } else if let key {
                guard let from = attr(open, key) else { return nil }
                var body = rawInner
                if body.hasPrefix("\n") { body.removeFirst() }
                body = trimEnd(body)

                switch name {
                case "job_result":
                    out.append(.job(
                        id: from,
                        command: unescapeXML(attr(open, "command=\"") ?? ""),
                        exit: attr(open, "exit=\"") ?? "",
                        secs: attr(open, "secs=\"") ?? "",
                        pty: attr(open, "pty=\"") == "true",
                        text: body
                    ))
                case "job_idle":
                    let jobName = attr(open, "name=\"").map(unescapeXML)
                    let why = attr(open, "why=\"").flatMap { $0.isEmpty ? nil : unescapeXML($0) }
                    out.append(.jobIdle(
                        id: from,
                        command: unescapeXML(attr(open, "command=\"") ?? ""),
                        name: jobName,
                        quiet: attr(open, "quiet=\"") ?? "",
                        why: why,
                        text: body
                    ))
                case "schedule":
                    out.append(.schedule(
                        name: from,
                        at: attr(open, "at=\"") ?? "",
                        quiet: attr(open, "quiet=\"") == "true",
                        text: body
                    ))
                case "reminder":
                    out.append(.reminder(
                        id: from,
                        after: attr(open, "after=\"") ?? "",
                        late: attr(open, "late=\"") == "true",
                        text: body
                    ))
                case "message":
                    out.append(.peer(from: from, text: body))
                case "advisory":
                    let sev = (from == "concern" || from == "blocker") ? from : "nit"
                    out.append(.advisory(severity: sev, text: unescapeXML(trim(body))))
                case "child_lost":
                    out.append(.childLost(
                        name: unescapeXML(from),
                        clock: attr(open, "at=\"") ?? "",
                        why: unescapeXML(attr(open, "why=\"") ?? ""),
                        text: trim(body)
                    ))
                case "child_stalled", "peer_state":
                    let stalled = name == "child_stalled"
                    let last = stalled ? attr(open, " last=\"").flatMap { $0.isEmpty ? nil : unescapeXML($0) } : nil
                    out.append(.childState(
                        stalled: stalled,
                        child: unescapeXML(from),
                        word: attr(open, stalled ? " phase=\"" : " state=\"") ?? "",
                        secs: attr(open, stalled ? " quiet_secs=\"" : " since_secs=\"") ?? "",
                        last: last,
                        clock: attr(open, " at=\"") ?? "",
                        text: trim(body)
                    ))
                case "autoresearch":
                    out.append(.autoresearch(
                        slug: unescapeXML(from),
                        event: unescapeXML(attr(open, "event=\"") ?? ""),
                        text: trim(body)
                    ))
                case "cell_result":
                    out.append(.cellResult(parseCellResult(open: open, run: from, body: body)))
                case "desk":
                    let manual: String
                    if let j = body.range(of: "</journal>") {
                        manual = trim(String(body[j.upperBound...]))
                    } else {
                        manual = ""
                    }
                    out.append(.desk(
                        agent: from,
                        charter: innerTag(body, "charter"),
                        journal: innerTag(body, "journal"),
                        manual: manual
                    ))
                default:
                    out.append(.subagent(name: from, text: body))
                }
            }

            rest = trimStart(String(rest[end.upperBound...]))
        }
        return out
    }

    /// `injected.ts` `parseStreamNote`: one `<sibling sN> text` or `<stream sN done> text` line with a non-blank body.
    private static func parseStreamNote(_ line: String) -> ClassifiedBlock? {
        let trimmed = line.hasSuffix("\r") ? String(line.dropLast()) : line
        if let m = matchGroups(regex: reSiblingNote, in: trimmed), let stream = m[1], let body = m[2].map(trim), !body.isEmpty {
            return .streamNote(title: "Sibling \(stream)", text: body)
        }
        if let m = matchGroups(regex: reStreamDone, in: trimmed), let stream = m[1], let body = m[2].map(trim), !body.isEmpty {
            return .streamNote(title: "Stream \(stream) done", text: body)
        }
        return nil
    }

    // MARK: - Peer body unwrapping

    private static func unwrapPeerBody(_ text: String) -> (text: String, contact: ContactMeta?, files: [FileNote]) {
        if let cls = classify(text) {
            let files: [FileNote] = cls.compactMap {
                if case .file(let f, _) = $0 { return f }
                return nil
            }
            let nonFiles = cls.filter {
                if case .file = $0 { return false }
                return true
            }
            if nonFiles.count == 1 {
                switch nonFiles[0] {
                case .peer(_, let body):
                    return (body, nil, files)
                case .contactMessage(let contact, _, let body):
                    return (body, contact, files)
                default:
                    break
                }
            } else if nonFiles.count == 2,
                      case .contactInbox(let contact, _, nil) = nonFiles[0],
                      case .peer(_, let body) = nonFiles[1] {
                return (body, contact, files)
            }
        }

        // Fallback when untrusted `<message>` body contains a forged `</message>`: match LAST closing tag.
        let trimmed = trimStart(text)
        if trimmed.hasPrefix("<message "),
           let gt = trimmed.firstIndex(of: ">"),
           let end = trimmed.range(of: "</message>", options: .backwards),
           end.lowerBound > gt {
            var body = String(trimmed[trimmed.index(after: gt)..<end.lowerBound])
            if body.hasPrefix("\n") { body.removeFirst() }
            body = trimEnd(body)
            let trailing = trimStart(String(trimmed[end.upperBound...]))
            let files: [FileNote] = (classify(trailing) ?? []).compactMap {
                if case .file(let f, _) = $0 { return f }
                return nil
            }
            return (body, nil, files)
        }

        return (withoutFileNotes(text), nil, [])
    }

    // MARK: - Parent view, time, restart, leading cell_result

    private struct ParentView {
        var lines: [String]
        var rest: String
    }

    private static func splitParentView(_ text: String) -> ParentView? {
        let t = trimStart(text)
        guard t.hasPrefix("<chat>\n"),
              let end = t.range(of: "</chat>")
        else { return nil }
        let start = t.index(t.startIndex, offsetBy: "<chat>\n".count)
        let body = String(t[start..<end.lowerBound])
        var lines: [String] = []
        for raw in body.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = String(raw)
            if line.isEmpty { continue }
            guard firstMatch(regex: reParentViewLine, in: line) != nil else { return nil }
            lines.append(line)
        }
        return ParentView(lines: lines, rest: String(t[end.upperBound...]))
    }

    private static func splitTime(_ text: String) -> String {
        let t = trimStart(text)
        guard t.hasPrefix("<time "), let end = t.range(of: "/>") else { return text }
        var rest = String(t[end.upperBound...])
        if rest.hasPrefix("\n") { rest.removeFirst() }
        return rest
    }

    private static func splitRestart(_ output: String) -> (text: String, restart: RestartNote?) {
        let t = splitTime(output)
        guard t.hasPrefix("<engine_restart "), let end = t.range(of: "/>") else {
            return (t, nil)
        }
        let note = parseRestartTag(String(t[..<end.upperBound]))
        var rest = String(t[end.upperBound...])
        if rest.hasPrefix("\n") { rest.removeFirst() }
        return (splitTime(rest), note)
    }

    private static func splitLeadingCellResults(_ text: String) -> (cells: [CellResult], rest: String) {
        var cells: [CellResult] = []
        let close = "</cell_result>"
        var rest = text
        while true {
            let s = trimStart(rest)
            guard s.hasPrefix("<cell_result "),
                  let gt = s.firstIndex(of: ">"),
                  let end = s.range(of: close, range: s.index(after: gt)..<s.endIndex)
            else { break }
            let open = String(s[s.index(after: s.startIndex)..<gt])
            guard let run = attr(open, "run=\"") else { break }
            var body = String(s[s.index(after: gt)..<end.lowerBound])
            if body.hasPrefix("\n") { body.removeFirst() }
            cells.append(parseCellResult(open: open, run: run, body: trimEnd(body)))
            rest = String(s[end.upperBound...])
        }
        return (cells, cells.isEmpty ? text : trimStart(rest))
    }

    /// Peel trailing bare harness note blocks (`<ledger>`, `<recall>`, `<log_hits>`, `<tools>`)
    /// appended at the end of a user row. Only bare open tags starting at column 0 (start of string
    /// or immediately after a newline) with matching closing tags and no intervening close tag are peeled;
    /// attributed tags (e.g. `<log_hits foo="x">`) and inline prose mentions stay untouched.
    private static func splitTrailingHarnessNotes(_ text: String) -> (rest: String, notes: [(note: String, text: String)]) {
        var reversed: [(note: String, text: String)] = []
        var rest = text
        let tagNames = harnessNotes.keys.sorted()

        while true {
            let s = trimEnd(rest)
            var matched = false
            for tag in tagNames {
                let close = "</\(tag)>"
                guard s.hasSuffix(close) else { continue }
                let closeStart = s.index(s.endIndex, offsetBy: -close.count)
                let open = "<\(tag)>"
                guard let openRange = s.range(of: open, options: .backwards, range: s.startIndex..<closeStart) else {
                    continue
                }
                let atLineStart = openRange.lowerBound == s.startIndex
                    || s[s.index(before: openRange.lowerBound)].isNewline
                guard atLineStart else { continue }
                let bodyRange = openRange.upperBound..<closeStart
                guard s.range(of: close, range: bodyRange) == nil else { continue }

                let body = trim(String(s[bodyRange]))
                reversed.append((note: tag, text: body))
                rest = String(s[..<openRange.lowerBound])
                matched = true
                break
            }
            if !matched { break }
        }

        if reversed.isEmpty {
            return (text, [])
        }
        return (trimEnd(rest), reversed.reversed())
    }

    private static func parseCellResult(open: String, run: String, body: String) -> CellResult {
        CellResult(
            run: run,
            name: attr(open, " name=\"").map(unescapeXML),
            label: attr(open, " label=\"").map(unescapeXML),
            cell: attr(open, " cell=\""),
            exit: attr(open, " exit=\"") ?? "",
            secs: attr(open, " secs=\"") ?? "",
            text: body
        )
    }

    private static func cellResultCard(_ c: CellResult) -> TranscriptRow {
        let target = c.label ?? c.name ?? c.cell.map { "#\($0)" } ?? c.run
        let subParts = [
            c.exit.isEmpty ? nil : "exit \(c.exit)",
            c.secs.isEmpty ? nil : "\(c.secs)s",
        ].compactMap { $0 }
        return .card(
            kind: .cellResult,
            title: "Cell · \(target)",
            subtitle: nonEmpty(subParts.joined(separator: " · ")),
            body: nonEmpty(c.text)
        )
    }

    // MARK: - Specific block parsers

    private static func parseWake(_ text: String) -> ClassifiedBlock? {
        guard let m = matchGroups(regex: reWake, in: text) else { return nil }
        let id = m[1]
        let title = m[2]
        let reason = m[3] ?? ""
        let count = m[4].flatMap(Int.init)
        let open = m[5] ?? ""
        let body = m[6]
        let comments = m[8]
        let anomaly = m[9].map(parseAnomaly)
        let state = body != nil ? attr(open, "state=\"") : nil
        return .wake(task: id, title: title, reason: reason, count: count, state: state, body: body, comments: comments, anomaly: anomaly)
    }

    private static func parseAnomaly(_ text: String) -> AnomalyBlock {
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        func line(_ key: String) -> String? {
            let prefix = "- \(key): "
            guard let hit = lines.first(where: { $0.hasPrefix(prefix) }) else { return nil }
            return String(hit.dropFirst(prefix.count))
        }
        func list(_ raw: String?) -> [String] {
            guard let raw, !raw.isEmpty, raw != "(none)" else { return [] }
            return raw.components(separatedBy: ", ")
        }
        guard let agent = firstCapture(regex: reAnomalyAgent, in: text),
              let rule = line("rule"), firstMatch(regex: reAnomalyRule, in: rule) != nil,
              let vt = line("value").flatMap({ matchGroups(regex: reAnomalyValueThreshold, in: $0) }),
              let value = vt[1].flatMap(Int.init),
              let threshold = vt[2].flatMap(Int.init),
              let windowRaw = line("window_ms"), firstMatch(regex: reAnomalyDigits, in: windowRaw) != nil,
              let windowMs = Int(windowRaw),
              let sessionsRaw = line("sessions")
        else {
            return AnomalyBlock(text: text, fields: nil)
        }
        return AnomalyBlock(
            text: text,
            fields: AnomalyFields(
                agent: agent,
                rule: rule,
                value: value,
                threshold: threshold,
                windowMs: windowMs,
                sessions: list(sessionsRaw),
                staleDoing: list(line("stale_doing"))
            )
        )
    }

    private static func anomalyRuleInfo(_ rule: String, agent: String) -> (label: String, title: String) {
        switch rule {
        case "spawns":
            return ("Subagent spawns", "\(agent) is over its spawns limit")
        case "live_children":
            return ("Live subagents", "\(agent) has too many live subagents")
        case "model_calls":
            return ("Model calls", "\(agent) is over its model call limit")
        case "tokens":
            return ("Tokens", "\(agent) is over its token limit")
        case "tool_errors":
            return ("Tool errors", "\(agent) is over its tool error limit")
        case "stale_doing":
            return ("Tasks doing with no progress", "\(agent) has stale doing tasks")
        case "repeated_calls":
            return ("Repeated identical tool calls", "\(agent) keeps repeating the same tool call")
        default:
            return (rule.replacingOccurrences(of: "_", with: " "), "\(agent) tripped its \(rule) rule")
        }
    }

    private static func anomalyCard(_ anomaly: AnomalyBlock, task: String?, count: Int?) -> TranscriptRow {
        let taskPart = task.map { "task \(String($0.suffix(6)))" } ?? "no task"
        let countPart = count.flatMap { $0 > 1 ? "×\($0)" : nil }
        guard let f = anomaly.fields else {
            let subParts = [countPart, "team health", "wake, \(taskPart)"].compactMap { $0 }
            return .card(
                kind: .anomaly,
                title: "Anomaly",
                subtitle: subParts.joined(separator: " · "),
                body: nonEmpty(trim(anomaly.text))
            )
        }
        let info = anomalyRuleInfo(f.rule, agent: f.agent)
        let subParts = ["Anomaly", countPart, "team health", "wake, \(taskPart)"].compactMap { $0 }
        let sessionsText = f.sessions.isEmpty ? "none" : f.sessions.map { String($0.prefix(8)) }.joined(separator: " · ")
        var bodyLines = [
            "Agent: \(f.agent)",
            "Rule: \(info.label) (\(f.rule))",
            "Value: \(f.value) against a threshold of \(f.threshold)",
            "Window: last \(humanSecs(f.windowMs / 1000))",
            "Sessions: \(sessionsText)",
        ]
        if !f.staleDoing.isEmpty {
            bodyLines.append("Tasks: \(f.staleDoing.joined(separator: ", "))")
        }
        return .card(
            kind: .anomaly,
            title: info.title,
            subtitle: subParts.joined(separator: " · "),
            body: bodyLines.joined(separator: "\n")
        )
    }

    private static func parseResume(_ text: String) -> ClassifiedBlock {
        if let m = matchGroups(regex: reResumeRestored, in: text) {
            return .resume(restored: true, clock: m[1] ?? "", working: m[2], previous: nil, summary: text)
        }
        let fresh = matchGroups(regex: reResumeFresh, in: text)
        let clock = fresh?[1] ?? ""
        let previous = fresh?[2]
        return .resume(restored: false, clock: clock, working: nil, previous: previous, summary: text)
    }

    private static func parseFileTag(_ tag: String) -> FileNote? {
        let a = tagAttrs(tag)
        guard let holder = a["holder"], !holder.isEmpty,
              let file = a["file"], !file.isEmpty,
              let name = a["name"], !name.isEmpty,
              let state = a["state"], state == "receiving" || state == "received" || state == "failed"
        else { return nil }
        let bytes = a["bytes"].flatMap { Int($0) }
        return FileNote(
            from: a["from"] ?? "",
            message: a["message"] ?? "",
            name: name,
            type: a["type"] ?? "",
            state: state,
            holder: holder,
            id: file,
            bytes: bytes,
            saved: a["saved"],
            reason: a["reason"]
        )
    }

    private static func parseFileNotice(_ text: String) -> FileNote? {
        guard let cls = classify(text), cls.count == 1, case .file(let f, _) = cls[0] else { return nil }
        return f
    }

    private static func withoutFileNotes(_ text: String) -> String {
        let kept = text.split(separator: "\n", omittingEmptySubsequences: false).filter { raw in
            let line = String(raw)
            if line.hasPrefix("<message_file ") && line.hasSuffix("/>") && parseFileTag(line) != nil {
                return false
            }
            if firstMatch(regex: reFileHint, in: line) != nil {
                return false
            }
            return true
        }
        return trimEnd(kept.joined(separator: "\n"))
    }

    private static func parseContactMeta(_ tag: String) -> ContactMeta {
        let a = tagAttrs(tag)
        return ContactMeta(
            contact: a["contact"] ?? "",
            machine: a["machine"] ?? "",
            export: a["export"] ?? "",
            cap: a["cap"] ?? ""
        )
    }

    private static func parseMovedTag(_ tag: String) -> MovedNote {
        let a = tagAttrs(tag)
        return MovedNote(
            to: a["to"] ?? "",
            from: a["from"] ?? "",
            os: a["os"] ?? "",
            cwd: a["cwd"] ?? "",
            cwdMissing: a["cwd_missing"] == "true",
            cwdWas: a["cwd_was"],
            clock: a["at"] ?? "",
            jobsLeft: a["jobs_left"].flatMap(Int.init) ?? 0,
            runtime: a["runtime"] ?? "",
            approvals: a["approvals"] ?? "",
            messaging: a["messaging"] != "off",
            pending: a["pending"] == "true"
        )
    }

    private static func movedNote(from m: HistoryMoved) -> MovedNote {
        let clock: String
        if let at = m.at, let tIdx = at.firstIndex(of: "T") {
            let afterT = at[at.index(after: tIdx)...]
            clock = String(afterT.prefix(8))
        } else {
            clock = ""
        }
        let osDisplay = (m.osName?.isEmpty == false ? m.osName : m.os) ?? ""
        return MovedNote(
            to: m.to ?? "",
            from: m.from ?? "",
            os: osDisplay,
            cwd: m.cwd ?? "",
            cwdMissing: m.cwdMissing ?? false,
            cwdWas: m.cwdWas,
            clock: clock,
            jobsLeft: Int(m.jobsLeft ?? 0),
            runtime: m.runtime ?? "",
            approvals: m.approvals ?? "",
            messaging: m.messaging ?? true,
            pending: m.pending ?? false
        )
    }

    private static func parseRestartTag(_ tag: String) -> RestartNote {
        let a = tagAttrs(tag)
        let afterRaw = (a["after"] ?? "").replacingOccurrences(of: "s", with: "")
        return RestartNote(
            clock: a["at"] ?? "",
            after: Int(afterRaw) ?? 0,
            cause: a["kind"] ?? "",
            from: a["from"],
            to: a["to"],
            replayed: a["replayed"].flatMap(Int.init) ?? 0,
            interrupted: a["interrupted"].flatMap(Int.init) ?? 0
        )
    }

    // MARK: - Card formatters

    private static func movedCard(_ m: MovedNote) -> TranscriptRow {
        let baseTitle = "Session moved to \(m.to.isEmpty ? "another machine" : m.to)"
        let titleParts = [
            baseTitle,
            nonEmpty(m.os),
            nonEmpty(m.cwd).map(tildePath),
        ].compactMap { $0 }
        let subParts: [String] = [
            m.from.isEmpty ? nil : "from \(m.from)",
            m.clock.isEmpty ? nil : String(m.clock.prefix(5)),
            m.runtime == "reset" ? "Python runtime reset" : nil,
            m.jobsLeft > 0 ? "\(m.jobsLeft) \(m.jobsLeft == 1 ? "job" : "jobs") left on \(m.from.isEmpty ? "the old machine" : m.from)" : nil,
            m.approvals.isEmpty ? nil : "approvals kept: \(m.approvals == "ask" ? "Ask" : m.approvals == "off" ? "Off" : m.approvals)",
            !m.messaging ? "agent messaging off" : nil,
            m.pending ? "open turn waits for Resume" : nil,
        ].compactMap { $0 }
        let body: String? = m.cwdMissing
            ? "\(tildePath(m.cwdWas ?? "the folder")) does not exist on \(m.to.isEmpty ? "target" : m.to) — working in \(tildePath(m.cwd))"
            : nil
        return .card(kind: .moved, title: titleParts.joined(separator: " · "), subtitle: nonEmpty(subParts.joined(separator: " · ")), body: body)
    }

    private static func restartCard(_ r: RestartNote) -> TranscriptRow {
        let moved = r.cause == "transfer" || r.cause == "takeover"
        let head = moved
            ? "Resumed on \(r.to ?? "this machine") after \(humanSecs(r.after))"
            : "Resumed after \(humanSecs(r.after))"
        let causeStr: String?
        if moved {
            causeStr = r.from.map { "\(r.cause == "takeover" ? "taken over" : "moved") from \($0)" }
        } else {
            switch r.cause {
            case "crash": causeStr = "the engine crashed"
            case "shutdown": causeStr = "the engine shut down"
            case "update": causeStr = "the engine updated"
            case "": causeStr = nil
            default: causeStr = "\(r.cause) restart"
            }
        }
        let parts = [
            head,
            causeStr,
            r.replayed > 0 ? "\(r.replayed) \(r.replayed == 1 ? "call" : "calls") replayed" : nil,
            r.interrupted > 0 ? "\(r.interrupted) \(r.interrupted == 1 ? "call" : "calls") interrupted" : nil,
        ].compactMap { $0 }
        return .card(kind: .engineRestart, title: parts.joined(separator: " · "), subtitle: nil, body: nil)
    }

    private static func fileCard(_ f: FileNote, ended: Bool) -> TranscriptRow {
        let sizeStr = f.bytes.map(formatBytes)
        let subParts = [
            nonEmpty(f.state),
            sizeStr,
            nonEmpty(f.from).map { "from \($0)" },
            ended ? "not given to agent" : nil,
        ].compactMap { $0 }
        return .card(
            kind: .file,
            title: f.name,
            subtitle: nonEmpty(subParts.joined(separator: " · ")),
            body: f.reason.flatMap { nonEmpty($0) }
        )
    }

    // MARK: - User-bubble prefix parsers

    private struct MeetingLine {
        var label: String
        var body: String
    }

    private static func parseMeetingLine(_ text: String) -> MeetingLine? {
        if let m = matchGroups(regex: reMeetingDismissed, in: text), let topic = m[1] {
            return MeetingLine(label: "dismissed “\(topic)”", body: "")
        }
        if let m = matchGroups(regex: reMeetingNudge, in: text) {
            return MeetingLine(label: "reminder: brief it", body: m[1] ?? "")
        }
        guard let m = matchGroupsWithRange(regex: reMeetingHead, in: text), let head = m.groups[1] else {
            return nil
        }
        let body = String(text[m.range.upperBound...])
        if firstMatch(regex: reMeetingStamp, in: head) != nil {
            if body.hasPrefix("started.") {
                return MeetingLine(label: "meeting started", body: trim(String(body.dropFirst("started.".count))))
            }
            return MeetingLine(label: "transcript \(head)", body: body)
        }
        if let r = matchGroups(regex: reMeetingRequest, in: head), let mode = r[1] {
            return MeetingLine(label: "request · \(mode)", body: body)
        }
        if let tap = matchGroups(regex: reMeetingTapped, in: head), let topic = tap[1] {
            return MeetingLine(label: "tapped “\(topic)”", body: body)
        }
        if let deep = matchGroups(regex: reMeetingDeeper, in: head), let topic = deep[1] {
            return MeetingLine(label: "deeper on “\(topic)”", body: body)
        }
        if head == "summary" {
            return MeetingLine(label: "summary requested", body: body)
        }
        return nil
    }

    private static func parseBroadcast(_ text: String) -> (id: String, count: Int, text: String)? {
        let s = trimStart(text)
        guard let m = matchGroupsWithRange(regex: reBroadcast, in: s),
              let id = m.groups[1],
              let countStr = m.groups[2],
              let count = Int(countStr)
        else { return nil }
        return (id, count, String(s[m.range.upperBound...]))
    }

    private struct AppInput {
        var name: String
        var version: String
        var action: String?
        var message: String
    }

    private static func parseAppInput(_ text: String) -> AppInput? {
        guard let m = matchGroupsWithRange(regex: reAppHead, in: text),
              let name = m.groups[1],
              let version = m.groups[2]
        else { return nil }
        let action = m.groups[4]
        var rest = String(text[m.range.upperBound...])
        if let formRange = firstMatch(regex: reAppForm, in: rest) {
            rest = String(rest[..<formRange.lowerBound])
        }
        if let ctxRange = rest.range(of: "\n\ncontext:\n") {
            rest = String(rest[..<ctxRange.lowerBound])
        }
        return AppInput(name: name, version: version, action: action, message: rest)
    }

    private static func originOf(text: String, channel: HistoryChannel?) -> HistoryChannel? {
        if let channel { return channel }
        if let m = matchGroups(regex: reSlackMarker, in: text), let kind = m[1] {
            return HistoryChannel(via: "slack", chat: kind == "dm" ? "dm" : "group")
        }
        return nil
    }

    private static func shownText(text: String, channel: HistoryChannel?) -> String {
        var s = text
        if let r = firstMatch(regex: reSlackMarker, in: s) {
            s = String(s[r.upperBound...])
        }
        if let from = channel?.from, !from.isEmpty, s.hasPrefix("\(from): ") {
            s = String(s.dropFirst(from.count + 2))
        }
        return s
    }

    private static func originLabel(_ o: HistoryChannel) -> String {
        let whereStr: String
        switch o.via {
        case "slack":
            if o.chat == "dm" { whereStr = "Slack · DM" }
            else if let title = o.title, !title.isEmpty { whereStr = "Slack · #\(title)" }
            else { whereStr = "Slack · channel" }
        case "signal":
            whereStr = "Signal"
        case "whatsapp":
            if o.chat == "group" { whereStr = "WhatsApp · \(o.title?.isEmpty == false ? o.title! : "group")" }
            else { whereStr = "WhatsApp" }
        case "telegram":
            if o.chat == "dm" { whereStr = "Telegram · DM" }
            else { whereStr = "Telegram · \(o.title?.isEmpty == false ? o.title! : "group")" }
        default:
            whereStr = o.via.capitalized
        }
        if let from = o.from, !from.isEmpty {
            return "\(whereStr) · from \(from)"
        }
        return whereStr
    }

    private struct AttachRef {
        var kind: String
        var id: String
        var title: String
        var meta: String
    }

    private static func parseAttachments(_ text: String) -> (refs: [AttachRef], body: String) {
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        var refs: [AttachRef] = []
        var i = 0
        while i < lines.count {
            let line = lines[i]
            if let m = matchGroups(regex: reAttached, in: line),
               let kind = m[1], let id = m[2], let title = m[3] {
                refs.append(AttachRef(kind: kind, id: id, title: unescapeBackslash(title), meta: m[4] ?? ""))
                i += 1
            } else if let m = matchGroups(regex: reLegacyDoc, in: line),
                      let id = m[1], let title = m[2] {
                let isKnowledge = id.hasPrefix("knowledge:")
                refs.append(AttachRef(
                    kind: isKnowledge ? "knowledge" : "note",
                    id: isKnowledge ? String(id.dropFirst("knowledge:".count)) : id,
                    title: unescapeBackslash(title),
                    meta: ""
                ))
                i += 1
            } else {
                break
            }
        }
        return (refs, lines[i...].joined(separator: "\n"))
    }

    private static func parseVoiceNote(_ text: String) -> (secs: Int, body: String)? {
        guard let m = matchGroupsWithRange(regex: reVoiceNote, in: text),
              let secsStr = m.groups[1],
              let secs = Int(secsStr)
        else { return nil }
        return (secs, String(text[m.range.upperBound...]))
    }

    private static func parseSpoken(_ text: String) -> (secs: Int, interrupted: Bool, text: String)? {
        let s = trimStart(text)
        guard let m = matchGroupsWithRange(regex: reSpoken, in: s),
              let secsStr = m.groups[1],
              let secs = Int(secsStr)
        else { return nil }
        return (secs, m.groups[2] != nil, String(s[m.range.upperBound...]))
    }

    private static func parseCommand(_ text: String) -> (secs: Int?, body: String)? {
        guard let m = matchGroupsWithRange(regex: reCommand, in: text) else { return nil }
        let secs = m.groups[1].flatMap(Int.init)
        return (secs, String(text[m.range.upperBound...]))
    }

    private struct BoardRef {
        var doc: String
        var block: String?
        var at: String?
    }

    private struct BoardAsk {
        var ref: BoardRef
        var quote: String?
        var question: String
    }

    private static func parseBoardAsk(_ body: String) -> BoardAsk? {
        let lines = body.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        guard let first = lines.first, let ref = parseBoardHeader(first) else { return nil }
        var quote: [String] = []
        var i = 1
        while i < lines.count && lines[i].hasPrefix("> ") {
            quote.append(String(lines[i].dropFirst(2)))
            i += 1
        }
        let question = trim(lines[i...].joined(separator: "\n"))
        return BoardAsk(ref: ref, quote: quote.isEmpty ? nil : quote.joined(separator: "\n"), question: question)
    }

    private static func parseBoardHeader(_ line: String) -> BoardRef? {
        guard let m = matchGroups(regex: reBoardHead, in: line), let doc = m[1] else { return nil }
        var ref = BoardRef(doc: doc, block: nil, at: nil)
        let tail = m[2] ?? ""
        for part in tail.components(separatedBy: " · ") where !part.isEmpty {
            if let b = matchGroups(regex: reBoardBlock, in: part), let block = b[1] {
                if ref.block != nil { return nil }
                ref.block = block
                continue
            }
            guard let at = parseBoardAt(part), ref.at == nil else { return nil }
            ref.at = at
        }
        return ref
    }

    private static func parseBoardAt(_ field: String) -> String? {
        if let m = matchGroups(regex: reBoardWord, in: field), let kind = m[1], let val = m[2] {
            if kind == "node" { return "node \(val)" }
            guard let n = Int(val), n >= 0 else { return nil }
            return "\(kind) \(n)"
        }
        if field.contains("..") { return nil }
        if let p = matchGroups(regex: reBoardPath, in: field), let path = p[1], let a = p[2] {
            if let b = p[3], b != a { return "\(path):\(a)-\(b)" }
            return "\(path):\(a)"
        }
        if !field.contains(where: \.isWhitespace) && !["block", "node", "step", "stale"].contains(field) {
            return field
        }
        return nil
    }

    private static func formatBoardPlace(_ ref: BoardRef) -> String {
        [ref.at, ref.block.map { "block \($0)" }].compactMap { $0 }.joined(separator: " · ").isEmpty
            ? ref.doc
            : [ref.at, ref.block.map { "block \($0)" }].compactMap { $0 }.joined(separator: " · ")
    }

    // MARK: - Screen lines & binary tokens (`screen-context.ts`)

    private struct ScreenChipInfo {
        var label: String
        var detail: String?
    }

    private struct BinaryToken {
        var isDocument: Bool
        var name: String
    }

    private static func parseScreenLines(_ text: String) -> (body: String, screens: [ScreenChipInfo], tokens: [BinaryToken]) {
        var tokens: [BinaryToken] = []
        let ns = text as NSString
        let matches = reBinaryToken.matches(in: text, range: NSRange(location: 0, length: ns.length))
        var stripped = ""
        var lastEnd = 0
        for m in matches {
            let range = m.range
            if range.location > lastEnd {
                stripped += ns.substring(with: NSRange(location: lastEnd, length: range.location - lastEnd))
            }
            let kind = ns.substring(with: m.range(at: 1))
            let name = ns.substring(with: m.range(at: 2))
            tokens.append(BinaryToken(isDocument: kind == "document", name: name))
            lastEnd = range.location + range.length
        }
        if lastEnd < ns.length {
            stripped += ns.substring(from: lastEnd)
        }

        var screens: [ScreenChipInfo] = []
        var bodyLines: [String] = []
        for rawLine in stripped.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = String(rawLine)
            if let screen = parseScreenLine(line) {
                screens.append(screen)
            } else {
                bodyLines.append(line)
            }
        }
        return (trim(bodyLines.joined(separator: "\n")), screens, tokens)
    }

    private static func parseScreenLine(_ line: String) -> ScreenChipInfo? {
        // Companion's own Point-and-send format: `[screen] <summary>`.
        if line.hasPrefix("[screen] ") {
            let rest = trim(String(line.dropFirst("[screen] ".count)))
            if !rest.isEmpty {
                let clipped = rest.count > 48 ? String(rest.prefix(47)) + "…" : rest
                return ScreenChipInfo(label: "Screen", detail: clipped)
            }
        }
        guard let m = matchGroups(regex: reScreenHead, in: line),
              let idx = m[1], let count = m[2]
        else { return nil }
        if let gesturesStr = m[6], !gesturesStr.isEmpty {
            for g in splitGestures(gesturesStr) {
                guard isValidGesture(g) else { return nil }
            }
        }
        let app = m[3].map(unescapeBackslash)
        let title = m[4].map(unescapeBackslash)
        let label = app ?? title ?? "Screen \(idx)/\(count)"
        let detail = app != nil ? title : nil
        return ScreenChipInfo(label: label, detail: detail)
    }

    private static func splitGestures(_ s: String) -> [String] {
        var out: [String] = []
        var current = ""
        var quoted = false
        var i = s.startIndex
        while i < s.endIndex {
            let c = s[i]
            if c == "\\" && quoted {
                current.append(c)
                i = s.index(after: i)
                if i < s.endIndex {
                    current.append(s[i])
                    i = s.index(after: i)
                }
                continue
            }
            if c == "\"" {
                quoted.toggle()
                current.append(c)
                i = s.index(after: i)
                continue
            }
            if !quoted && c == ";" {
                let next = s.index(after: i)
                if next < s.endIndex && s[next] == " " {
                    out.append(current)
                    current = ""
                    i = s.index(after: next)
                    continue
                }
            }
            current.append(c)
            i = s.index(after: i)
        }
        out.append(current)
        return out
    }

    private static func isValidGesture(_ s: String) -> Bool {
        firstMatch(regex: reGestureCircled, in: s) != nil
            || firstMatch(regex: reGestureUnderlined, in: s) != nil
            || firstMatch(regex: reGestureRested, in: s) != nil
            || firstMatch(regex: reGestureEndedAt, in: s) != nil
            || s.hasPrefix("ended on ")
    }

    // MARK: - Slack shared messages (`channel-origin.ts`)

    private struct SharedMessage {
        var forwarded: Bool
        var author: String
        var channel: String?
        var time: String?
        var body: String
        var files: String?
    }

    private enum SlackSegment {
        case text(String)
        case shared(SharedMessage)
        case attachment(from: String?, text: String)
    }

    private static func containsSharedHeader(_ text: String) -> Bool {
        text.split(separator: "\n", omittingEmptySubsequences: false).contains {
            parseSharedHeader(String($0)) != nil
        }
    }

    private static func parseSharedHeader(_ line: String) -> (forwarded: Bool, author: String, channel: String?, time: String?)? {
        guard let m = matchGroups(regex: reSharedHead, in: line),
              let kind = m[1], let restRaw = m[2]
        else { return nil }
        let parts = restRaw.components(separatedBy: " · ")
        guard let author = parts.first, !author.isEmpty else { return nil }
        var channel: String?
        var time: String?
        var at = 0
        for part in parts.dropFirst() {
            if at < 1 && part.hasPrefix("#") && part.count > 1 {
                channel = String(part.dropFirst())
                at = 1
            } else if at < 2 && firstMatch(regex: reSharedTime, in: part) != nil {
                time = part
                at = 2
            } else if at < 3 && firstMatch(regex: reSharedURL, in: part) != nil {
                at = 3
            } else {
                return nil
            }
        }
        return (kind == "forwarded", author, channel, time)
    }

    private static func parseShared(_ text: String, allowAttachment: Bool) -> [SlackSegment] {
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        var out: [SlackSegment] = []
        var plain: [String] = []
        func flush() {
            if !plain.isEmpty {
                out.append(.text(plain.joined(separator: "\n")))
                plain.removeAll()
            }
        }
        var i = 0
        while i < lines.count {
            let line = lines[i]
            if let head = parseSharedHeader(line) {
                var j = i + 1
                var quoted: [String] = []
                while j < lines.count, firstMatch(regex: reSharedQuote, in: lines[j]) != nil {
                    let q = lines[j]
                    quoted.append(q.count >= 2 ? String(q.dropFirst(2)) : "")
                    j += 1
                }
                var files: String?
                if j < lines.count, let fm = matchGroups(regex: reSharedFiles, in: lines[j]), let f = fm[1] {
                    files = f
                    j += 1
                }
                if j < lines.count, firstMatch(regex: reSharedSource, in: lines[j]) != nil {
                    j += 1
                }
                flush()
                out.append(.shared(SharedMessage(
                    forwarded: head.forwarded,
                    author: head.author,
                    channel: head.channel,
                    time: head.time,
                    body: quoted.joined(separator: "\n"),
                    files: files
                )))
                i = j
                continue
            }
            if allowAttachment, let a = matchGroups(regex: reSharedAttachment, in: line) {
                flush()
                out.append(.attachment(from: a[1], text: a[2] ?? ""))
                i += 1
                continue
            }
            plain.append(line)
            i += 1
        }
        flush()
        return out
    }

    private static func cleanMrkdwn(_ text: String) -> String {
        let ns = text as NSString
        let matches = reMrkdwn.matches(in: text, range: NSRange(location: 0, length: ns.length))
        guard !matches.isEmpty else { return text }
        var out = ""
        var at = 0
        for m in matches {
            if m.range.location > at {
                out += ns.substring(with: NSRange(location: at, length: m.range.location - at))
            }
            if m.range(at: 4).location != NSNotFound {
                let url = ns.substring(with: m.range(at: 4))
                let label = m.range(at: 5).location != NSNotFound ? ns.substring(with: m.range(at: 5)) : ""
                out += label.isEmpty ? url : label
            } else {
                let sigil = ns.substring(with: m.range(at: 1))
                let id = ns.substring(with: m.range(at: 2))
                let name = m.range(at: 3).location != NSNotFound ? ns.substring(with: m.range(at: 3)) : ""
                out += "\(sigil)\(name.isEmpty ? id : name)"
            }
            at = m.range.location + m.range.length
        }
        if at < ns.length { out += ns.substring(from: at) }
        return out
    }

    // MARK: - Helpers

    private static func stripVisionEnvelope(_ text: String) -> String {
        var s = trim(text)
        if s.hasPrefix("<vision_observation>") {
            s = trimStart(String(s.dropFirst("<vision_observation>".count)))
        }
        if s.hasSuffix("</vision_observation>") {
            s = trimEnd(String(s.dropLast("</vision_observation>".count)))
        }
        return s
    }

    private static func attr(_ open: String, _ key: String) -> String? {
        guard let r = open.range(of: key) else { return nil }
        let tail = open[r.upperBound...]
        if let quote = tail.firstIndex(of: "\"") {
            return String(tail[..<quote])
        }
        return String(tail)
    }

    private static func tagAttrs(_ tag: String) -> [String: String] {
        let ns = tag as NSString
        var out: [String: String] = [:]
        for m in reTagAttr.matches(in: tag, range: NSRange(location: 0, length: ns.length)) {
            let k = ns.substring(with: m.range(at: 1))
            let v = unescapeXML(ns.substring(with: m.range(at: 2)))
            out[k] = v
        }
        return out
    }

    private static func unescapeXML(_ s: String) -> String {
        s.replacingOccurrences(of: "&quot;", with: "\"")
            .replacingOccurrences(of: "&apos;", with: "'")
            .replacingOccurrences(of: "&lt;", with: "<")
            .replacingOccurrences(of: "&gt;", with: ">")
            .replacingOccurrences(of: "&amp;", with: "&")
    }

    private static func unescapeBackslash(_ s: String) -> String {
        var out = ""
        var i = s.startIndex
        while i < s.endIndex {
            if s[i] == "\\" {
                let next = s.index(after: i)
                if next < s.endIndex {
                    out.append(s[next])
                    i = s.index(after: next)
                    continue
                }
            }
            out.append(s[i])
            i = s.index(after: i)
        }
        return out
    }

    private static func innerTag(_ s: String, _ tag: String) -> String {
        guard let a = s.range(of: "<\(tag)>"),
              let b = s.range(of: "</\(tag)>", range: a.upperBound..<s.endIndex)
        else { return "" }
        return trim(String(s[a.upperBound..<b.lowerBound]))
    }

    private static func humanSecs(_ raw: String) -> String {
        guard let s = Int(raw) else { return raw }
        return humanSecs(s)
    }

    private static func humanSecs(_ s: Int) -> String {
        let h = s / 3600
        let m = (s % 3600) / 60
        if h > 0 { return m > 0 ? "\(h) h \(m) min" : "\(h) h" }
        return m > 0 ? "\(m) min" : "\(s) s"
    }

    private static func hhmm(_ iso: String) -> String {
        guard let m = matchGroups(regex: reHHMM, in: iso), let t = m[1] else { return iso }
        return t
    }

    private static func childWord(_ word: String) -> String {
        switch word {
        case "no_first_update": return "no first update"
        case "silent": return "gone quiet"
        case "not_running": return "not running"
        default: return word.replacingOccurrences(of: "_", with: " ")
        }
    }

    private static func capWords(_ cap: String) -> String {
        switch cap {
        case "read_only": return "read only"
        case "mutating": return "can change things"
        default: return cap.replacingOccurrences(of: "_", with: " ")
        }
    }

    private static func tildePath(_ path: String) -> String {
        guard let r = firstMatch(regex: reHomeDir, in: path) else { return path }
        return "~" + String(path[r.upperBound...])
    }

    private static func formatBytes(_ bytes: Int) -> String {
        if bytes < 1024 { return "\(bytes) B" }
        let kb = Double(bytes) / 1024.0
        if bytes < 1024 * 1024 { return formatSize(kb, unit: "KB") }
        let mb = kb / 1024.0
        if bytes < 1024 * 1024 * 1024 { return formatSize(mb, unit: "MB") }
        return formatSize(mb / 1024.0, unit: "GB")
    }

    private static func formatSize(_ v: Double, unit: String) -> String {
        if v < 10 {
            let s = String(format: "%.1f", v)
            return "\(s.hasSuffix(".0") ? String(s.dropLast(2)) : s) \(unit)"
        }
        return "\(Int(v.rounded())) \(unit)"
    }

    private static func worstSeverity(_ severities: [String]) -> String? {
        let rank: [String: Int] = ["advice": 0, "nit": 1, "concern": 2, "blocker": 3]
        return severities.max { (rank[$0] ?? -1) < (rank[$1] ?? -1) }
    }

    private static func nonEmpty(_ s: String) -> String? {
        s.isEmpty ? nil : s
    }

    private static func trim(_ s: String) -> String {
        s.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func trimStart(_ s: String) -> String {
        var i = s.startIndex
        while i < s.endIndex, s[i].isWhitespace { i = s.index(after: i) }
        return String(s[i...])
    }

    private static func trimEnd(_ s: String) -> String {
        var i = s.endIndex
        while i > s.startIndex {
            let prev = s.index(before: i)
            if !s[prev].isWhitespace { break }
            i = prev
        }
        return String(s[..<i])
    }

    // MARK: - Regex utilities & compiled patterns

    private static func regex(_ pattern: String, options: NSRegularExpression.Options = []) -> NSRegularExpression {
        try! NSRegularExpression(pattern: pattern, options: options)
    }

    private static func firstMatch(regex: NSRegularExpression, in s: String) -> Range<String.Index>? {
        let ns = s as NSString
        guard let m = regex.firstMatch(in: s, range: NSRange(location: 0, length: ns.length)) else { return nil }
        return Range(m.range, in: s)
    }

    private static func firstCapture(regex: NSRegularExpression, in s: String) -> String? {
        matchGroups(regex: regex, in: s)?[1]
    }

    private static func matchGroups(regex: NSRegularExpression, in s: String) -> [String?]? {
        matchGroupsWithRange(regex: regex, in: s)?.groups
    }

    private static func matchGroupsWithRange(regex: NSRegularExpression, in s: String) -> (range: Range<String.Index>, groups: [String?])? {
        let ns = s as NSString
        guard let m = regex.firstMatch(in: s, range: NSRange(location: 0, length: ns.length)),
              let fullRange = Range(m.range, in: s)
        else { return nil }
        var groups: [String?] = []
        groups.reserveCapacity(m.numberOfRanges)
        for i in 0..<m.numberOfRanges {
            let r = m.range(at: i)
            if r.location == NSNotFound {
                groups.append(nil)
            } else {
                groups.append(ns.substring(with: r))
            }
        }
        return (fullRange, groups)
    }

    private static let reSelfClosing = regex("^<(\(selfClosingTags.sorted().joined(separator: "|"))) ")
    private static let reTagAttr = regex(#"([a-z0-9_]+)="([^"]*)""#)
    private static let reFileHint = regex(#"^(?:Files from [^\n]* are arriving; a notice follows when each one is saved or fails\.|File notice from theuth[,:][^\n]*)(?:\n|$)"#)
    private static let reFileEnded = regex(#"^File notice from theuth: the share with [^\n]* has ended, so this was not given to the agent\."#)
    private static let reInboxNote = regex(#"^Messages in this session come from [^\n]*(?:\n|$)"#)
    private static let reMessageNote = regex(#"^This message comes from [^\n]*(?:\n|$)"#)
    static let wakePattern = #"^Wake: (?:task (\S+)(?: — (.*?))?|no task)\. Reason: ([a-z_]+)\.(?: \(Raised (\d+) times\.\))? Do not switch to another task until this wake is handled\.(?:\n\n<task ([^\n]*?)>\n([\s\S]*?)\n<\/task>)?(?:\n\n<roster>\n([\s\S]*?)\n<\/roster>)?(?:\n\n<comments>\n([\s\S]*?)\n<\/comments>)?(?:\n\n<anomaly>\n([\s\S]*?)\n<\/anomaly>)?$"#
    private static let reWake = regex(wakePattern)
    private static let reAnomalyAgent = regex(#"^Team health anomaly for agent `([^`\n]+)`:$"#, options: .anchorsMatchLines)
    private static let reAnomalyRule = regex(#"^[a-z_]+$"#)
    private static let reAnomalyValueThreshold = regex(#"^(\d+) \(threshold: (\d+)\)$"#)
    private static let reAnomalyDigits = regex(#"^\d+$"#)
    private static let reResumeRestored = regex(#"^The theuth engine restarted at (\d{2}:\d{2}:\d{2})(?: while you were working on: "([\s\S]*?)")?\. Your session with this harness has been restored"#)
    private static let reResumeFresh = regex(#"^The theuth engine restarted at (\d{2}:\d{2}:\d{2}) and your previous harness session(?: (\S+))? could not be loaded,[^\n]*\n"#)
    private static let reParentViewLine = regex(#"^(\d+)\+(\d+)\|[\s\S]*$"#)
    private static let reHHMM = regex(#"T(\d{2}:\d{2})"#)
    private static let reHomeDir = regex(#"^/(?:home|Users)/[^/]+(?=/|$)"#)
    private static let reSiblingNote = regex(#"^<sibling (s\d+)> ([^\r\n]+)$"#)
    private static let reStreamDone = regex(#"^<stream (s\d+) done> ([^\r\n]+)$"#)

    private static let reMeetingDismissed = regex(#"^\[meeting: user dismissed "([^"]*)" — not useful\]$"#)
    private static let reMeetingNudge = regex(#"^\[meeting: no brief was produced for ([\s\S]*?) — "#)
    private static let reMeetingHead = regex(#"^\[meeting ([^\]]*)\]\s?"#)
    private static let reMeetingStamp = regex(#"^(\d\d:\d\d:\d\d)$"#)
    private static let reMeetingRequest = regex(#"^request, (typed|spoken)$"#)
    private static let reMeetingTapped = regex(#"^tapped "([^"]*)"$"#)
    private static let reMeetingDeeper = regex(#"^deeper on "([^"]*)""#)

    private static let reBroadcast = regex(#"^\[broadcast ([0-9a-f]{4}) · (\d+) sessions\](?:\n|$)"#)
    private static let reAppHead = regex(#"^\[app (.+?) v(\d+) · ([^\]]+?)(?: · action (\S+))?\]\n"#)
    private static let reAppForm = regex(#"\n\nform(?: ([^\n:]+))?:\n"#)
    private static let reSlackMarker = regex(#"^\[slack (dm|channel)\](?:\n|$)"#)
    private static let reAttached = regex(#"^\[attached (note|knowledge|artifact|session|meeting|notebook|source|whiteboard|file|terminal) (\S+) "((?:[^"\\]|\\.)*)"(?: · ([^\]]*))?\]$"#)
    private static let reLegacyDoc = regex(#"^\[doc (\S+) "((?:[^"\\]|\\.)*)"\]$"#)
    private static let reVoiceNote = regex(#"^\s*\[voice note, (\d+) s\]\s*"#)
    private static let reSpoken = regex(#"^\[spoken, (\d+) s(, interrupted)?\]\s*"#)
    private static let reCommand = regex(#"^\s*\[command(?:, (\d+) s)?\]\s*"#)

    private static let reBoardHead = regex(#"^\[board (\S+)((?: · [^\]]+)*)\]$"#)
    private static let reBoardBlock = regex(#"^block (\S+)$"#)
    private static let reBoardWord = regex(#"^(node|step|stale) (.+)$"#)
    private static let reBoardPath = regex(#"^(.+?):(\d+)(?:-(\d+))?$"#)

    private static let reBinaryToken = regex(#" ?\[(image|document): ([^\]\n]+)\]"#)
    private static let reScreenHead = regex(#"^\[screen (\d+)/(\d+)(?: "((?:\\.|[^\\])*?)"(?= · ))?(?: · "((?:\\.|[^\\])*?)"(?= · ))?(?: · (\S+?)(?= · ))?(?: · pointer: (.*?))? · accessibility: (on|off)\]$"#)
    private static let reGestureCircled = regex(#"^circled \((-?\d+),(-?\d+)\)–\((-?\d+),(-?\d+)\)(?:: (.*))?$"#)
    private static let reGestureUnderlined = regex(#"^underlined \((-?\d+),(-?\d+)\)→\((-?\d+),(-?\d+)\)(?:: (.*))?$"#)
    private static let reGestureRested = regex(#"^rested on \((-?\d+),(-?\d+)\) for (\d+) ms(?:: (.*))?$"#)
    private static let reGestureEndedAt = regex(#"^ended on \((-?\d+),(-?\d+)\)$"#)

    private static let reSharedHead = regex(#"^\[(forwarded|linked) message from (.+)\]$"#)
    private static let reSharedTime = regex(#"^\d{4}-\d{2}-\d{2} \d{2}:\d{2} UTC$"#)
    private static let reSharedURL = regex(#"^https?://\S+$"#)
    private static let reSharedQuote = regex(#"^>(?: |$)"#)
    private static let reSharedFiles = regex(#"^\(files: (.+)\)$"#)
    private static let reSharedSource = regex(#"^\((?:channel|ts|thread_ts) [^\s,)]+(?:, (?:ts|thread_ts) [^\s,)]+)*\)$"#)
    private static let reSharedAttachment = regex(#"^\[attachment(?: from ([^\]]+))?\](?: (.*))?$"#)
    private static let reMrkdwn = regex(#"<([#@])([A-Z0-9]+)(?:\|([^>]*))?>|<(https?://[^|>\s]+)(?:\|([^>]*))?>"#)
}
