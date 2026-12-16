import AppKit
import Combine
import CompanionCore
import SwiftUI
import TheuthKit

/// The rail (D4): a never-ordered-out `NSPanel` at the edge of the main display, mouse-transparent except while the
/// pointer is over it, a 4 pt neutral sliver after 8 s of quiet — or always (W6, Settings › Rail presence).
/// Single capsule (`RailPillsView`) mirrors the main app's collapsed sidebar rail.
@MainActor
final class RailController {
    static let width = CGFloat(RailCollapse.width)
    static let sliver = CGFloat(RailCollapse.sliverWidth)
    static let capsuleWidth = CGFloat(RailPills.width)

    let panel: NSPanel
    private(set) var popover: RailPopoverController!
    private let store: Store
    private let hosting: NSHostingView<AnyView>
    private var subs = Set<AnyCancellable>()
    private var quietTimer: Timer?
    private var globalMouseMonitor: Any?
    private var localMouseMonitor: Any?
    private(set) var collapsed = false
    private var hovering = false
    /// Item frames in the hosting view's top-left space (`RailAnchorKey`).
    private var anchors: [String: CGRect] = [:]
    private(set) var model = RailPills(items: [])
    /// Currently hovered or popover-active item in the capsule.
    var activeItem: RailPills.ItemKind? {
        didSet { if activeItem != oldValue { render() } }
    }
    /// `--probe-rail`: pinned by `probeCollapse` so refetches and hover cannot flip the phase under the screenshot.
    private var pinned = false
    var onMark: ((Mark) -> Void)?
    /// A capsule icon was clicked; the item's screen frame anchors what opens.
    var onItem: ((RailPills.ItemKind, NSRect) -> Void)?
    /// Right-click on Settings icon shows the status menu.
    var onSettingsMenu: ((NSRect) -> Void)?
    /// Clicking a chat row inside a rail popover.
    var onSelectSession: ((String) -> Void)? {
        didSet { popover?.onSelectSession = onSelectSession }
    }
    /// Clicking `+` in a project popover header.
    var onNewChatInProject: ((String) -> Void)? {
        didSet { popover?.onNewChatInProject = onNewChatInProject }
    }
    /// Clicking "Show all N in theuth →" in a popover footer.
    var onShowAll: ((RailPills.PopoverSection) -> Void)? {
        didSet { popover?.onShowAll = onShowAll }
    }
    /// `--probe-rail`: used instead of the Settings dock when set.
    var dockOverride: RailDock?

    init(store: Store) {
        self.store = store
        panel = NSPanel(contentRect: NSRect(x: 0, y: 0, width: Self.capsuleWidth, height: 240),
                        styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
        panel.sharingType = Flags.shareable ? .readOnly : .none
        panel.ignoresMouseEvents = true
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = false
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        hosting = NSHostingView(rootView: AnyView(EmptyView()))
        panel.contentView = hosting
        panel.setAccessibilityLabel("Theuth rail")
        popover = RailPopoverController(store: store, rail: self)
        rebuildModel()
        render()

        store.$rail.receive(on: RunLoop.main).sink { [weak self] _ in MainActor.assumeIsolated { self?.stateChanged(railActivity: true) } }.store(in: &subs)
        store.$sessions.receive(on: RunLoop.main).sink { [weak self] _ in MainActor.assumeIsolated { self?.stateChanged(railActivity: false) } }.store(in: &subs)
        store.$activity.receive(on: RunLoop.main).sink { [weak self] _ in MainActor.assumeIsolated { self?.stateChanged(railActivity: false) } }.store(in: &subs)
        store.$projectStyles.receive(on: RunLoop.main).sink { [weak self] _ in MainActor.assumeIsolated { self?.stateChanged(railActivity: false) } }.store(in: &subs)
        store.$connection.removeDuplicates().receive(on: RunLoop.main)
            .sink { [weak self] _ in MainActor.assumeIsolated { self?.render() } }.store(in: &subs)
        // `ignoresMouseEvents` is the hit test: mouse-moved monitors flip it while the pointer is over
        // the rail (no permission needed for mouse events). Hover over the sliver reveals the rail.
        globalMouseMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.mouseMoved, .leftMouseDragged]) { [weak self] _ in
            Task { @MainActor in self?.mouseMoved() }
        }
        localMouseMonitor = NSEvent.addLocalMonitorForEvents(matching: [.mouseMoved, .leftMouseDragged]) { [weak self] event in
            Task { @MainActor in self?.mouseMoved() }
            return event
        }
        SettingsModel.shared.$value.map(\.railPresence).removeDuplicates().dropFirst().receive(on: RunLoop.main)
            .sink { [weak self] _ in MainActor.assumeIsolated { self?.presenceChanged() } }.store(in: &subs)
        SettingsModel.shared.$value.map(\.railPills).removeDuplicates().dropFirst().receive(on: RunLoop.main)
            .sink { [weak self] _ in MainActor.assumeIsolated { self?.render(); self?.layout() } }.store(in: &subs)
        // Dock edge and collapsed shape: apply live (an open popover is anchored to the old place, so it closes).
        SettingsModel.shared.$value.map { [$0.railSide, $0.railCollapsedShape.rawValue] }.removeDuplicates().dropFirst().receive(on: RunLoop.main)
            .sink { [weak self] _ in MainActor.assumeIsolated { self?.popover.closeNow(); self?.render(); self?.layout() } }.store(in: &subs)
        layout()
        scheduleCollapse(afterHover: false) // `alwaysSliver`: a sliver from the first frame
        panel.orderFrontRegardless()
    }

    private var presence: RailPresence { SettingsModel.shared.value.railPresence }
    private var usePills: Bool { SettingsModel.shared.value.railPills }
    /// The dock edge in force: a probe phase's override, else Settings (`top` degrades in the one-strip mode).
    var dock: RailDock { dockOverride ?? Settings.railDock }
    var shape: RailCollapsedShape { Settings.railShape }

    private func rebuildModel() {
        model = RailPills.derive(
            rail: store.rail,
            items: store.items,
            sessions: store.sessions,
            activity: store.activity,
            projectStyles: store.projectStyles,
            now: Date()
        )
    }

    /// The root view for the current mode; `AnyView` so one hosting view carries both.
    private func render() {
        if usePills {
            hosting.rootView = AnyView(RailPillsView(
                model: model,
                collapsed: collapsed,
                dock: dock,
                shape: shape,
                connectionOpen: store.connection == .open,
                activeItem: activeItem,
                onTapItem: { [weak self] kind, r in
                    guard let self else { return }
                    let rect = self.screenRect(r)
                    switch kind {
                    case .active, .pinned, .project:
                        self.popover.toggleOrShowPopover(kind: kind, anchor: rect)
                    default:
                        self.popover.closeNow()
                        self.onItem?(kind, rect)
                    }
                },
                onHoverItem: { [weak self] kind, r in
                    guard let self else { return }
                    self.popover.hoverItem(kind, anchor: self.screenRect(r))
                },
                onSettingsContextMenu: { [weak self] r in
                    guard let self else { return }
                    self.popover.closeNow()
                    self.onSettingsMenu?(self.screenRect(r))
                },
                onAnchors: { [weak self] in self?.anchors = $0 }
            ))
        } else {
            hosting.rootView = AnyView(RailView(store: store, collapsed: collapsed, side: dock.rawValue) { [weak self] m in self?.onMark?(m) })
        }
    }

    private func stateChanged(railActivity: Bool) {
        rebuildModel()
        render()
        popover.refreshFromModel()
        guard !pinned else { return layout() }
        if railActivity {
            if !store.rail.quiet, collapsed, RailCollapse.expandsOnActivity(presence) { setCollapsed(false) }
            scheduleCollapse(afterHover: false)
        }
        layout()
    }

    /// W6: `RailCollapse.collapseDelay` decides; a running quiet timer is left alone (W1: one 8 s window per
    /// quiet spell, not restarted by every refetch) unless the pointer just left.
    func scheduleCollapse(afterHover: Bool) {
        guard !collapsed else { return }
        if popover.isInteractiveOpen || popover.isHoldingRail(mouse: NSEvent.mouseLocation) { return }
        if quietTimer != nil, !afterHover { return }
        quietTimer?.invalidate(); quietTimer = nil
        guard let delay = RailCollapse.collapseDelay(presence, quiet: store.rail.quiet, hovering: hovering, afterHover: afterHover) else { return }
        if delay == 0 { return setCollapsed(true) }
        quietTimer = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { [weak self] _ in
            Task { @MainActor in self?.setCollapsed(true) }
        }
    }

    /// Settings › Rail changed: apply live.
    private func presenceChanged() {
        guard !pinned else { return }
        quietTimer?.invalidate(); quietTimer = nil
        if collapsed, presence == .expanded || (presence == .sliverWhenQuiet && !store.rail.quiet) { setCollapsed(false) }
        scheduleCollapse(afterHover: false)
        layout()
    }

    private func setCollapsed(_ c: Bool) {
        quietTimer?.invalidate()
        quietTimer = nil
        collapsed = c
        if c { popover.closeNow() }
        render()
        layout()
    }

    /// `--probe-rail`: force a phase and keep it there.
    func probeCollapse(_ c: Bool) {
        pinned = true
        setCollapsed(c)
    }

    private func mouseMoved() {
        guard !pinned else { return }
        let mouse = NSEvent.mouseLocation
        let inRail = panel.frame.insetBy(dx: -4, dy: -4).contains(mouse)
        let inPopover = popover.isHoldingRail(mouse: mouse)
        let inside = inRail || inPopover
        panel.ignoresMouseEvents = !inRail
        if inside {
            popover.cancelClose()
        }
        if inside != hovering {
            hovering = inside
            if inside {
                quietTimer?.invalidate(); quietTimer = nil
                if collapsed { setCollapsed(false) }
            } else {
                popover.scheduleClose()
                scheduleCollapse(afterHover: true)
            }
        }
    }

    /// The dock edge of the main display (the one with the menu bar): right by default, or left, or top (centred under the menu bar / notch).
    func layout() {
        guard let screen = NSScreen.screens.first else { return }
        let dock = self.dock
        let size: CGSize
        if collapsed {
            size = RailGeometry.collapsedPanelSize(shape: shape, dock: dock)
        } else {
            let thickness = usePills ? RailPills.width : RailCollapse.width
            let length = usePills ? model.capsuleHeight : 60.0
            let base = RailGeometry.expandedSize(dock: dock, thickness: thickness, length: length)
            let fit = hosting.fittingSize
            size = dock.isHorizontal
                ? CGSize(width: max(base.width, fit.width), height: base.height)
                : CGSize(width: base.width, height: max(base.height, fit.height))
        }
        let safeTop = RailGeometry.topInset(frame: screen.frame, visibleFrame: screen.visibleFrame, safeAreaTop: screen.safeAreaInsets.top)
        let frame = RailGeometry.railPanelFrame(screen: screen.frame, dock: dock, size: size, safeTop: safeTop)
        panel.setFrame(frame, display: true)
        hosting.frame = NSRect(origin: .zero, size: size)
    }

    /// A top-left view-space rect (SwiftUI, `"rail"` space) → screen.
    func screenRect(_ r: CGRect) -> NSRect {
        let f = panel.frame
        if r == .zero { return f }
        return NSRect(x: f.minX + r.minX, y: f.maxY - r.maxY, width: r.width, height: r.height)
    }

    /// Where a mark sits on screen, for anchoring the panel beside it.
    func frame(of mark: Mark) -> NSRect {
        if let r = anchors[mark.id] { return screenRect(r) }
        guard let i = store.rail.marks.firstIndex(where: { $0.id == mark.id }) else { return panel.frame }
        let f = panel.frame
        let y = f.maxY - 10 - 20 - CGFloat(i) * 16
        return NSRect(x: f.minX, y: y, width: f.width, height: 16)
    }

    func frame(ofItem item: RailPills.Item) -> NSRect {
        anchors[item.id].map(screenRect) ?? panel.frame
    }
}

// MARK: SwiftUI

struct RailView: View {
    @ObservedObject var store: Store
    var collapsed: Bool
    var side: String
    var onMark: (Mark) -> Void

    var body: some View {
        if collapsed {
            Capsule().fill(RailPillsView.color(for: RailGeometry.collapsedFill(shape: .sliver)))
                .frame(width: RailController.sliver, height: 120)
                .accessibilityLabel("Theuth rail, quiet")
        } else {
            VStack(spacing: 6) {
                Wordmark()
                if store.rail.needsYouCount > 0 {
                    Text("\(store.rail.needsYouCount)")
                        .font(.caption2.monospaced().weight(.semibold))
                        .foregroundColor(.accentColor)
                        .accessibilityLabel("\(store.rail.needsYouCount) need you")
                }
                ForEach(store.rail.needsYou) { mark in marker(mark) }
                Rectangle().fill(Color.primary.opacity(0.18)).frame(width: 12, height: 1).padding(.vertical, 2)
                ForEach(store.rail.agents) { mark in marker(mark) }
                if store.rail.overflow > 0 {
                    Text("+\(store.rail.overflow)").font(.caption2.monospaced()).foregroundColor(.secondary)
                }
                if store.connection != .open {
                    Circle().fill(Color.failed).frame(width: 4, height: 4).help("engine: \(store.connection)" as String)
                }
            }
            .padding(.vertical, 10)
            .frame(width: RailController.width)
            .background(
                .regularMaterial,
                in: UnevenRoundedRectangle(topLeadingRadius: side == "left" ? 0 : 10, bottomLeadingRadius: side == "left" ? 0 : 10,
                                           bottomTrailingRadius: side == "left" ? 10 : 0, topTrailingRadius: side == "left" ? 10 : 0)
            )
        }
    }

    private func marker(_ mark: Mark) -> some View {
        MarkView(state: mark.state)
            .frame(width: 16, height: 16)
            .contentShape(Rectangle())
            .onTapGesture { onMark(mark) }
            .help(mark.detail)
            .accessibilityElement()
            .accessibilityLabel(mark.detail)
            .accessibilityAddTraits(.isButton)
    }
}

/// The wordmark glyph: the only accent chrome besides the count and the needs-you marks.
struct Wordmark: View {
    var body: some View {
        RoundedRectangle(cornerRadius: 3).fill(Color.accentColor).frame(width: 12, height: 12)
            .overlay(RoundedRectangle(cornerRadius: 1).fill(Color.white).padding(3))
            .accessibilityLabel("theuth")
    }
}

/// One mark (130 §4.1 table): colour and shape both carry the state.
struct MarkView: View {
    var state: MarkState
    @State private var beat = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        switch state {
        case .needsYou(let kind):
            // A filled ring with a notch at the kind's clock position: question 12 · approval 3 · review 6 · other 9.
            Circle().trim(from: 0.06, to: 0.94)
                .stroke(Color.accentColor, style: StrokeStyle(lineWidth: 3, lineCap: .butt))
                .rotationEffect(.degrees(clock(kind)))
                .frame(width: 10, height: 10)
        case .working:
            Circle().fill(Color.secondary).frame(width: 10, height: 10) // running = no colour (Reduce Motion stand-in for ProgressView)
                .opacity(beat ? 0.55 : 1)
                .onAppear {
                    guard !reduceMotion else { return }
                    withAnimation(.easeInOut(duration: 0.38).repeatForever(autoreverses: true)) { beat = true }
                }
        case .idle:
            Circle().strokeBorder(Color.secondary, lineWidth: 1.5).frame(width: 10, height: 10)
        case .finished:
            Circle().fill(Color.done).frame(width: 10, height: 10)
                .overlay(Image(systemName: "checkmark").font(.system(size: 5, weight: .heavy)).foregroundColor(.white)) // native: glyph inside a 10 pt dot
        case .error:
            Circle().fill(Color.failed).frame(width: 10, height: 10)
                .overlay(Rectangle().fill(Color.white).frame(width: 5, height: 1.5))
        case .lapsed:
            Circle().strokeBorder(style: StrokeStyle(lineWidth: 1.5, dash: [2, 1.5])).foregroundColor(.tertiary)
                .frame(width: 10, height: 10)
        }
    }

    private func clock(_ k: AttentionKind) -> Double {
        switch k {
        case .ask, .decision: return -90 // 12
        case .approval: return 0        // 3
        case .review: return 90         // 6
        default: return 180             // 9
        }
    }
}
