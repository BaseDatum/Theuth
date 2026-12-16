import CoreGraphics
import Foundation
import Testing
@testable import CompanionCore

/// Rail Dot collapsed shape + Top dock (th#23). Tests marked "unchanged" pin today's left/right/sliver output with
/// literal numbers: they pass before and after the feature and fail if the default path ever drifts.
struct RailGeometryTests {
    /// A 14" MacBook-like display: 1512 × 982, menu bar 38 pt (so `visibleFrame` stops at 944).
    private let screen = CGRect(x: 0, y: 0, width: 1512, height: 982)
    private let visible = CGRect(x: 0, y: 0, width: 1512, height: 944)

    // MARK: defaults (both off)

    @Test func defaultsAreSliverAndNotTop() {
        let s = CompanionSettings()
        #expect(s.railCollapsedShape == .sliver)
        #expect(s.railSide == "right")
        #expect(s.railDock == .right)
        #expect(s.railDock != .top)
        #expect(RailDock.default == .right)
        #expect(!RailDock.right.isHorizontal && !RailDock.left.isHorizontal && RailDock.top.isHorizontal)
    }

    @Test func unknownSideReadsAsRight() {
        #expect(RailDock(side: "bottom") == .right)
        #expect(RailDock(side: "") == .right)
        #expect(RailDock(side: "left") == .left)
        #expect(RailDock(side: "top") == .top)
    }

    @Test func oneStripModeNeverDocksAtTop() {
        #expect(RailGeometry.effectiveDock(.top, separatePills: false) == .right)
        #expect(RailGeometry.effectiveDock(.top, separatePills: true) == .top)
        #expect(RailGeometry.effectiveDock(.left, separatePills: false) == .left)
    }

    // MARK: Top / Dot availability (Settings window and live rail share it)

    @Test func withoutSeparatePillsTopAndDotAreUnavailable() {
        #expect(RailGeometry.availableDocks(separatePills: false) == [.left, .right])
        #expect(RailGeometry.availableShapes(separatePills: false) == [.sliver])
        #expect(RailGeometry.separatePillsCaption == "Top and Dot need Separate pills.")
    }

    @Test func withSeparatePillsEverythingIsAvailableAndEffectiveEqualsStored() {
        #expect(Set(RailGeometry.availableDocks(separatePills: true)) == Set(RailDock.allCases))
        #expect(RailGeometry.availableShapes(separatePills: true) == RailCollapsedShape.allCases)
        for dock in RailDock.allCases { #expect(RailGeometry.effectiveDock(dock, separatePills: true) == dock) }
        for shape in RailCollapsedShape.allCases { #expect(RailGeometry.effectiveShape(shape, separatePills: true) == shape) }
    }

    @Test func storedTopAndDotShowAsRightAndSliverWithoutPillsAndAreKeptForWhenPillsReturn() {
        var s = CompanionSettings()
        s.railSide = "top"
        s.railCollapsedShape = .dot
        s.railPills = false
        #expect(s.effectiveRailDock == .right && s.effectiveRailShape == .sliver)
        #expect(s.railSide == "top" && s.railCollapsedShape == .dot, "reading the effective values never rewrites the stored ones")
        s.railPills = true
        #expect(s.effectiveRailDock == .top && s.effectiveRailShape == .dot)
        // Left and sliver are available either way.
        s.railSide = "left"
        s.railCollapsedShape = .sliver
        s.railPills = false
        #expect(s.effectiveRailDock == .left && s.effectiveRailShape == .sliver)
    }

    // MARK: collapsed fill (one neutral colour, one source)

    @Test func sliverAndDotAskForTheSameFillFromTheOneSource() {
        let fills = RailCollapsedShape.allCases.map { RailGeometry.collapsedFill(shape: $0) }
        #expect(fills.count == 2 && fills[0] == fills[1])
        #expect(fills[0] == RailGeometry.collapsedNeutral)
    }

    @Test func collapsedFillIsTheTertiaryNeutralAtThirtyFivePercent() {
        for shape in RailCollapsedShape.allCases {
            #expect(RailGeometry.collapsedFill(shape: shape) == RailNeutral(role: .tertiary, opacity: 0.35), "\(shape)")
        }
    }

    /// Source guard (same idea as TranscriptFilterTests reading injected.ts): the app target can't be imported here, so
    /// read RailPills.swift and fail if the collapsed fill is defined anywhere but the one mapping function.
    @Test func railPillsHasNoSecondFillPath() throws {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // CompanionCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // companion
            .appendingPathComponent("Sources/Companion/RailPills.swift")
        let source = try String(contentsOf: url, encoding: .utf8)

        // No 0.35 literal anywhere in the file: the opacity comes from `RailGeometry.collapsedNeutral`.
        #expect(!source.contains("0.35"), "an opacity literal for the collapsed fill must live in CompanionCore only")
        #expect(!source.contains(".opacity(0.35)"))

        // The collapsed-shape view and the mapping function: no accent, no direct Color/opacity.
        let start = try #require(source.range(of: "static func color(for neutral: RailNeutral)"))
        let end = try #require(source.range(of: "/// A hairline across the capsule's axis"))
        let region = String(source[start.lowerBound..<end.lowerBound])
        #expect(!region.contains("accentColor"), "the collapsed rail is one neutral colour; no accent")
        #expect(!region.contains("Color.accentColor"))
        // The mapping function is the only place a Color is built, and it uses the descriptor's opacity.
        #expect(region.components(separatedBy: "Color.").count - 1 == 1, "exactly one Color is built in the collapsed region")
        #expect(region.contains("Color.tertiary.opacity(neutral.opacity)"))
        // Both shapes fill with the single `fill` constant that comes through the mapping function.
        #expect(region.contains("Self.color(for: RailGeometry.collapsedFill(shape: shape))"))
        #expect(region.components(separatedBy: ".fill(").count - 1 == 2)
        #expect(region.components(separatedBy: ".fill(fill)").count - 1 == 2, "sliver and dot both use `fill`")
    }

    /// Twin source guard for the one-strip mode's collapsed sliver in `RailPanel.swift` (Separate pills off):
    /// it must route through the same `RailPillsView.color(for: RailGeometry.collapsedFill(shape: .sliver))` path.
    @Test func railPanelSliverHasNoSecondFillPath() throws {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // CompanionCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // companion
            .appendingPathComponent("Sources/Companion/RailPanel.swift")
        let source = try String(contentsOf: url, encoding: .utf8)

        // No 0.35 literal anywhere in the file: the opacity comes from `RailGeometry.collapsedNeutral`.
        #expect(!source.contains("0.35"), "an opacity literal for the collapsed fill must live in CompanionCore only")
        #expect(!source.contains(".opacity(0.35)"))

        let viewStart = try #require(source.range(of: "struct RailView: View"))
        let collapsedStart = try #require(source.range(of: "if collapsed {", range: viewStart.upperBound..<source.endIndex))
        let collapsedEnd = try #require(source.range(of: "} else {", range: collapsedStart.upperBound..<source.endIndex))
        let region = String(source[collapsedStart.lowerBound..<collapsedEnd.lowerBound])

        #expect(!region.contains("accentColor"), "the collapsed sliver is one neutral colour; no accent")
        #expect(!region.contains("Color."), "RailView's collapsed sliver must not construct its own Color")
        #expect(region.components(separatedBy: ".fill(").count - 1 == 1, "exactly one fill in RailView's collapsed sliver")
        #expect(region.contains(".fill(RailPillsView.color(for: RailGeometry.collapsedFill(shape: .sliver)))"),
                "one-strip sliver must route its fill through RailPillsView.color(for: RailGeometry.collapsedFill(shape: .sliver))")
    }

    // MARK: left / right / sliver — unchanged

    @Test func defaultFramesAreUnchanged() {
        // The pre-feature formula: x = left ? minX : maxX - w, y = midY - h / 2, first screen's full frame.
        let sliver = CGSize(width: 4, height: 120)
        let capsule = CGSize(width: 46, height: 300)
        let right = RailGeometry.railPanelFrame(screen: screen, dock: .right, size: sliver, safeTop: 0)
        #expect(right == CGRect(x: 1508, y: 431, width: 4, height: 120))
        let left = RailGeometry.railPanelFrame(screen: screen, dock: .left, size: sliver, safeTop: 0)
        #expect(left == CGRect(x: 0, y: 431, width: 4, height: 120))
        let rightCapsule = RailGeometry.railPanelFrame(screen: screen, dock: .right, size: capsule, safeTop: 0)
        #expect(rightCapsule == CGRect(x: 1466, y: 341, width: 46, height: 300))
        let leftCapsule = RailGeometry.railPanelFrame(screen: screen, dock: .left, size: capsule, safeTop: 0)
        #expect(leftCapsule == CGRect(x: 0, y: 341, width: 46, height: 300))
        // A notch inset is irrelevant to the side docks.
        #expect(RailGeometry.railPanelFrame(screen: screen, dock: .right, size: capsule, safeTop: 38) == rightCapsule)
        #expect(RailGeometry.railPanelFrame(screen: screen, dock: .left, size: sliver, safeTop: 38) == left)
    }

    @Test func defaultSizesAreUnchanged() {
        #expect(RailGeometry.collapsedPanelSize(shape: .sliver, dock: .right) == CGSize(width: 4, height: 120))
        #expect(RailGeometry.collapsedPanelSize(shape: .sliver, dock: .left) == CGSize(width: 4, height: 120))
        #expect(RailGeometry.collapsedVisualSize(shape: .sliver, dock: .right) == CGSize(width: 4, height: 120))
        #expect(RailGeometry.expandedSize(dock: .right, thickness: 46, length: 300) == CGSize(width: 46, height: 300))
        #expect(RailGeometry.expandedSize(dock: .left, thickness: 26, length: 60) == CGSize(width: 26, height: 60))
        #expect(RailCollapse.width(collapsed: true) == 4 && RailCollapse.width(collapsed: false) == 26)
    }

    @Test func sidePopoversAreUnchanged() {
        let rail = CGRect(x: 1466, y: 341, width: 46, height: 300)
        let anchor = CGRect(x: 1473, y: 560, width: 32, height: 32) // an icon
        let size = CGSize(width: 280, height: 200)
        // Docked right: opens to the left of the rail, top-aligned with the icon + 6.
        let r = RailGeometry.popoverFrame(dock: .right, railFrame: rail, anchor: anchor, size: size, isTooltip: false, visible: visible)
        #expect(r == CGRect(x: 1466 - 10 - 280, y: 592 + 6 - 200, width: 280, height: 200))
        // Tooltips are centred on the icon.
        let t = RailGeometry.popoverFrame(dock: .right, railFrame: rail, anchor: anchor, size: CGSize(width: 100, height: 24), isTooltip: true, visible: visible)
        #expect(t == CGRect(x: 1466 - 10 - 100, y: 576 - 12, width: 100, height: 24))
        // Docked left: opens to the right.
        let leftRail = CGRect(x: 0, y: 341, width: 46, height: 300)
        let l = RailGeometry.popoverFrame(dock: .left, railFrame: leftRail, anchor: CGRect(x: 7, y: 560, width: 32, height: 32), size: size, isTooltip: false, visible: visible)
        #expect(l == CGRect(x: 56, y: 398, width: 280, height: 200))
        // Clamped into the visible frame with an 8 pt margin.
        let high = RailGeometry.popoverFrame(dock: .right, railFrame: rail, anchor: CGRect(x: 1473, y: 930, width: 32, height: 32), size: size, isTooltip: false, visible: visible)
        let ceiling: CGFloat = 944 - 8
        #expect(high.maxY == ceiling)
        #expect(RailDock.left.popoverDirection == .towardRight && RailDock.right.popoverDirection == .towardLeft)
    }

    @Test func sideHoldBridgeIsUnchanged() {
        let rail = CGRect(x: 1466, y: 341, width: 46, height: 300)
        let pop = CGRect(x: 1176, y: 398, width: 280, height: 200)
        let anchor = CGRect(x: 1473, y: 560, width: 32, height: 32)
        // Between the popover's right edge (-4) and the rail's left edge (+4), over the popover's range ±10.
        #expect(RailGeometry.holdBridge(dock: .right, railFrame: rail, popover: pop, anchor: anchor)
                == CGRect(x: 1452, y: 388, width: 18, height: 220))
    }

    @Test func sideAttachedPanelsAndMenuAreUnchanged() {
        let item = CGRect(x: 1473, y: 560, width: 32, height: 32)
        let size = CGSize(width: 340, height: 400)
        #expect(RailGeometry.attachedPanelOrigin(dock: .right, anchor: item, size: size) == CGPoint(x: 1473 - 8 - 340, y: 576 - 200))
        #expect(RailGeometry.attachedPanelOrigin(dock: .left, anchor: item, size: size) == CGPoint(x: 1505 + 8, y: 576 - 200))
        #expect(RailGeometry.contextMenuOrigin(dock: .right, anchor: item) == CGPoint(x: 1469, y: 592))
        #expect(RailGeometry.contextMenuOrigin(dock: .left, anchor: item) == CGPoint(x: 1509, y: 592))
    }

    // MARK: dot

    @Test func dotIsTwelvePointsInAtLeastA24PointHoverRegion() {
        for dock in RailDock.allCases {
            let visual = RailGeometry.collapsedVisualSize(shape: .dot, dock: dock)
            let hover = RailGeometry.collapsedPanelSize(shape: .dot, dock: dock)
            #expect(visual == CGSize(width: 12, height: 12), "\(dock)")
            #expect(hover.width >= 24 && hover.height >= 24, "\(dock)")
            #expect(hover.width >= visual.width && hover.height >= visual.height)
        }
    }

    @Test func sliverFillsItsPanelAndIsOneNeutralShapeLikeTheDot() {
        for dock in RailDock.allCases {
            #expect(RailGeometry.collapsedPanelSize(shape: .sliver, dock: dock) == RailGeometry.collapsedVisualSize(shape: .sliver, dock: dock))
        }
        #expect(RailCollapsedShape.allCases == [.sliver, .dot])
        #expect(RailCollapsedShape.sliver.title == "Sliver" && RailCollapsedShape.dot.title == "Dot")
    }

    @Test func dotStaysUnderThePointerWhenItExpands() {
        // Hover expands the dot into the capsule: the capsule contains the dot's centre, so the pointer is still over the rail.
        let capsule = CGSize(width: 46, height: 300)
        for dock in [RailDock.left, .right] {
            let dot = RailGeometry.railPanelFrame(screen: screen, dock: dock, size: RailGeometry.collapsedPanelSize(shape: .dot, dock: dock), safeTop: 0)
            let full = RailGeometry.railPanelFrame(screen: screen, dock: dock, size: capsule, safeTop: 0)
            #expect(full.contains(CGPoint(x: dot.midX, y: dot.midY)), "\(dock)")
        }
        let dot = RailGeometry.railPanelFrame(screen: screen, dock: .top, size: RailGeometry.collapsedPanelSize(shape: .dot, dock: .top), safeTop: 38)
        let full = RailGeometry.railPanelFrame(screen: screen, dock: .top, size: CGSize(width: 300, height: 46), safeTop: 38)
        #expect(full.contains(CGPoint(x: dot.midX, y: dot.midY)))
        #expect(dot.maxY == full.maxY, "same top edge: the dot grows downward")
    }

    // MARK: top dock

    @Test func topDockIsHorizontalAndCentredUnderTheMenuBar() {
        let size = RailGeometry.expandedSize(dock: .top, thickness: 46, length: 300)
        #expect(size == CGSize(width: 300, height: 46), "same items, laid out along x")
        let inset = RailGeometry.topInset(frame: screen, visibleFrame: visible, safeAreaTop: 0)
        #expect(inset == 38, "the menu bar")
        let f = RailGeometry.railPanelFrame(screen: screen, dock: .top, size: size, safeTop: inset)
        #expect(f.midX == screen.midX)
        let top: CGFloat = 982 - 38 - CGFloat(RailGeometry.topGap)
        #expect(f.maxY == top)
        #expect(f.maxY <= visible.maxY, "never inside the menu bar")
        #expect(f.size == size)
        // Centred on a screen that is not at the origin too.
        let second = CGRect(x: 1512, y: -200, width: 1920, height: 1080)
        #expect(RailGeometry.railPanelFrame(screen: second, dock: .top, size: size, safeTop: 24).midX == second.midX)
    }

    @Test func topDockSitsBelowTheNotch() {
        // Notched display with the menu bar auto-hidden: visibleFrame reaches the top, but the notch's safe-area inset
        // (32 here) is still reserved.
        let full = CGRect(x: 0, y: 0, width: 1512, height: 982)
        let inset = RailGeometry.topInset(frame: full, visibleFrame: full, safeAreaTop: 32)
        #expect(inset == 32)
        let size = CGSize(width: 300, height: 46)
        let f = RailGeometry.railPanelFrame(screen: full, dock: .top, size: size, safeTop: inset)
        #expect(f.maxY <= full.maxY - 32, "below the notch island")
        // Menu bar taller than the notch inset: the menu bar wins; neither is ever overlapped.
        #expect(RailGeometry.topInset(frame: screen, visibleFrame: visible, safeAreaTop: 32) == 38)
        #expect(RailGeometry.topInset(frame: screen, visibleFrame: visible, safeAreaTop: 44) == 44)
        // A display without a notch or menu bar reserves nothing.
        #expect(RailGeometry.topInset(frame: full, visibleFrame: full, safeAreaTop: 0) == 0)
        // The collapsed shapes hang from the same line.
        for shape in RailCollapsedShape.allCases {
            let c = RailGeometry.railPanelFrame(screen: full, dock: .top, size: RailGeometry.collapsedPanelSize(shape: shape, dock: .top), safeTop: 32)
            #expect(c.maxY == f.maxY && c.midX == full.midX, "\(shape)")
        }
    }

    @Test func topSliverIsHorizontalAndTopDotIsACircleUnderTheMenuBar() {
        #expect(RailGeometry.collapsedPanelSize(shape: .sliver, dock: .top) == CGSize(width: 120, height: 4))
        let dot = RailGeometry.railPanelFrame(screen: screen, dock: .top, size: RailGeometry.collapsedPanelSize(shape: .dot, dock: .top), safeTop: 38)
        #expect(dot.midX == screen.midX)
        let top: CGFloat = 982 - 38 - CGFloat(RailGeometry.topGap)
        #expect(dot.maxY == top)
        #expect(RailGeometry.collapsedVisualSize(shape: .dot, dock: .top) == CGSize(width: 12, height: 12))
    }

    @Test func topPopoversOpenBelowTheRail() {
        #expect(RailDock.top.popoverDirection == .below)
        let rail = CGRect(x: 606, y: 892, width: 300, height: 46)
        let anchor = CGRect(x: 700, y: 899, width: 32, height: 32)
        let size = CGSize(width: 280, height: 200)
        for isTooltip in [false, true] {
            let f = RailGeometry.popoverFrame(dock: .top, railFrame: rail, anchor: anchor, size: size, isTooltip: isTooltip, visible: visible)
            let below: CGFloat = rail.minY - CGFloat(RailGeometry.popoverOffset)
            #expect(f.maxY == below, "below the rail")
            #expect(f.midX == anchor.midX, "centred on the hovered icon")
        }
        // Clamped sideways at the screen edge.
        let edge = RailGeometry.popoverFrame(dock: .top, railFrame: rail, anchor: CGRect(x: 0, y: 899, width: 32, height: 32), size: size, isTooltip: false, visible: visible)
        #expect(edge.minX == 8)
    }

    @Test func topHoldBridgeSpansTheVerticalGap() {
        let rail = CGRect(x: 606, y: 892, width: 300, height: 46)
        let anchor = CGRect(x: 700, y: 899, width: 32, height: 32)
        let pop = CGRect(x: 592, y: 682, width: 280, height: 200)
        let bridge = RailGeometry.holdBridge(dock: .top, railFrame: rail, popover: pop, anchor: anchor)
        #expect(bridge.contains(CGPoint(x: 700, y: 887)), "in the gap between the rail's bottom and the popover's top")
        #expect(bridge.minY == pop.maxY - 4 && bridge.maxY == rail.minY + 4)
        #expect(!bridge.contains(CGPoint(x: 700, y: 600)))
    }

    @Test func topAttachedPanelsAndMenuOpenDownward() {
        let item = CGRect(x: 700, y: 899, width: 32, height: 32)
        let size = CGSize(width: 340, height: 400)
        let origin = RailGeometry.attachedPanelOrigin(dock: .top, anchor: item, size: size)
        #expect(origin == CGPoint(x: 716 - 170, y: 899 - 8 - 400))
        #expect(RailGeometry.contextMenuOrigin(dock: .top, anchor: item) == CGPoint(x: 700, y: 895))
    }

    // MARK: collapse rule (the dot reuses it)

    @Test func collapseRuleIsShapeIndependent() {
        // `collapseDelay` takes no shape: sliver and dot collapse in the same states after the same delays.
        #expect(RailCollapse.hoverLinger == 1, "the dot collapses 1 s after the pointer leaves, like the sliver")
        #expect(RailCollapse.quietDelay == 8)
        #expect(RailCollapse.collapseDelay(.alwaysSliver, quiet: true, hovering: false, afterHover: true) == 1)
        #expect(RailCollapse.collapseDelay(.alwaysSliver, quiet: false, hovering: false, afterHover: false) == 0)
        #expect(RailCollapse.collapseDelay(.alwaysSliver, quiet: false, hovering: true, afterHover: false) == nil)
        #expect(RailCollapse.collapseDelay(.sliverWhenQuiet, quiet: true, hovering: false, afterHover: false) == 8)
        #expect(RailCollapse.collapseDelay(.sliverWhenQuiet, quiet: false, hovering: false, afterHover: false) == nil)
        #expect(RailCollapse.collapseDelay(.expanded, quiet: true, hovering: false, afterHover: true) == nil)
        #expect(RailCollapse.expandsOnActivity(.sliverWhenQuiet) && !RailCollapse.expandsOnActivity(.alwaysSliver))
    }
}
