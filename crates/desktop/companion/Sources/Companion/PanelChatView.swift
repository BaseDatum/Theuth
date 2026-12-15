import AppKit
import CompanionCore
import SwiftUI
import TheuthKit

/// Modes supported by the companion's top-of-screen panel (`PanelController`).
enum PanelMode: Equatable {
    case inbox
    case chat(sessionId: String)
    case newChat(project: String?)
    case broadcast
}

// MARK: - Top-Panel Chat View

struct PanelChatView: View {
    let sessionId: String
    @ObservedObject var store: Store
    @ObservedObject var w1: CardState

    @State private var entries: [HistoryEntry] = []
    @State private var loadedRunning = false
    @State private var loading = true
    @State private var sending = false
    @State private var sendError: String?
    @State private var recentSendUntil: Date = .distantPast

    private static let fetchLimit: UInt32 = 60
    private static let maxShownRows = 12

    private var session: SessionSummary? {
        store.sessions.first { $0.id == sessionId }
    }

    private var sessionActivity: AgentInfo? {
        store.activity.first { $0.id == sessionId }
    }

    private var title: String {
        let t = session?.title.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !t.isEmpty { return t }
        if let n = session?.name, !n.isEmpty { return n }
        if let a = sessionActivity?.name, !a.isEmpty { return a }
        return "Chat \(String(sessionId.prefix(8)))"
    }

    private var project: String? {
        let p = session?.project ?? sessionActivity?.project
        guard let trimmed = p?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else { return nil }
        return trimmed
    }

    private var projectStyle: ProjectStyle? {
        store.projectStyle(for: project)
    }

    private var runningSubagents: [RailPills.SubagentChip] {
        var out: [RailPills.SubagentChip] = []
        var seen: Set<String> = []
        for s in store.sessions where s.parent == sessionId && !s.archived && s.running {
            let name = (s.name?.isEmpty == false ? s.name : nil) ?? (s.title.isEmpty ? String(s.id.prefix(8)) : s.title)
            out.append(RailPills.SubagentChip(id: s.id, name: name))
            seen.insert(s.id)
        }
        for a in store.activity where a.parent == sessionId && a.activity.live && a.activity.state == .running && !seen.contains(a.id) {
            out.append(RailPills.SubagentChip(id: a.id, name: a.name.isEmpty ? String(a.id.prefix(8)) : a.name))
        }
        return out
    }

    private var status: RailPills.RowStatus {
        let needsYou = store.items.contains { $0.kind.needsYou && $0.session == sessionId }
        if needsYou { return .needsYou }
        if loadedRunning || session?.running == true || !runningSubagents.isEmpty { return .running }
        if sessionActivity?.activity.live == true {
            switch sessionActivity?.activity.state {
            case .running: return .running
            case .approval, .awaiting: return .needsYou
            default: return .idle
            }
        }
        if session?.finishedAt != nil || sessionActivity?.finishedAt != nil { return .finished }
        return .idle
    }

    private var statusMetaLine: String {
        let stateWord: String
        switch status {
        case .running: stateWord = "running"
        case .needsYou: stateWord = "needs you"
        case .finished: stateWord = "finished"
        case .idle: stateWord = "idle"
        }
        let age = RailPills.compactAge(session?.updatedAt ?? session?.finishedAt ?? sessionActivity?.finishedAt, now: store.now)
        var parts = [stateWord]
        if !age.isEmpty { parts.append(age) }
        if let project { parts.append(project) }
        return parts.joined(separator: " · ")
    }

    private var displayedRows: [CompanionCore.TranscriptRow] {
        let filtered = TranscriptFilter.rows(from: entries, showNudges: false)
        return Array(filtered.suffix(Self.maxShownRows))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider()
            transcriptBody
            if !runningSubagents.isEmpty {
                subagentChips
            }
            Divider()
            TopPanelComposerRow(
                placeholder: "Reply to \(title)…",
                targetKey: "chat:\(sessionId)",
                showPoint: true,
                autoFocus: true,
                sending: sending,
                errorText: sendError,
                w1: w1,
                voice: w1.voice,
                onSubmit: sendReply
            )
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
        }
        .frame(width: PanelController.wideWidth)
        .task(id: sessionId) {
            entries = []
            loadedRunning = false
            recentSendUntil = .distantPast
            loading = true
            await reload()
            loading = false
            var idleTicks = 0
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(2))
                guard !Task.isCancelled else { break }
                let fast = sending || status == .running || Date() < recentSendUntil
                if fast {
                    idleTicks = 0
                    await reload()
                } else {
                    idleTicks += 1
                    if idleTicks >= 5 { // 10 s while idle; 2 s while running or right after sending
                        idleTicks = 0
                        await reload()
                    }
                }
            }
        }
    }

    private var header: some View {
        HStack(spacing: 8) {
            if project != nil {
                LucideGlyph(icon: LucideIcon.projectIcon(for: projectStyle?.icon), size: 15)
                    .foregroundColor(ProjectColorPalette.color(for: projectStyle?.color))
            } else {
                LucideGlyph(icon: .messageSquare, size: 15)
                    .foregroundColor(.secondary)
            }

            PopoverStatusDot(status: status)

            VStack(alignment: .leading, spacing: 1) {
                Text(title)
                    .font(.system(size: 13, weight: .semibold))
                    .lineLimit(1)
                    .truncationMode(.tail)
                Text(statusMetaLine)
                    .font(.system(size: 11))
                    .foregroundColor(.tertiary)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            Button(action: openInTheuth) {
                HStack(spacing: 4) {
                    LucideGlyph(icon: .externalLink, size: 12)
                    Text("Open in theuth")
                        .font(.system(size: 11, weight: .semibold))
                    Text("⌘O")
                        .font(.system(size: 10, weight: .medium))
                        .opacity(0.75)
                }
                .foregroundColor(.white)
                .padding(.horizontal, 9)
                .padding(.vertical, 5)
                .background(RoundedRectangle(cornerRadius: 7, style: .continuous).fill(Color.accentColor))
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("Open this chat in theuth (⌘O)")

            Button(action: { store.onCloseRequest?() }) {
                LucideGlyph(icon: .x, size: 14)
                    .foregroundColor(.secondary)
                    .frame(width: 24, height: 24)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("Close (⎋)")
            .accessibilityLabel("Close")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
    }

    @ViewBuilder
    private var transcriptBody: some View {
        let shown = displayedRows
        if loading && shown.isEmpty {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("Loading messages…")
                    .font(Type.meta)
                    .foregroundColor(.secondary)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 14)
            .padding(.vertical, 16)
        } else if shown.isEmpty {
            Text("No messages yet.")
                .font(Type.meta)
                .foregroundColor(.tertiary)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 14)
                .padding(.vertical, 16)
        } else {
            ScrollViewReader { proxy in
                ScrollView(.vertical, showsIndicators: true) {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(Array(shown.enumerated()), id: \.offset) { idx, row in
                            rowView(row, isLast: idx == shown.count - 1)
                                .id(idx)
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                }
                .frame(maxHeight: 280)
                .onChange(of: shown.count) { _, newCount in
                    if newCount > 0 { proxy.scrollTo(newCount - 1, anchor: .bottom) }
                }
                .onAppear {
                    if !shown.isEmpty { proxy.scrollTo(shown.count - 1, anchor: .bottom) }
                }
            }
        }
    }

    @ViewBuilder
    private func rowView(_ row: CompanionCore.TranscriptRow, isLast: Bool) -> some View {
        switch row {
        case .user(let text, let chips, let caption):
            HStack {
                Spacer(minLength: 48)
                VStack(alignment: .trailing, spacing: 4) {
                    if !chips.isEmpty {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 4) {
                                ForEach(Array(chips.enumerated()), id: \.offset) { _, chip in
                                    transcriptChipView(chip)
                                }
                            }
                        }
                        .fixedSize(horizontal: false, vertical: true)
                    }
                    if let caption, !caption.isEmpty {
                        Text(caption)
                            .font(.system(size: 10.5))
                            .foregroundColor(.tertiary)
                    }
                    if !text.isEmpty {
                        Text(text)
                            .font(.system(size: 12.5))
                            .foregroundColor(.primary)
                            .textSelection(.enabled)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.primary.opacity(0.08)))
                    }
                }
            }
        case .assistant(let text):
            AnswerBody(
                text: text,
                finished: !(status == .running && isLast),
                onOpen: openInTheuth
            )
            .frame(maxWidth: .infinity, alignment: .leading)
        case .tool(_, let summary, let isError):
            Text(summary)
                .font(Type.mono)
                .foregroundColor(isError == true ? .failed : .secondary)
                .lineLimit(1)
                .truncationMode(.tail)
                .frame(maxWidth: .infinity, alignment: .leading)
        case .card(let kind, let title, let subtitle, let body):
            transcriptCardView(kind: kind, title: title, subtitle: subtitle, body: body)
        case .info(let title, let detail):
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Rectangle().fill(Color.primary.opacity(0.1)).frame(height: 1)
                    Text(title)
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundColor(.tertiary)
                        .lineLimit(1)
                    Rectangle().fill(Color.primary.opacity(0.1)).frame(height: 1)
                }
                if let detail, !detail.isEmpty {
                    Text(detail)
                        .font(.system(size: 11))
                        .foregroundColor(.tertiary)
                        .lineLimit(2)
                        .truncationMode(.tail)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.vertical, 2)
        case .error(let text):
            Text(text)
                .font(Type.meta)
                .foregroundColor(.failed)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func transcriptChipView(_ chip: TranscriptChip) -> some View {
        HStack(spacing: 4) {
            Image(systemName: Self.chipSymbol(for: chip.kind))
                .font(.system(size: 9.5))
                .foregroundColor(.secondary)
            Text(chip.label)
                .font(Type.caps)
                .foregroundColor(.secondary)
                .lineLimit(1)
            if let detail = chip.detail, !detail.isEmpty {
                Text("· \(detail)")
                    .font(.system(size: 10))
                    .foregroundColor(.tertiary)
                    .lineLimit(1)
            }
        }
        .padding(.horizontal, 7)
        .padding(.vertical, 2.5)
        .background(Capsule().fill(Color.primary.opacity(0.06)))
        .overlay(Capsule().stroke(Color.primary.opacity(0.1), lineWidth: 0.75))
    }

    private func transcriptCardView(kind: TranscriptCardKind, title: String, subtitle: String?, body: String?) -> some View {
        let isAnomaly = kind == .anomaly
        return VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 5) {
                Image(systemName: Self.cardSymbol(for: kind))
                    .font(.system(size: 10.5))
                    .foregroundColor(isAnomaly ? .red : .secondary)
                Text(title)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundColor(.primary)
                    .lineLimit(2)
                    .truncationMode(.tail)
            }
            if let subtitle, !subtitle.isEmpty {
                Text(subtitle)
                    .font(.system(size: 10.5))
                    .foregroundColor(.tertiary)
                    .lineLimit(2)
                    .truncationMode(.tail)
            }
            if let body, !body.isEmpty {
                Text(body)
                    .font(.system(size: 11.5))
                    .foregroundColor(.secondary)
                    .lineLimit(isAnomaly ? nil : 4)
                    .truncationMode(.tail)
                    .textSelection(.enabled)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 9)
        .padding(.vertical, 6)
        .background(RoundedRectangle(cornerRadius: 8, style: .continuous).fill(isAnomaly ? Color.red.opacity(0.06) : Color.primary.opacity(0.045)))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).stroke(isAnomaly ? Color.red.opacity(0.32) : Color.primary.opacity(0.08), lineWidth: 1))
    }

    private static func chipSymbol(for kind: TranscriptChip.Kind) -> String {
        switch kind {
        case .skill: return "sparkles"
        case .attachment: return "paperclip"
        case .screen: return "macwindow"
        case .image: return "photo"
        case .document: return "doc.text"
        case .channel: return "bubble.left"
        }
    }

    private static func cardSymbol(for kind: TranscriptCardKind) -> String {
        switch kind {
        case .peer, .contactMessage: return "arrow.down.left.circle"
        case .contactInbox: return "tray"
        case .subagent: return "arrow.triangle.branch"
        case .job, .jobIdle: return "terminal"
        case .schedule: return "calendar"
        case .reminder: return "bell"
        case .desk: return "desktopcomputer"
        case .wake: return "bolt"
        case .anomaly: return "exclamationmark.triangle"
        case .advisory: return "exclamationmark.triangle"
        case .engineNotice: return "info.circle"
        case .resume, .engineRestart: return "arrow.clockwise"
        case .childLost: return "exclamationmark.circle"
        case .childState: return "hourglass"
        case .autoresearch: return "flask"
        case .cellResult: return "play.rectangle"
        case .moved: return "arrow.left.arrow.right"
        case .file: return "doc"
        case .vision: return "eye"
        case .parentView: return "text.alignleft"
        case .meeting: return "person.2"
        case .broadcast: return "megaphone"
        case .appInput: return "app.badge"
        case .boardAsk: return "quote.bubble"
        case .sharedMessage: return "arrowshape.turn.up.right"
        }
    }

    private var subagentChips: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(runningSubagents) { sub in
                    Button(action: {
                        w1.replyText = ""
                        w1.attached = nil
                        w1.mode = .chat(sessionId: sub.id)
                    }) {
                        HStack(spacing: 4) {
                            LucideGlyph(icon: .gitFork, size: 11)
                            Text("\(sub.name) · running")
                                .font(.system(size: 10.5, weight: .medium))
                                .lineLimit(1)
                        }
                        .foregroundColor(.done)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 3)
                        .background(RoundedRectangle(cornerRadius: 6).fill(Color.done.opacity(0.14)))
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 12)
            .padding(.bottom, 8)
        }
    }

    private func openInTheuth() {
        store.onOpenURL?(DeepLink.session(sessionId))
    }

    private func reload() async {
        guard let loaded = await store.loadTranscript(sessionId, limit: Self.fetchLimit) else { return }
        if entries != loaded.history || loadedRunning != loaded.running {
            entries = loaded.history
            loadedRunning = loaded.running
            w1.onContentSizeChanged?()
        }
    }

    private func sendReply() {
        let trimmed = w1.replyText.trimmingCharacters(in: .whitespacesAndNewlines)
        let attached = w1.attached
        let files = attached?.files ?? []
        let screenLines = (attached?.lines ?? []).map { "[screen] \($0)" }
        let body = ((trimmed.isEmpty ? [] : [trimmed]) + screenLines).joined(separator: "\n")
        guard !body.isEmpty, !sending else { return }

        sending = true
        sendError = nil
        w1.replyText = ""
        w1.attached = nil

        Task {
            let res = await store.sendChatInput(session: sessionId, text: body, files: files)
            sending = false
            switch res {
            case .success:
                recentSendUntil = Date().addingTimeInterval(15)
                await reload()
            case .failure(let err):
                sendError = err.localizedDescription
                w1.replyText = trimmed
                w1.attached = attached
            }
            w1.onContentSizeChanged?()
        }
    }

    static func toolSummary(_ entry: HistoryEntry) -> String {
        TranscriptFilter.toolSummary(name: entry.name, args: entry.args)
    }
}

// MARK: - Top-Panel New Chat View

struct PanelNewChatView: View {
    let initialProject: String?
    @ObservedObject var store: Store
    @ObservedObject var w1: CardState

    @State private var selectedProject: String?
    @State private var sending = false
    @State private var sendError: String?

    init(initialProject: String?, store: Store, w1: CardState) {
        self.initialProject = initialProject
        self.store = store
        self.w1 = w1
        self._selectedProject = State(initialValue: initialProject)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider()
            TopPanelComposerRow(
                placeholder: selectedProject.map { "New chat in \($0)…" } ?? "Ask anything…",
                targetKey: "new-chat",
                showPoint: true,
                autoFocus: true,
                sending: sending,
                errorText: sendError,
                w1: w1,
                voice: w1.voice,
                onSubmit: sendNewChat
            )
            .padding(.horizontal, 12)
            .padding(.vertical, 10)
            HStack {
                Text("Once sent this switches to the live chat view · ⎋ close")
                    .font(Type.caps)
                    .foregroundColor(.tertiary)
                Spacer()
            }
            .padding(.horizontal, 12)
            .padding(.bottom, 8)
        }
        .frame(width: PanelController.wideWidth)
        .onChange(of: initialProject) { _, next in
            selectedProject = next
        }
    }

    private var header: some View {
        HStack(spacing: 8) {
            LucideGlyph(icon: .messageCircle, size: 15)
                .foregroundColor(.secondary)
            Text("New chat")
                .font(.system(size: 13, weight: .semibold))
            Spacer(minLength: 4)
            Menu {
                Button("No project") { selectedProject = nil }
                if !store.knownProjects.isEmpty {
                    Divider()
                    ForEach(store.knownProjects, id: \.self) { proj in
                        Button(proj) { selectedProject = proj }
                    }
                }
            } label: {
                HStack(spacing: 5) {
                    if let p = selectedProject {
                        let style = store.projectStyle(for: p)
                        LucideGlyph(icon: LucideIcon.projectIcon(for: style?.icon), size: 12)
                            .foregroundColor(ProjectColorPalette.color(for: style?.color))
                        Text(p).font(.system(size: 11.5, weight: .medium))
                    } else {
                        LucideGlyph(icon: .folder, size: 12).foregroundColor(.tertiary)
                        Text("No project").font(.system(size: 11.5)).foregroundColor(.secondary)
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(RoundedRectangle(cornerRadius: 6).fill(Color.primary.opacity(0.06)))
            }
            .menuStyle(.borderlessButton)
            .fixedSize()

            Button(action: { store.onCloseRequest?() }) {
                LucideGlyph(icon: .x, size: 14)
                    .foregroundColor(.secondary)
                    .frame(width: 24, height: 24)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("Close (⎋)")
            .accessibilityLabel("Close")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
    }

    private func sendNewChat() {
        let trimmed = w1.replyText.trimmingCharacters(in: .whitespacesAndNewlines)
        let attached = w1.attached
        let files = attached?.files ?? []
        let screenLines = (attached?.lines ?? []).map { "[screen] \($0)" }
        let body = ((trimmed.isEmpty ? [] : [trimmed]) + screenLines).joined(separator: "\n")
        guard !body.isEmpty, !sending else { return }

        sending = true
        sendError = nil
        w1.replyText = ""
        w1.attached = nil

        Task {
            let res = await store.createChatAndSend(project: selectedProject, text: body, files: files)
            sending = false
            switch res {
            case .success(let newSessionId):
                w1.mode = .chat(sessionId: newSessionId)
            case .failure(let err):
                sendError = err.localizedDescription
                w1.replyText = trimmed
                w1.attached = attached
            }
            w1.onContentSizeChanged?()
        }
    }
}

// MARK: - Top-Panel Broadcast View

struct PanelBroadcastView: View {
    @ObservedObject var store: Store
    @ObservedObject var w1: CardState

    enum TargetChoice: String, CaseIterable, Identifiable {
        case running = "Running chats"
        case roots = "All top-level chats"
        var id: String { rawValue }
        var wire: BroadcastTargets {
            switch self {
            case .running: .running
            case .roots: .roots
            }
        }
    }

    @State private var target: TargetChoice = .running
    @State private var sending = false
    @State private var receiptMessage: String?
    @State private var sendError: String?

    private var estimatedRecipients: Int {
        let roots = store.sessions.filter { $0.parent == nil && $0.desk == nil && !$0.archived }
        switch target {
        case .running:
            return roots.filter { s in
                s.running || store.activity.contains { $0.id == s.id && $0.activity.live && $0.activity.state == .running }
            }.count
        case .roots:
            return roots.count
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider()
            if let receiptMessage {
                HStack(spacing: 8) {
                    Circle().fill(Color.done).frame(width: 8, height: 8)
                    Text(receiptMessage)
                        .font(.system(size: 13, weight: .medium))
                        .foregroundColor(.primary)
                    Spacer()
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 16)
            } else {
                TopPanelComposerRow(
                    placeholder: "Message \(target.rawValue.lowercased())…",
                    targetKey: "broadcast",
                    showPoint: false,
                    autoFocus: true,
                    sending: sending,
                    errorText: sendError,
                    w1: w1,
                    voice: w1.voice,
                    onSubmit: sendBroadcast
                )
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                HStack {
                    Text("\(estimatedRecipients) \(estimatedRecipients == 1 ? "chat" : "chats") matched · ⎋ close")
                        .font(Type.caps)
                        .foregroundColor(.tertiary)
                    Spacer()
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 8)
            }
        }
        .frame(width: PanelController.wideWidth)
    }

    private var header: some View {
        HStack(spacing: 8) {
            LucideGlyph(icon: .megaphone, size: 15)
                .foregroundColor(.secondary)
            Text("Broadcast")
                .font(.system(size: 13, weight: .semibold))
            Spacer(minLength: 4)
            Menu {
                ForEach(TargetChoice.allCases) { choice in
                    Button(choice.rawValue) { target = choice }
                }
            } label: {
                Text(target.rawValue)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundColor(.secondary)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .background(RoundedRectangle(cornerRadius: 6).fill(Color.primary.opacity(0.06)))
            }
            .menuStyle(.borderlessButton)
            .fixedSize()

            Button(action: { store.onCloseRequest?() }) {
                LucideGlyph(icon: .x, size: 14)
                    .foregroundColor(.secondary)
                    .frame(width: 24, height: 24)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("Close (⎋)")
            .accessibilityLabel("Close")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
    }

    private func sendBroadcast() {
        let trimmed = w1.replyText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !sending else { return }

        sending = true
        sendError = nil
        w1.replyText = ""

        Task {
            let res = await store.sendBroadcast(targets: target.wire, text: trimmed)
            sending = false
            switch res {
            case .success(let receipt):
                let n = receipt.sentCount
                receiptMessage = "\(n) sent"
                w1.onContentSizeChanged?()
                try? await Task.sleep(for: .milliseconds(1100))
                if w1.mode == .broadcast {
                    store.onCloseRequest?()
                }
            case .failure(let err):
                sendError = err.localizedDescription
                w1.replyText = trimmed
                w1.onContentSizeChanged?()
            }
        }
    }
}

// MARK: - Shared Composer Row (Point P · TextField · Talk V · Send ⏎)

struct TopPanelComposerRow: View {
    let placeholder: String
    let targetKey: String
    let showPoint: Bool
    let autoFocus: Bool
    let sending: Bool
    let errorText: String?
    @ObservedObject var w1: CardState
    @ObservedObject var voice: HoldToTalk
    let onSubmit: () -> Void

    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 6) {
                if showPoint {
                    ReplyButton(symbol: "scope", key: "P", hint: "Point at the screen and attach it") {
                        w1.onPoint?()
                    }
                }
                HStack(spacing: 6) {
                    TextField(placeholder, text: $w1.replyText)
                        .textFieldStyle(.plain)
                        .font(Type.body)
                        .focused($focused)
                        .disabled(sending)
                        .onSubmit(onSubmit)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
                .background(RoundedRectangle(cornerRadius: Type.optionRadius).fill(Color.primary.opacity(0.06)))
                .overlay(RoundedRectangle(cornerRadius: Type.optionRadius).stroke(focused ? Color.accentColor : Color.separator, lineWidth: 1))

                HStack(spacing: 3) {
                    Image(systemName: "mic.fill").font(Type.meta)
                        .foregroundColor(voice.recording ? .accentColor : .primary)
                    KeyCap("V")
                }
                .frame(minWidth: 40, minHeight: 28)
                .background(RoundedRectangle(cornerRadius: Type.optionRadius).fill(Color.primary.opacity(0.06)))
                .contentShape(Rectangle())
                .gesture(
                    DragGesture(minimumDistance: 0)
                        .onChanged { _ in
                            voice.press(target: targetKey, label: placeholder.replacingOccurrences(of: "…", with: ""))
                        }
                        .onEnded { _ in voice.release() }
                )
                .accessibilityLabel("Hold to talk")

                if sending {
                    ProgressView().controlSize(.small).frame(width: 28, height: 28)
                } else {
                    ReplyButton(symbol: "arrow.up", key: "⏎", hint: "Send", action: onSubmit)
                }
            }
            if let a = w1.attached {
                HStack(spacing: 6) {
                    ChipView(text: "screen attached · \(a.files.count)", color: .done)
                    Button(action: { w1.attached = nil }) {
                        LucideGlyph(icon: .x, size: 11).foregroundColor(.tertiary)
                    }
                    .buttonStyle(.plain)
                    .help("Remove attachment")
                }
            }
            if let s = voice.status {
                Text(s).font(Type.caps).foregroundColor(voice.recording ? .accentColor : .tertiary)
            }
            if let errorText {
                Text(errorText)
                    .font(Type.caps)
                    .foregroundColor(.failed)
                    .lineLimit(2)
            }
        }
        .onAppear {
            if autoFocus {
                DispatchQueue.main.async { focused = true }
            }
        }
    }
}
