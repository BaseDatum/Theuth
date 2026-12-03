import Foundation
import TheuthKit

/// Single-capsule companion rail mirroring the main app's collapsed sidebar rail (`Rail.tsx` / `AppSidebar.tsx`).
/// Order: Broadcast · Inbox · New chat · Agents | Active · Pinned (when non-empty) · Projects (≤ 3, by recency) | Settings.
public struct RailPills: Equatable, Sendable {
    public enum ItemKind: Equatable, Hashable, Sendable {
        case broadcast
        case inbox
        case newChat
        case agents
        case active
        case pinned
        case project(String)
        case settings
    }

    public enum Group: Equatable, Sendable {
        case top
        case middle
        case bottom
    }

    public enum RowStatus: Equatable, Sendable {
        case running
        case needsYou
        case idle
        case finished
    }

    public struct SubagentChip: Equatable, Identifiable, Sendable {
        public var id: String
        public var name: String

        public init(id: String, name: String) {
            self.id = id
            self.name = name
        }
    }

    public struct ChatRow: Equatable, Identifiable, Sendable {
        public var id: String
        public var title: String
        public var status: RowStatus
        public var pinned: Bool
        public var project: String?
        public var runningSubagents: [SubagentChip]
        public var runningSubagentCount: Int
        public var updatedAt: Date?
        public var age: String

        public init(
            id: String,
            title: String,
            status: RowStatus,
            pinned: Bool = false,
            project: String? = nil,
            runningSubagents: [SubagentChip] = [],
            runningSubagentCount: Int? = nil,
            updatedAt: Date? = nil,
            age: String = ""
        ) {
            self.id = id
            self.title = title
            self.status = status
            self.pinned = pinned
            self.project = project
            self.runningSubagents = runningSubagents
            self.runningSubagentCount = runningSubagentCount ?? runningSubagents.count
            self.updatedAt = updatedAt
            self.age = age
        }
    }

    public struct PopoverSection: Equatable, Sendable {
        public var kind: ItemKind
        public var title: String
        public var iconName: String?
        public var colorKey: String?
        public var project: String?
        public var rows: [ChatRow]
        public var totalCount: Int
        public var firstSessionId: String?

        public init(
            kind: ItemKind,
            title: String,
            iconName: String? = nil,
            colorKey: String? = nil,
            project: String? = nil,
            rows: [ChatRow],
            totalCount: Int,
            firstSessionId: String? = nil
        ) {
            self.kind = kind
            self.title = title
            self.iconName = iconName
            self.colorKey = colorKey
            self.project = project
            self.rows = rows
            self.totalCount = totalCount
            self.firstSessionId = firstSessionId ?? rows.first?.id
        }
    }

    public struct Item: Equatable, Identifiable, Sendable {
        public var kind: ItemKind
        public var group: Group
        public var label: String
        public var tooltip: String
        /// Inbox accent badge count; 0 means hidden.
        public var badge: Int
        /// Top-right green dot while something under this section runs (matches `Rail.tsx` `SectionDot`).
        public var runningDot: Bool
        /// Project Lucide icon name (from `ProjectStyle.icon`; nil defaults to `Folder`).
        public var iconName: String?
        /// Project mineral colour key (from `ProjectStyle.color`; nil defaults to tertiary).
        public var colorKey: String?
        /// Non-nil for sections that open a hover popover (Active, Pinned, Projects).
        public var popover: PopoverSection?

        /// Canonical Lucide icon name mirroring `AppSidebar.tsx` / `Rail.tsx`.
        public var lucideIconName: String {
            switch kind {
            case .broadcast: return "Megaphone"
            case .inbox: return "Bird"
            case .newChat: return "MessageCircle"
            case .agents: return "Feather"
            case .active: return "Zap"
            case .pinned: return "Pin"
            case .project:
                if let raw = iconName?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty {
                    return raw
                }
                return "Folder"
            case .settings: return "Settings"
            }
        }

        public var id: String {
            switch kind {
            case .broadcast: return "broadcast"
            case .inbox: return "inbox"
            case .newChat: return "newChat"
            case .agents: return "agents"
            case .active: return "active"
            case .pinned: return "pinned"
            case .project(let name): return "project:\(name)"
            case .settings: return "settings"
            }
        }

        public init(
            kind: ItemKind,
            group: Group,
            label: String,
            tooltip: String? = nil,
            badge: Int = 0,
            runningDot: Bool = false,
            iconName: String? = nil,
            colorKey: String? = nil,
            popover: PopoverSection? = nil
        ) {
            self.kind = kind
            self.group = group
            self.label = label
            self.tooltip = tooltip ?? label
            self.badge = badge
            self.runningDot = runningDot
            self.iconName = iconName
            self.colorKey = colorKey
            self.popover = popover
        }
    }

    public var items: [Item]
    public var needsYouCount: Int
    public var runningCount: Int

    public static let width: Double = 46
    public static let cellSize: Double = 32
    public static let cellGap: Double = 2
    public static let maxProjects = 3
    public static let popoverCap = 8
    public static let recentFinishWindow: TimeInterval = 30 * 60

    public init(items: [Item], needsYouCount: Int = 0, runningCount: Int = 0) {
        self.items = items
        self.needsYouCount = needsYouCount
        self.runningCount = runningCount
    }

    public var topItems: [Item] { items.filter { $0.group == .top } }
    public var middleItems: [Item] { items.filter { $0.group == .middle } }
    public var bottomItems: [Item] { items.filter { $0.group == .bottom } }

    public func item(for kind: ItemKind) -> Item? {
        items.first { $0.kind == kind }
    }

    /// Estimated height of the single capsule for window sizing.
    public var capsuleHeight: Double {
        let count = Double(items.count)
        let padding: Double = 16
        let separators: Double = 2 * 9
        return padding + count * Self.cellSize + max(0, count - 1) * Self.cellGap + separators
    }

    /// VoiceOver label for the neutral 4 × 120 collapsed sliver.
    public var sliverLabel: String {
        var parts = ["Theuth rail"]
        parts.append(needsYouCount == 0 ? "nothing needs you" : needsYouCount == 1 ? "1 needs you" : "\(needsYouCount) need you")
        if runningCount > 0 {
            parts.append(runningCount == 1 ? "1 running" : "\(runningCount) running")
        }
        return parts.joined(separator: ", ")
    }

    /// Compact relative age for popover rows ("now", "4m", "2h", "2d").
    public static func compactAge(_ date: Date?, now: Date) -> String {
        guard let date else { return "" }
        let s = max(0, Int(now.timeIntervalSince(date)))
        if s < 60 { return "now" }
        if s < 3600 { return "\(s / 60)m" }
        if s < 86_400 { return "\(s / 3600)h" }
        return "\(s / 86_400)d"
    }

    /// Derive the full single-capsule rail model and every section's hover popover rows.
    public static func derive(
        rail: Rail,
        items attentionItems: [AttentionItem],
        sessions: [SessionSummary],
        activity: [AgentInfo],
        projectStyles: [ProjectStyle],
        now: Date
    ) -> RailPills {
        let needsYouCount = rail.needsYouCount
        let needsYouSessions = Set(attentionItems.filter { $0.kind.needsYou }.compactMap(\.session))
        var finishedAttentionAt: [String: Date] = [:]
        for item in attentionItems where item.kind == .finished {
            if let sid = item.session {
                if let prev = finishedAttentionAt[sid] {
                    if item.waitingSince > prev { finishedAttentionAt[sid] = item.waitingSince }
                } else {
                    finishedAttentionAt[sid] = item.waitingSince
                }
            }
        }

        let activityById = Dictionary(activity.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        var parentById = Dictionary(sessions.compactMap { s in s.parent.map { (s.id, $0) } }, uniquingKeysWith: { a, _ in a })
        for a in activity where !a.parent.isEmpty && parentById[a.id] == nil {
            parentById[a.id] = a.parent
        }

        func rootId(of sessionId: String) -> String {
            var cur = sessionId
            for _ in 0..<16 {
                guard let parent = parentById[cur], !parent.isEmpty else { break }
                cur = parent
            }
            return cur
        }

        // Running subagents grouped by their root session.
        var subagentsByRoot: [String: [SubagentChip]] = [:]
        var seenSubagentIds: Set<String> = []
        for s in sessions where s.parent != nil && !s.archived && s.running {
            let root = rootId(of: s.id)
            let label = (s.name?.isEmpty == false ? s.name : nil)
                ?? (s.title.isEmpty ? String(s.id.prefix(8)) : s.title)
            subagentsByRoot[root, default: []].append(SubagentChip(id: s.id, name: label))
            seenSubagentIds.insert(s.id)
        }
        for a in activity where !a.parent.isEmpty && a.activity.live && a.activity.state == .running && !seenSubagentIds.contains(a.id) {
            let root = rootId(of: a.id)
            let label = a.name.isEmpty ? String(a.id.prefix(8)) : a.name
            subagentsByRoot[root, default: []].append(SubagentChip(id: a.id, name: label))
            seenSubagentIds.insert(a.id)
        }

        let roots = sessions.filter { $0.parent == nil && $0.desk == nil && !$0.archived }

        func rowInfo(for s: SessionSummary) -> (row: ChatRow, isActive: Bool, isRunning: Bool, sortDate: Date) {
            let act = activityById[s.id]
            let subs = subagentsByRoot[s.id] ?? []
            let subCount = max(subs.count, Int(act?.activity.children ?? 0))

            let awaitingOrApproval: Bool
            if let st = act?.activity.state {
                switch st {
                case .approval, .awaiting: awaitingOrApproval = true
                default: awaitingOrApproval = false
                }
            } else {
                awaitingOrApproval = false
            }

            let isNeedsYou = needsYouSessions.contains(s.id) || awaitingOrApproval
            let isRunning = s.running || (act?.activity.live == true && act?.activity.state == .running) || subCount > 0
            let lastFinished = s.finishedAt ?? act?.finishedAt ?? finishedAttentionAt[s.id]
            let recentlyFinished: Bool
            if let lf = lastFinished {
                let delta = now.timeIntervalSince(lf)
                recentlyFinished = delta <= recentFinishWindow && delta >= -60
            } else {
                recentlyFinished = false
            }

            let status: RowStatus
            if isNeedsYou {
                status = .needsYou
            } else if isRunning {
                status = .running
            } else if recentlyFinished {
                status = .finished
            } else if act?.activity.live == true {
                status = .idle
            } else if lastFinished != nil {
                status = .finished
            } else {
                status = .idle
            }

            let trimmedTitle = s.title.trimmingCharacters(in: .whitespacesAndNewlines)
            let title = trimmedTitle.isEmpty ? (s.name ?? "Untitled chat") : trimmedTitle
            let ts = s.updatedAt ?? lastFinished
            let row = ChatRow(
                id: s.id,
                title: title,
                status: status,
                pinned: s.pinned,
                project: s.project,
                runningSubagents: subs,
                runningSubagentCount: subCount,
                updatedAt: ts,
                age: compactAge(ts, now: now)
            )
            return (row, isNeedsYou || isRunning || recentlyFinished, isRunning, ts ?? .distantPast)
        }

        let evaluated = roots.map { ($0, rowInfo(for: $0)) }

        func statusRank(_ st: RowStatus) -> Int {
            switch st {
            case .needsYou: return 0
            case .running: return 1
            case .finished: return 2
            case .idle: return 3
            }
        }

        // Active section
        let activeEntries = evaluated
            .filter { $0.1.isActive }
            .sorted { a, b in
                let ra = statusRank(a.1.row.status), rb = statusRank(b.1.row.status)
                if ra != rb { return ra < rb }
                if a.1.sortDate != b.1.sortDate { return a.1.sortDate > b.1.sortDate }
                return a.0.id < b.0.id
            }
        let activeRows = activeEntries.map(\.1.row)
        let runningSessionCount = max(
            evaluated.filter(\.1.isRunning).count,
            rail.workingCount
        )
        let anyRunning = runningSessionCount > 0 || sessions.contains(where: { !$0.archived && $0.running })

        // Pinned section (hidden when empty)
        let pinnedEntries = evaluated
            .filter { $0.0.pinned }
            .sorted { a, b in
                if a.1.sortDate != b.1.sortDate { return a.1.sortDate > b.1.sortDate }
                return a.0.id < b.0.id
            }
        let pinnedRows = pinnedEntries.map(\.1.row)

        // Projects (non-archived top-level sessions with non-empty project, ordered by most recent activity, max 3)
        var projectBuckets: [String: [(SessionSummary, (row: ChatRow, isActive: Bool, isRunning: Bool, sortDate: Date))]] = [:]
        for entry in evaluated {
            guard let raw = entry.0.project?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else { continue }
            projectBuckets[raw, default: []].append(entry)
        }
        let stylesByName = Dictionary(projectStyles.map { ($0.name, $0) }, uniquingKeysWith: { a, _ in a })
        let stylesByLower = Dictionary(projectStyles.map { ($0.name.lowercased(), $0) }, uniquingKeysWith: { a, _ in a })

        let orderedProjects = projectBuckets.map { name, entries -> (name: String, latest: Date, rows: [ChatRow]) in
            let sorted = entries.sorted { a, b in
                if a.1.sortDate != b.1.sortDate { return a.1.sortDate > b.1.sortDate }
                return a.0.id < b.0.id
            }
            let latest = sorted.first?.1.sortDate ?? .distantPast
            return (name, latest, sorted.map(\.1.row))
        }
        .sorted { a, b in
            if a.latest != b.latest { return a.latest > b.latest }
            return a.name.localizedCaseInsensitiveCompare(b.name) == .orderedAscending
        }
        .prefix(maxProjects)

        func chatCountTip(_ title: String, _ n: Int) -> String {
            n == 0 ? title : "\(title) · \(n) \(n == 1 ? "chat" : "chats")"
        }

        var items: [Item] = [
            Item(kind: .broadcast, group: .top, label: "Broadcast", tooltip: "Broadcast"),
            Item(
                kind: .inbox,
                group: .top,
                label: "Inbox",
                tooltip: needsYouCount > 0 ? "Inbox · \(needsYouCount) need you" : "Inbox",
                badge: needsYouCount
            ),
            Item(kind: .newChat, group: .top, label: "New chat", tooltip: "New chat"),
            Item(kind: .agents, group: .top, label: "Agents", tooltip: "Agents"),
            Item(
                kind: .active,
                group: .middle,
                label: "Active",
                tooltip: chatCountTip("Active", activeRows.count),
                runningDot: anyRunning,
                popover: PopoverSection(
                    kind: .active,
                    title: "Active",
                    rows: Array(activeRows.prefix(popoverCap)),
                    totalCount: activeRows.count,
                    firstSessionId: activeRows.first?.id
                )
            ),
        ]

        if !pinnedRows.isEmpty {
            items.append(
                Item(
                    kind: .pinned,
                    group: .middle,
                    label: "Pinned",
                    tooltip: chatCountTip("Pinned", pinnedRows.count),
                    runningDot: pinnedRows.contains { $0.runningSubagentCount > 0 },
                    popover: PopoverSection(
                        kind: .pinned,
                        title: "Pinned",
                        rows: Array(pinnedRows.prefix(popoverCap)),
                        totalCount: pinnedRows.count,
                        firstSessionId: pinnedRows.first?.id
                    )
                )
            )
        }

        for proj in orderedProjects {
            let style = stylesByName[proj.name] ?? stylesByLower[proj.name.lowercased()]
            items.append(
                Item(
                    kind: .project(proj.name),
                    group: .middle,
                    label: proj.name,
                    tooltip: chatCountTip(proj.name, proj.rows.count),
                    runningDot: proj.rows.contains { $0.runningSubagentCount > 0 },
                    iconName: style?.icon,
                    colorKey: style?.color,
                    popover: PopoverSection(
                        kind: .project(proj.name),
                        title: proj.name,
                        iconName: style?.icon,
                        colorKey: style?.color,
                        project: proj.name,
                        rows: Array(proj.rows.prefix(popoverCap)),
                        totalCount: proj.rows.count,
                        firstSessionId: proj.rows.first?.id
                    )
                )
            )
        }

        items.append(Item(kind: .settings, group: .bottom, label: "Settings", tooltip: "Settings"))

        return RailPills(items: items, needsYouCount: needsYouCount, runningCount: runningSessionCount)
    }
}
