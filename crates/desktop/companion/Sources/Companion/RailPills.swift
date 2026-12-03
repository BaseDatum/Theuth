import AppKit
import Combine
import CompanionCore
import SwiftUI
import TheuthKit

/// 149 W1: shared `HoverSync` (kept for `AgentsPanel.swift`).
enum W1Hover {
    @MainActor static let shared = HoverSync()
}

/// Item frames in the `"rail"` coordinate space: `item.id` → cell rect.
struct RailAnchorKey: PreferenceKey {
    static let defaultValue: [String: CGRect] = [:]
    static func reduce(value: inout [String: CGRect], nextValue: () -> [String: CGRect]) {
        value.merge(nextValue(), uniquingKeysWith: { $1 })
    }
}

/// Single-capsule rail mirroring the main app's collapsed sidebar rail:
/// Broadcast · Inbox · New chat · Agents | Active · Pinned · Projects (≤ 3) | Settings.
struct RailPillsView: View {
    var model: RailPills
    var collapsed: Bool
    var side: String
    var connectionOpen: Bool
    var activeItem: RailPills.ItemKind?
    var onTapItem: (RailPills.ItemKind, CGRect) -> Void
    var onHoverItem: (RailPills.ItemKind?, CGRect) -> Void
    var onSettingsContextMenu: (CGRect) -> Void
    var onAnchors: ([String: CGRect]) -> Void

    @State private var anchors: [String: CGRect] = [:]
    @State private var hoveredKind: RailPills.ItemKind?

    static let capsuleWidth = CGFloat(RailPills.width)
    static let cellSize = CGFloat(RailPills.cellSize)

    var body: some View {
        if collapsed {
            // Neutral single-colour sliver — never tinted with status colours.
            Capsule()
                .fill(Color.tertiary.opacity(0.35))
                .frame(width: RailController.sliver, height: 120)
                .accessibilityLabel(model.sliverLabel)
        } else {
            VStack(spacing: CGFloat(RailPills.cellGap)) {
                ForEach(model.topItems) { item in
                    iconCell(item)
                }
                separator
                ForEach(model.middleItems) { item in
                    iconCell(item)
                }
                separator
                ForEach(model.bottomItems) { item in
                    iconCell(item)
                }
            }
            .padding(.vertical, 8)
            .frame(width: Self.capsuleWidth)
            .background(.regularMaterial, in: Capsule())
            .overlay(Capsule().stroke(Color.separator, lineWidth: 0.5))
            .opacity(connectionOpen ? 1.0 : 0.62)
            .coordinateSpace(name: "rail")
            .onPreferenceChange(RailAnchorKey.self) {
                anchors = $0
                onAnchors($0)
            }
        }
    }

    private var separator: some View {
        Rectangle()
            .fill(Color.separator)
            .frame(width: 22, height: 1)
            .padding(.vertical, 4)
    }

    @ViewBuilder
    private func iconCell(_ item: RailPills.Item) -> some View {
        let highlighted = hoveredKind == item.kind || activeItem == item.kind
        ZStack {
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .fill(highlighted ? Color.primary.opacity(0.11) : Color.clear)
                .frame(width: Self.cellSize, height: Self.cellSize)

            glyph(for: item, highlighted: highlighted)

            if item.kind == .inbox, item.badge > 0 {
                Text(item.badge > 99 ? "99+" : "\(item.badge)")
                    .font(.system(size: 9, weight: .semibold).monospacedDigit())
                    .foregroundColor(.white)
                    .padding(.horizontal, 3.5)
                    .frame(minWidth: 14, minHeight: 14)
                    .background(Capsule().fill(Color.accentColor))
                    .offset(x: 9, y: -9)
                    .allowsHitTesting(false)
            }

            if item.runningDot {
                Circle()
                    .fill(Color.done)
                    .frame(width: 6, height: 6)
                    .overlay(Circle().stroke(Color(nsColor: .windowBackgroundColor).opacity(0.85), lineWidth: 1.5))
                    .offset(x: 7.5, y: -7.5)
                    .allowsHitTesting(false)
            }

            if item.kind == .settings, !connectionOpen {
                Circle()
                    .fill(Color.failed)
                    .frame(width: 5, height: 5)
                    .offset(y: 12)
                    .allowsHitTesting(false)
            }
        }
        .frame(width: Self.cellSize, height: Self.cellSize)
        .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        .onHover { inside in
            let next: RailPills.ItemKind? = inside ? item.kind : (hoveredKind == item.kind ? nil : hoveredKind)
            hoveredKind = next
            onHoverItem(next, anchors[item.id] ?? .zero)
        }
        .onTapGesture {
            onTapItem(item.kind, anchors[item.id] ?? .zero)
        }
        .overlay {
            if item.kind == .settings {
                RightClickOverlay {
                    onSettingsContextMenu(anchors[item.id] ?? .zero)
                }
            }
        }
        .accessibilityElement()
        .accessibilityLabel(item.tooltip)
        .accessibilityAddTraits(.isButton)
        .background(anchor(item.id))
    }

    @ViewBuilder
    private func glyph(for item: RailPills.Item, highlighted: Bool) -> some View {
        switch item.kind {
        case .broadcast:
            LucideGlyph(icon: .megaphone, size: 17)
                .foregroundColor(highlighted ? .primary : .secondary)
        case .inbox:
            LucideGlyph(icon: .bird, size: 17)
                .foregroundColor(highlighted ? .primary : .secondary)
        case .newChat:
            LucideGlyph(icon: .messageCircle, size: 17)
                .foregroundColor(highlighted ? .primary : .secondary)
        case .agents:
            LucideGlyph(icon: .feather, size: 17)
                .foregroundColor(highlighted ? .primary : .secondary)
        case .active:
            LucideGlyph(icon: .zap, size: 17)
                .foregroundColor(highlighted ? .primary : .secondary)
        case .pinned:
            LucideGlyph(icon: .pin, size: 17)
                .foregroundColor(highlighted ? .primary : .secondary)
        case .project:
            LucideGlyph(icon: LucideIcon.projectIcon(for: item.iconName), size: 17)
                .foregroundColor(ProjectColorPalette.color(for: item.colorKey))
        case .settings:
            LucideGlyph(icon: .settings, size: 17)
                .foregroundColor(highlighted ? .primary : .secondary)
        }
    }

    private func anchor(_ key: String) -> some View {
        GeometryReader { g in
            Color.clear.preference(key: RailAnchorKey.self, value: [key: g.frame(in: .named("rail"))])
        }
    }
}

/// Transparent AppKit view that intercepts right-click without stealing left-click or hover from SwiftUI.
private struct RightClickOverlay: NSViewRepresentable {
    var onRightClick: () -> Void

    func makeNSView(context: Context) -> CatcherView {
        let v = CatcherView()
        v.onRightClick = onRightClick
        return v
    }

    func updateNSView(_ nsView: CatcherView, context: Context) {
        nsView.onRightClick = onRightClick
    }

    final class CatcherView: NSView {
        var onRightClick: (() -> Void)?

        override func hitTest(_ point: NSPoint) -> NSView? {
            guard bounds.contains(point) else { return nil }
            let type = NSApp.currentEvent?.type
            if type == .rightMouseDown || type == .rightMouseUp {
                return self
            }
            return nil
        }

        override func rightMouseDown(with event: NSEvent) {
            onRightClick?()
        }
    }
}

// MARK: --probe-rail N

/// Seeded fixture (3 need you · running + pinned + 2 styled projects), three phases — capsule right · neutral sliver · capsule left — then quit.
enum RailProbe {
    @MainActor private static var subs = Set<AnyCancellable>()

    @MainActor
    static func run(seconds: TimeInterval, store: Store, rail: RailController) {
        W1Log.write("probe-rail start seconds=\(seconds) shareable=\(Flags.shareable) pills=\(SettingsModel.shared.value.railPills)")
        seed(store)
        store.onRefetched = { seed(store) }
        store.$connection.removeDuplicates().filter { $0 != .open }.receive(on: RunLoop.main)
            .sink { _ in MainActor.assumeIsolated { seed(store) } }.store(in: &subs)

        func log(_ phase: String) {
            W1Log.write("probe-rail phase=\(phase) frame=\(rail.panel.frame) visible=\(rail.panel.isVisible) key=\(rail.panel.isKeyWindow) ignoresMouse=\(rail.panel.ignoresMouseEvents) active=\(NSApp.isActive) needsYou=\(store.rail.needsYouCount) sessions=\(store.sessions.count) styles=\(store.projectStyles.count)")
        }
        rail.sideOverride = "right"
        rail.probeCollapse(false)
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { log("capsule-right") }
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds / 3) {
            rail.probeCollapse(true)
            log("sliver")
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 2 * seconds / 3) {
            rail.sideOverride = "left"
            rail.probeCollapse(false)
            log("capsule-left")
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) {
            let wins = (CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? [])
                .filter { ($0[kCGWindowOwnerPID as String] as? Int32) == getpid() }
                .compactMap { $0[kCGWindowBounds as String] as? [String: Any] }
                .map { "x=\($0["X"] ?? 0) y=\($0["Y"] ?? 0) w=\($0["Width"] ?? 0) h=\($0["Height"] ?? 0)" }
            W1Log.write("probe-rail windows (CGWindowList): \(wins)")
            W1Log.write("probe-rail done after \(seconds) s — quitting (rail=\(rail.panel.frame) active=\(NSApp.isActive) key=\(NSApp.keyWindow.map { "\($0.className)" } ?? "none"))")
            NSApp.terminate(nil)
        }
    }

    @MainActor
    private static func seed(_ store: Store) {
        let now = Date()
        let nowMs = UInt64(now.timeIntervalSince1970 * 1000)
        let items = [
            AttentionItem(id: "ask:1", kind: .ask, title: "Which spacing?", atMs: nowMs - 120_000, agent: "w1", session: "s1"),
            AttentionItem(id: "approval:2", kind: .approval, title: "Run migrate", atMs: nowMs - 60_000, agent: "w2", session: "s2"),
            AttentionItem(id: "review:3", kind: .review, title: "PR 149", atMs: nowMs - 30_000, agent: "w3", session: "s3"),
        ]
        let activity = [
            AgentInfo(id: "s1", name: "status-dashes rebuild", agent: "omp", model: "sonnet", state: .running,
                      startedAt: now.addingTimeInterval(-300), project: "Theuth",
                      activity: SessionActivity(state: .running, turnStartedAt: now.addingTimeInterval(-240), children: 2, live: true)),
            AgentInfo(id: "s2", name: "Release 0.212", agent: "omp", model: "sonnet", state: .approval(tool: "shell"),
                      startedAt: now.addingTimeInterval(-120), project: "Theuth",
                      activity: SessionActivity(state: .approval(tool: "shell"), live: true)),
        ]
        let sessions = [
            SessionSummary(id: "s1", title: "status-dashes rebuild", project: "Theuth", updatedAt: now.addingTimeInterval(-240), pinned: false, running: true),
            SessionSummary(id: "s1-sub1", title: "dash-hover", name: "dash-hover", parent: "s1", project: "Theuth", updatedAt: now.addingTimeInterval(-60), running: true),
            SessionSummary(id: "s1-sub2", title: "overflow-tests", name: "overflow-tests", parent: "s1", project: "Theuth", updatedAt: now.addingTimeInterval(-40), running: true),
            SessionSummary(id: "s2", title: "Release 0.212 — needs approval", project: "Theuth", updatedAt: now.addingTimeInterval(-30), running: false),
            SessionSummary(id: "s3", title: "theuth roadmap", project: "Theuth", updatedAt: now.addingTimeInterval(-7200), pinned: true, running: false),
            SessionSummary(id: "s4", title: "MikroTik VLAN plan", project: "Home", updatedAt: now.addingTimeInterval(-3600), pinned: true, running: false),
        ]
        let styles = [
            ProjectStyle(name: "Theuth", icon: "Rocket", color: "carnelian"),
            ProjectStyle(name: "Home", icon: "House", color: "faience"),
        ]
        store.w1Seed(items: items, agents: [], activity: activity, sessions: sessions, mesh: nil, status: nil, projectStyles: styles)
    }
}
