import Foundation
import Testing
@testable import CompanionCore
@testable import TheuthKit

struct RailPillsModelTests {
    private let now = Date(timeIntervalSince1970: 1_791_500_000)

    private func rail(needs: Int = 0, working: Int = 0) -> Rail {
        Rail(needsYou: [], agents: [], overflow: 0, needsYouCount: needs, workingCount: working)
    }

    private func session(
        _ id: String,
        title: String? = nil,
        project: String? = nil,
        pinned: Bool = false,
        running: Bool = false,
        archived: Bool = false,
        parent: String? = nil,
        desk: String? = nil,
        ageSeconds: TimeInterval = 120,
        finishedAgo: TimeInterval? = nil
    ) -> SessionSummary {
        SessionSummary(
            id: id,
            title: title ?? "Chat \(id)",
            parent: parent,
            project: project,
            desk: desk,
            updatedAt: now.addingTimeInterval(-ageSeconds),
            finishedAt: finishedAgo.map { now.addingTimeInterval(-$0) },
            pinned: pinned,
            running: running,
            archived: archived
        )
    }

    @Test func orderAndEmptyPinnedHidden() {
        let model = RailPills.derive(
            rail: rail(needs: 0, working: 0),
            items: [],
            sessions: [
                session("s1", project: "Theuth", ageSeconds: 300),
            ],
            activity: [],
            projectStyles: [ProjectStyle(name: "Theuth", icon: "Rocket", color: "carnelian")],
            now: now
        )
        #expect(model.items.map(\.kind) == [.broadcast, .inbox, .newChat, .agents, .active, .project("Theuth"), .settings])
        #expect(model.items.map(\.lucideIconName) == ["Megaphone", "Bird", "MessageCircle", "Feather", "Zap", "Rocket", "Settings"])
        #expect(model.topItems.map(\.kind) == [.broadcast, .inbox, .newChat, .agents])
        #expect(model.middleItems.map(\.kind) == [.active, .project("Theuth")])
        #expect(model.bottomItems.map(\.kind) == [.settings])
        #expect(model.item(for: .inbox)?.badge == 0, "badge hidden at 0")
        #expect(model.item(for: .active)?.runningDot == false, "no green dot when nothing runs")
        #expect(model.item(for: .pinned) == nil, "pinned hidden when no pinned chats")
        let proj = model.item(for: .project("Theuth"))
        #expect(proj?.iconName == "Rocket")
        #expect(proj?.colorKey == "carnelian")
    }

    @Test func exactOrderWithPinnedBadgeRunningDotAndProjectsCappedAtThreeByRecency() {
        let sessions = [
            session("s-run", title: "Active build", project: "Beta", running: true, ageSeconds: 180),
            session("s-pin", title: "Roadmap", project: "Alpha", pinned: true, ageSeconds: 60),
            session("s-pin-sub", title: "Pin worker", project: "Alpha", running: true, parent: "s-pin", ageSeconds: 15),
            session("s-gamma", title: "Gamma task", project: "Gamma", ageSeconds: 300),
            session("s-delta", title: "Oldest project", project: "Delta", ageSeconds: 900),
            session("s-arch", title: "Archived only", project: "ArchivedProj", archived: true, ageSeconds: 10),
        ]
        let model = RailPills.derive(
            rail: rail(needs: 3, working: 1),
            items: [],
            sessions: sessions,
            activity: [],
            projectStyles: [
                ProjectStyle(name: "Alpha", icon: "Code", color: "lapis"),
                ProjectStyle(name: "Beta", icon: "Rocket", color: "carnelian"),
            ],
            now: now
        )
        #expect(model.items.map(\.kind) == [
            .broadcast,
            .inbox,
            .newChat,
            .agents,
            .active,
            .pinned,
            .project("Alpha"),
            .project("Beta"),
            .project("Gamma"),
            .settings,
        ])
        #expect(model.items.map(\.lucideIconName) == [
            "Megaphone",
            "Bird",
            "MessageCircle",
            "Feather",
            "Zap",
            "Pin",
            "Code",
            "Rocket",
            "Folder",
            "Settings",
        ])
        #expect(model.item(for: .inbox)?.badge == 3)
        #expect(model.item(for: .active)?.runningDot == true)
        #expect(model.item(for: .pinned)?.runningDot == true, "pinned gets green dot when a pinned chat has a running subagent")
        #expect(model.item(for: .project("Alpha"))?.runningDot == true, "project gets green dot when a chat under it has a running subagent")
        #expect(model.item(for: .project("Gamma"))?.runningDot == false, "quiet project has no green dot")
        #expect(model.item(for: .pinned)?.popover?.rows.map(\.id) == ["s-pin"])
        #expect(model.item(for: .project("Gamma"))?.iconName == nil, "unstyled project falls back to default Folder")
        #expect(model.item(for: .project("Gamma"))?.colorKey == nil, "unstyled project falls back to tertiary colour")
    }

    @Test func activeIncludesRunningNeedsYouAndRecentFinishAndCapsPopoverAtEight() {
        let nowMs = UInt64(now.timeIntervalSince1970 * 1000)
        var sessions: [SessionSummary] = [
            session("s-need", title: "Approval needed", ageSeconds: 30),
            session("s-run", title: "Running job", running: true, ageSeconds: 240),
            session("s-sub", title: "Worker", running: true, parent: "s-run", ageSeconds: 20),
            session("s-recent", title: "Just finished", ageSeconds: 600, finishedAgo: 600),
            session("s-stale", title: "Old finished", ageSeconds: 3600, finishedAgo: 3600),
        ]
        // Add 7 more running sessions so Active exceeds popoverCap (8)
        for i in 1...7 {
            sessions.append(session("s-extra-\(i)", title: "Extra \(i)", running: true, ageSeconds: Double(300 + i * 10)))
        }
        let attention = [
            AttentionItem(id: "ap:1", kind: .approval, title: "Approve deploy", atMs: nowMs - 30_000, session: "s-need"),
        ]
        let model = RailPills.derive(
            rail: rail(needs: 1, working: 8),
            items: attention,
            sessions: sessions,
            activity: [],
            projectStyles: [],
            now: now
        )
        let activePop = model.item(for: .active)?.popover
        #expect(activePop?.totalCount == 10, "s-need + s-run + s-recent + 7 extras; s-stale excluded; subagent not a top-level row")
        #expect(activePop?.rows.count == RailPills.popoverCap, "popover capped at 8 rows")
        #expect(activePop?.rows.first?.id == "s-need")
        #expect(activePop?.rows.first?.status == .needsYou)
        let runRow = activePop?.rows.first { $0.id == "s-run" }
        #expect(runRow?.status == .running)
        #expect(runRow?.runningSubagentCount == 1)
        #expect(runRow?.age == "4m")
    }

    @Test func collapsedSliverLabelIsNeutralAndReportsCounts() {
        let empty = RailPills.derive(rail: .empty, items: [], sessions: [], activity: [], projectStyles: [], now: now)
        #expect(empty.sliverLabel == "Theuth rail, nothing needs you")

        let oneNeed = RailPills.derive(rail: rail(needs: 1, working: 0), items: [], sessions: [], activity: [], projectStyles: [], now: now)
        #expect(oneNeed.sliverLabel == "Theuth rail, 1 needs you")

        let busy = RailPills.derive(
            rail: rail(needs: 3, working: 2),
            items: [],
            sessions: [session("a", running: true), session("b", running: true)],
            activity: [],
            projectStyles: [],
            now: now
        )
        #expect(busy.sliverLabel == "Theuth rail, 3 need you, 2 running")
    }
}
