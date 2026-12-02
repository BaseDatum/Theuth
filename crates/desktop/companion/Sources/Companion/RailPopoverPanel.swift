import AppKit
import CompanionCore
import SwiftUI
import TheuthKit

/// Hover tooltip + section popover `NSPanel` for the single-capsule rail.
/// Opens inward from the rail edge (left when docked right, right when docked left), clamped to `visibleFrame`.
@MainActor
final class RailPopoverController {
    nonisolated static let popoverWidth: CGFloat = 280
    nonisolated static let popoverMaxHeight: CGFloat = 420
    nonisolated static let sideOffset: CGFloat = 10
    nonisolated static let closeDelay: TimeInterval = 0.15

    enum Mode: Equatable {
        case hidden
        case tooltip(kind: RailPills.ItemKind, text: String)
        case popover(kind: RailPills.ItemKind)
    }

    let panel: NSPanel
    private let store: Store
    private weak var rail: RailController?
    private let container: NSView
    private let backdrop: NSView
    private let hosting: NSHostingView<AnyView>
    private var closeTimer: Timer?
    private var anchorRect: NSRect = .zero
    private(set) var mode: Mode = .hidden

    var onSelectSession: ((String) -> Void)?
    var onNewChatInProject: ((String) -> Void)?
    var onShowAll: ((RailPills.PopoverSection) -> Void)?

    var isInteractiveOpen: Bool {
        if case .popover = mode { return panel.isVisible }
        return false
    }

    init(store: Store, rail: RailController) {
        self.store = store
        self.rail = rail

        panel = NSPanel(
            contentRect: NSRect(x: 0, y: 0, width: Self.popoverWidth, height: 120),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        panel.sharingType = Flags.shareable ? .readOnly : .none
        panel.ignoresMouseEvents = true
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false

        container = NSView(frame: NSRect(x: 0, y: 0, width: Self.popoverWidth, height: 120))
        container.wantsLayer = true
        container.layer?.cornerRadius = Type.cardRadius
        container.layer?.cornerCurve = .continuous
        container.layer?.masksToBounds = true
        container.layer?.borderWidth = 0.5
        container.layer?.borderColor = NSColor.separatorColor.cgColor

        if #available(macOS 26, *) {
            let glass = NSGlassEffectView()
            glass.cornerRadius = Type.cardRadius
            backdrop = glass
        } else {
            let effect = NSVisualEffectView()
            effect.material = .hudWindow
            effect.blendingMode = .behindWindow
            effect.state = .active
            backdrop = effect
        }
        backdrop.frame = container.bounds
        backdrop.autoresizingMask = [.width, .height]

        hosting = NSHostingView(rootView: AnyView(EmptyView()))
        hosting.frame = container.bounds
        hosting.autoresizingMask = [.width, .height]

        container.addSubview(backdrop)
        container.addSubview(hosting)
        panel.contentView = container
    }

    /// True while an interactive popover is open and the pointer is over the popover or crossing the gap from the rail.
    func isHoldingRail(mouse: NSPoint) -> Bool {
        guard isInteractiveOpen, let rail else { return false }
        let pop = panel.frame
        if pop.insetBy(dx: -6, dy: -6).contains(mouse) { return true }
        let rf = rail.panel.frame
        // Span horizontally between rail and popover edges over the popover's vertical range.
        let gapMinX = rf.midX < pop.midX ? rf.maxX - 4 : pop.maxX - 4
        let gapMaxX = rf.midX < pop.midX ? pop.minX + 4 : rf.minX + 4
        let bridge = NSRect(
            x: min(gapMinX, gapMaxX),
            y: min(pop.minY, anchorRect.minY) - 10,
            width: max(0, abs(gapMaxX - gapMinX)),
            height: max(pop.maxY, anchorRect.maxY) - min(pop.minY, anchorRect.minY) + 20
        )
        return bridge.contains(mouse)
    }

    func hoverItem(_ kind: RailPills.ItemKind?, anchor: NSRect) {
        guard !AskFlags.automated else { return }
        guard let kind, let rail, let item = rail.model.item(for: kind) else {
            scheduleClose()
            return
        }
        cancelClose()
        anchorRect = anchor

        if item.popover != nil {
            let wasSame: Bool
            if case .popover(let prev) = mode { wasSame = (prev == kind) } else { wasSame = false }
            mode = .popover(kind: kind)
            rail.activeItem = kind
            if !wasSame {
                store.refreshSessionsAndStyles()
            }
            renderPopover(for: kind)
        } else {
            mode = .tooltip(kind: kind, text: item.tooltip)
            rail.activeItem = kind
            renderTooltip(text: item.tooltip)
        }
    }

    /// Click on a section icon (Active / Pinned / Project) opens/keeps its popover immediately.
    func toggleOrShowPopover(kind: RailPills.ItemKind, anchor: NSRect) {
        guard !AskFlags.automated, let rail else { return }
        cancelClose()
        anchorRect = anchor
        mode = .popover(kind: kind)
        rail.activeItem = kind
        store.refreshSessionsAndStyles()
        renderPopover(for: kind)
    }

    /// Called by `RailController` whenever the underlying `RailPills` model updates while a popover is visible.
    func refreshFromModel() {
        switch mode {
        case .hidden:
            return
        case .tooltip(let kind, _):
            if let item = rail?.model.item(for: kind) {
                mode = .tooltip(kind: kind, text: item.tooltip)
                renderTooltip(text: item.tooltip)
            } else {
                closeNow()
            }
        case .popover(let kind):
            if rail?.model.item(for: kind)?.popover != nil {
                renderPopover(for: kind)
            } else {
                closeNow()
            }
        }
    }

    func cancelClose() {
        closeTimer?.invalidate()
        closeTimer = nil
    }

    func scheduleClose(delay: TimeInterval = RailPopoverController.closeDelay) {
        cancelClose()
        closeTimer = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { [weak self] _ in
            Task { @MainActor in
                guard let self else { return }
                let mouse = NSEvent.mouseLocation
                let inRail = self.rail?.panel.frame.insetBy(dx: -4, dy: -4).contains(mouse) ?? false
                if inRail || self.isHoldingRail(mouse: mouse) {
                    return
                }
                self.closeNow()
            }
        }
    }

    func closeNow() {
        cancelClose()
        guard mode != .hidden else { return }
        mode = .hidden
        panel.orderOut(nil)
        panel.ignoresMouseEvents = true
        rail?.activeItem = nil
        rail?.scheduleCollapse(afterHover: true)
    }

    private func renderTooltip(text: String) {
        setCornerRadius(7)
        hosting.rootView = AnyView(
            Text(text)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundColor(.primary)
                .lineLimit(1)
                .padding(.horizontal, 9)
                .padding(.vertical, 5)
                .fixedSize()
        )
        panel.ignoresMouseEvents = true
        place(isTooltip: true)
        panel.orderFrontRegardless()
    }

    private func renderPopover(for kind: RailPills.ItemKind) {
        guard let section = rail?.model.item(for: kind)?.popover else {
            closeNow()
            return
        }
        setCornerRadius(Type.cardRadius)
        hosting.rootView = AnyView(
            RailPopoverView(
                section: section,
                onSelectSession: { [weak self] sessionId in
                    self?.closeNow()
                    self?.onSelectSession?(sessionId)
                },
                onNewChatInProject: { [weak self] project in
                    self?.closeNow()
                    self?.onNewChatInProject?(project)
                },
                onShowAll: { [weak self] sec in
                    self?.closeNow()
                    self?.onShowAll?(sec)
                },
                onHoverChange: { [weak self] inside in
                    guard let self else { return }
                    if inside {
                        self.cancelClose()
                    } else {
                        self.scheduleClose()
                    }
                },
                onHeightChange: { [weak self] in
                    self?.place(isTooltip: false)
                }
            )
        )
        panel.ignoresMouseEvents = false
        place(isTooltip: false)
        panel.orderFrontRegardless()
    }

    private func setCornerRadius(_ radius: CGFloat) {
        container.layer?.cornerRadius = radius
        if #available(macOS 26, *), let glass = backdrop as? NSGlassEffectView {
            glass.cornerRadius = radius
        }
    }

    private func place(isTooltip: Bool) {
        guard let rail else { return }
        let railFrame = rail.panel.frame
        let anchor = anchorRect == .zero ? railFrame : anchorRect
        let screen = NSScreen.screens.first { $0.frame.contains(NSPoint(x: railFrame.midX, y: railFrame.midY)) }
            ?? NSScreen.screens.first
            ?? NSScreen.main
        guard let screen else { return }

        hosting.layoutSubtreeIfNeeded()
        let fit = hosting.fittingSize
        let size: NSSize
        if isTooltip {
            size = NSSize(width: min(260, max(44, ceil(fit.width))), height: max(24, ceil(fit.height)))
        } else {
            size = NSSize(width: Self.popoverWidth, height: min(Self.popoverMaxHeight, max(64, ceil(fit.height))))
        }

        let x: CGFloat
        if rail.side == "left" {
            x = railFrame.maxX + Self.sideOffset
        } else {
            x = railFrame.minX - Self.sideOffset - size.width
        }

        var y: CGFloat
        if isTooltip {
            y = anchor.midY - size.height / 2
        } else {
            // Top-aligned with the hovered icon + 6 pt offset (matches Rail.tsx alignOffset={-6}).
            y = anchor.maxY + 6 - size.height
        }

        let v = screen.visibleFrame
        let clampedX = min(max(v.minX + 8, x), v.maxX - size.width - 8)
        let clampedY = min(max(v.minY + 8, y), v.maxY - size.height - 8)

        panel.setFrame(NSRect(x: clampedX, y: clampedY, width: size.width, height: size.height), display: true)
        container.frame = NSRect(origin: .zero, size: size)
        hosting.frame = container.bounds
    }
}

// MARK: - SwiftUI Popover View (mirrors Rail.tsx RailPopover)

struct RailPopoverView: View {
    let section: RailPills.PopoverSection
    var onSelectSession: (String) -> Void
    var onNewChatInProject: (String) -> Void
    var onShowAll: (RailPills.PopoverSection) -> Void
    var onHoverChange: (Bool) -> Void
    var onHeightChange: () -> Void

    @State private var expandedSubagents: Set<String> = []
    @State private var hoveredRowId: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider()
            if section.rows.isEmpty {
                Text(section.kind == .active ? "No active chats" : "No chats")
                    .font(Type.meta)
                    .foregroundColor(.tertiary)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 12)
            } else {
                ScrollView(.vertical, showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 1) {
                        ForEach(section.rows) { row in
                            chatRow(row)
                        }
                    }
                    .padding(.horizontal, 5)
                    .padding(.vertical, 5)
                }
                .frame(maxHeight: 310)
            }
            if section.totalCount > 0 {
                Divider()
                Button(action: { onShowAll(section) }) {
                    HStack(spacing: 4) {
                        Text("Show all \(section.totalCount) in theuth →")
                            .font(.system(size: 11.5))
                            .foregroundColor(.secondary)
                        Spacer()
                    }
                    .padding(.horizontal, 11)
                    .padding(.vertical, 7)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .frame(width: RailPopoverController.popoverWidth)
        .onHover { onHoverChange($0) }
    }

    private var header: some View {
        HStack(spacing: 7) {
            headerIcon
            Text(section.title)
                .font(.system(size: 13, weight: .semibold))
                .lineLimit(1)
                .truncationMode(.tail)
            Text("\(section.totalCount)")
                .font(.system(size: 11.5).monospacedDigit())
                .foregroundColor(.tertiary)
            Spacer(minLength: 4)
            if let project = section.project {
                Button(action: { onNewChatInProject(project) }) {
                    LucideGlyph(icon: .plus, size: 14)
                        .foregroundColor(.secondary)
                        .frame(width: 24, height: 24)
                        .background(RoundedRectangle(cornerRadius: 6).fill(Color.primary.opacity(0.06)))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("New chat in \(project)")
                .accessibilityLabel("New chat in \(project)")
            }
        }
        .padding(.horizontal, 11)
        .padding(.vertical, 8)
    }

    @ViewBuilder
    private var headerIcon: some View {
        switch section.kind {
        case .active:
            LucideGlyph(icon: .zap, size: 14).foregroundColor(.secondary)
        case .pinned:
            LucideGlyph(icon: .pin, size: 14).foregroundColor(.secondary)
        case .project:
            LucideGlyph(icon: LucideIcon.projectIcon(for: section.iconName), size: 14)
                .foregroundColor(ProjectColorPalette.color(for: section.colorKey))
        default:
            LucideGlyph(icon: .folder, size: 14).foregroundColor(.secondary)
        }
    }

    @ViewBuilder
    private func chatRow(_ row: RailPills.ChatRow) -> some View {
        let isHovered = hoveredRowId == row.id
        let isExpanded = expandedSubagents.contains(row.id)
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                Button(action: { onSelectSession(row.id) }) {
                    HStack(spacing: 6) {
                        if row.pinned {
                            LucideGlyph(icon: .pin, size: 11)
                                .foregroundColor(.tertiary)
                        }
                        PopoverStatusDot(status: row.status)
                        Text(row.title)
                            .font(.system(size: 12.5))
                            .foregroundColor(.primary)
                            .lineLimit(1)
                            .truncationMode(.tail)
                        Spacer(minLength: 4)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)

                if row.runningSubagentCount > 0 {
                    Button(action: {
                        if isExpanded { expandedSubagents.remove(row.id) } else { expandedSubagents.insert(row.id) }
                        DispatchQueue.main.async { onHeightChange() }
                    }) {
                        HStack(spacing: 2) {
                            LucideGlyph(icon: .gitFork, size: 11)
                            Text("\(row.runningSubagentCount)")
                                .font(.system(size: 10.5, weight: .medium).monospacedDigit())
                            if !row.runningSubagents.isEmpty {
                                LucideGlyph(icon: isExpanded ? .chevronDown : .chevronRight, size: 10)
                            }
                        }
                        .foregroundColor(.done)
                        .padding(.horizontal, 4)
                        .padding(.vertical, 2)
                        .background(RoundedRectangle(cornerRadius: 4).fill(Color.done.opacity(0.12)))
                    }
                    .buttonStyle(.plain)
                    .help("\(row.runningSubagentCount) running subagent\(row.runningSubagentCount == 1 ? "" : "s")")
                }

                if !row.age.isEmpty {
                    Text(row.age)
                        .font(.system(size: 10.5).monospacedDigit())
                        .foregroundColor(.tertiary)
                }
            }
            .padding(.horizontal, 7)
            .padding(.vertical, 5)
            .background(RoundedRectangle(cornerRadius: 6).fill(isHovered ? Color.primary.opacity(0.08) : Color.clear))
            .onHover { inside in
                hoveredRowId = inside ? row.id : (hoveredRowId == row.id ? nil : hoveredRowId)
            }

            if isExpanded, !row.runningSubagents.isEmpty {
                ForEach(row.runningSubagents) { sub in
                    Button(action: { onSelectSession(sub.id) }) {
                        HStack(spacing: 6) {
                            PopoverStatusDot(status: .running)
                            Text(sub.name)
                                .font(.system(size: 11.5))
                                .foregroundColor(.secondary)
                                .lineLimit(1)
                                .truncationMode(.tail)
                            Spacer()
                        }
                        .padding(.leading, 22)
                        .padding(.trailing, 8)
                        .padding(.vertical, 4)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
        }
    }
}

/// Status dot matching Rail.tsx & rail-mirror-mock:
/// running green pulsing / needs-you accent / idle hollow outline / finished muted grey.
struct PopoverStatusDot: View {
    let status: RailPills.RowStatus
    @State private var pulse = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        switch status {
        case .running:
            Circle()
                .fill(Color.done)
                .frame(width: 7, height: 7)
                .opacity(pulse ? 0.35 : 1.0)
                .onAppear {
                    guard !reduceMotion else { return }
                    withAnimation(.easeInOut(duration: 0.9).repeatForever(autoreverses: true)) {
                        pulse = true
                    }
                }
        case .needsYou:
            Circle()
                .fill(Color.accentColor)
                .frame(width: 7, height: 7)
        case .idle:
            Circle()
                .strokeBorder(Color.secondary, lineWidth: 1.5)
                .frame(width: 7, height: 7)
        case .finished:
            Circle()
                .fill(Color.tertiary)
                .frame(width: 7, height: 7)
        }
    }
}
