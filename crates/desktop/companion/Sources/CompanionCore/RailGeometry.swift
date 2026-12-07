import CoreGraphics
import Foundation

/// Settings › Rail "Collapsed shape": what a collapsed rail looks like. `sliver` is today's 4 × 120 pt strip (default);
/// `dot` is a 12 pt circle. Both are one neutral colour (`RailGeometry.collapsedNeutral`), never a status colour.
public enum RailCollapsedShape: String, CaseIterable, Codable, Sendable {
    case sliver, dot

    public var title: String {
        switch self {
        case .sliver: return "Sliver"
        case .dot: return "Dot"
        }
    }
}

/// Which way a rail popover (or tooltip) opens from the rail.
public enum RailPopoverDirection: Equatable, Sendable {
    /// Docked left: the popover sits to the right of the rail.
    case towardRight
    /// Docked right: the popover sits to the left of the rail.
    case towardLeft
    /// Docked top: the popover hangs below the rail.
    case below
}

/// Settings › Rail "Side": the dock edge. The persisted value is `CompanionSettings.railSide` ("left" | "right" | "top").
public enum RailDock: String, CaseIterable, Codable, Sendable {
    case left, right, top

    /// Anything unknown (including a missing key) is `right`, today's dock.
    public static let `default` = RailDock.right

    public init(side: String) { self = RailDock(rawValue: side) ?? .right }

    public var title: String {
        switch self {
        case .left: return "Left"
        case .right: return "Right"
        case .top: return "Top"
        }
    }

    /// `top` lays the capsule out horizontally (items in the same order, dividers vertical).
    public var isHorizontal: Bool { self == .top }

    public var popoverDirection: RailPopoverDirection {
        switch self {
        case .left: return .towardRight
        case .right: return .towardLeft
        case .top: return .below
        }
    }

}

/// A colour the collapsed rail may be filled with, named by role so CompanionCore (no SwiftUI) can pin it and the
/// app maps it to a `Color` in one place (`RailPills.color(for:)`). The owner's rule: the collapsed rail is ONE
/// neutral colour; there is deliberately no accent or status role to choose.
public struct RailNeutral: Equatable, Sendable {
    public enum Role: Equatable, Sendable {
        /// The system's tertiary label colour (`Color.tertiary`).
        case tertiary
    }
    public var role: Role
    public var opacity: Double

    public init(role: Role, opacity: Double) {
        self.role = role
        self.opacity = opacity
    }
}

/// Pure rail geometry, in AppKit screen coordinates (origin bottom-left, y up). `RailController`,
/// `RailPopoverController` and the agents/attention panels place themselves with these and nothing else.
public enum RailGeometry {
    /// Collapsed sliver: 4 pt thick, 120 pt long.
    public static let sliverThickness: Double = RailCollapse.sliverWidth
    public static let sliverLength: Double = 120
    /// Collapsed dot: a 12 pt circle inside a panel at least `dotHoverSize` square (the hover region).
    public static let dotDiameter: Double = 12
    public static let dotHoverSize: Double = 24
    /// The neutral fill of the collapsed rail: `Color.tertiary` at 0.35, the sliver's historic look.
    public static let collapsedNeutral = RailNeutral(role: .tertiary, opacity: 0.35)

    /// The collapsed fill for a shape. Sliver and dot both ask here and get the same value; nothing else defines it.
    public static func collapsedFill(shape: RailCollapsedShape) -> RailNeutral { collapsedNeutral }

    // MARK: availability (Settings › Rail and the live rail share these)

    /// 130's one-strip escape hatch (`railPills` off) is vertical only, with a sliver: Top and Dot need Separate pills.
    public static func availableDocks(separatePills: Bool) -> [RailDock] {
        separatePills ? RailDock.allCases : RailDock.allCases.filter { $0 != .top }
    }

    public static func availableShapes(separatePills: Bool) -> [RailCollapsedShape] {
        separatePills ? RailCollapsedShape.allCases : [.sliver]
    }

    /// The dock actually used: the stored one when available, else the default dock. Never rewrites the stored value.
    public static func effectiveDock(_ stored: RailDock, separatePills: Bool) -> RailDock {
        availableDocks(separatePills: separatePills).contains(stored) ? stored : .default
    }

    /// The shape actually used: the stored one when available, else a sliver. Never rewrites the stored value.
    public static func effectiveShape(_ stored: RailCollapsedShape, separatePills: Bool) -> RailCollapsedShape {
        availableShapes(separatePills: separatePills).contains(stored) ? stored : .sliver
    }

    /// Shown under the pickers while a choice is unavailable.
    public static let separatePillsCaption = "Top and Dot need Separate pills."
    /// Gap between the menu bar (or the notch) and a top-docked rail.
    public static let topGap: Double = 6
    /// Gap between the rail and a popover / tooltip.
    public static let popoverOffset: Double = 10
    /// Popovers stay this far inside the visible frame.
    public static let screenMargin: Double = 8

    /// The drawn collapsed shape.
    public static func collapsedVisualSize(shape: RailCollapsedShape, dock: RailDock) -> CGSize {
        switch shape {
        case .sliver:
            return dock.isHorizontal
                ? CGSize(width: sliverLength, height: sliverThickness)
                : CGSize(width: sliverThickness, height: sliverLength)
        case .dot:
            return CGSize(width: dotDiameter, height: dotDiameter)
        }
    }

    /// The collapsed panel, which is also the pointer's hover region. A sliver fills its panel (as before);
    /// a dot sits centred in a larger, easier target.
    public static func collapsedPanelSize(shape: RailCollapsedShape, dock: RailDock) -> CGSize {
        let v = collapsedVisualSize(shape: shape, dock: dock)
        switch shape {
        case .sliver: return v
        case .dot: return CGSize(width: max(v.width, dotHoverSize), height: max(v.height, dotHoverSize))
        }
    }

    /// The expanded capsule: `thickness` across, `length` along the dock edge.
    public static func expandedSize(dock: RailDock, thickness: Double, length: Double) -> CGSize {
        dock.isHorizontal ? CGSize(width: length, height: thickness) : CGSize(width: thickness, height: length)
    }

    /// Height reserved at the top of a screen: the menu bar, or the notch's safe-area inset when that is taller.
    /// `visibleFrame` excludes the menu bar (and a top Dock).
    public static func topInset(frame: CGRect, visibleFrame: CGRect, safeAreaTop: Double) -> Double {
        max(0, safeAreaTop, frame.maxY - visibleFrame.maxY)
    }

    /// `railPanelFrame(screen:dock:size:safeTop:)`. Left/right: flush to the edge, vertically centred (as before,
    /// `safeTop` unused). Top: centred horizontally, `topGap` below `safeTop`, so below the menu bar and the notch.
    public static func railPanelFrame(screen: CGRect, dock: RailDock, size: CGSize, safeTop: Double) -> CGRect {
        switch dock {
        case .left:
            return CGRect(x: screen.minX, y: screen.midY - size.height / 2, width: size.width, height: size.height)
        case .right:
            return CGRect(x: screen.maxX - size.width, y: screen.midY - size.height / 2, width: size.width, height: size.height)
        case .top:
            return CGRect(x: screen.midX - size.width / 2, y: screen.maxY - safeTop - topGap - size.height,
                          width: size.width, height: size.height)
        }
    }

    /// A rail popover / tooltip. Left/right: beside the rail, top-aligned with the hovered icon (tooltips centred on
    /// it). Top: below the rail, centred on the hovered icon. Always clamped into `visible`.
    public static func popoverFrame(dock: RailDock, railFrame: CGRect, anchor: CGRect, size: CGSize,
                                    isTooltip: Bool, visible: CGRect) -> CGRect {
        var x: Double
        var y: Double
        switch dock.popoverDirection {
        case .towardRight:
            x = railFrame.maxX + popoverOffset
            y = isTooltip ? anchor.midY - size.height / 2 : anchor.maxY + 6 - size.height
        case .towardLeft:
            x = railFrame.minX - popoverOffset - size.width
            y = isTooltip ? anchor.midY - size.height / 2 : anchor.maxY + 6 - size.height
        case .below:
            x = anchor.midX - size.width / 2
            y = railFrame.minY - popoverOffset - size.height
        }
        x = min(max(visible.minX + screenMargin, x), visible.maxX - size.width - screenMargin)
        y = min(max(visible.minY + screenMargin, y), visible.maxY - size.height - screenMargin)
        return CGRect(x: x, y: y, width: size.width, height: size.height)
    }

    /// The strip between the rail and an open popover in which the pointer still "holds" the rail open.
    public static func holdBridge(dock: RailDock, railFrame rf: CGRect, popover pop: CGRect, anchor: CGRect) -> CGRect {
        switch dock.popoverDirection {
        case .towardLeft, .towardRight:
            let gapMinX = rf.midX < pop.midX ? rf.maxX - 4 : pop.maxX - 4
            let gapMaxX = rf.midX < pop.midX ? pop.minX + 4 : rf.minX + 4
            return CGRect(
                x: min(gapMinX, gapMaxX),
                y: min(pop.minY, anchor.minY) - 10,
                width: max(0, abs(gapMaxX - gapMinX)),
                height: max(pop.maxY, anchor.maxY) - min(pop.minY, anchor.minY) + 20
            )
        case .below:
            let minX = min(pop.minX, anchor.minX) - 10
            let maxX = max(pop.maxX, anchor.maxX) + 10
            let gapMinY = pop.maxY - 4
            let gapMaxY = rf.minY + 4
            return CGRect(x: minX, y: min(gapMinY, gapMaxY), width: maxX - minX, height: abs(gapMaxY - gapMinY))
        }
    }

    /// Where a panel that belongs to the rail (agents list, inbox) opens, before clamping to the visible frame:
    /// beside a left/right rail, vertically centred on `anchor`; below a top rail, centred on it.
    public static func attachedPanelOrigin(dock: RailDock, anchor: CGRect, size: CGSize, gap: Double = 8) -> CGPoint {
        switch dock.popoverDirection {
        case .towardRight: return CGPoint(x: anchor.maxX + gap, y: anchor.midY - size.height / 2)
        case .towardLeft: return CGPoint(x: anchor.minX - gap - size.width, y: anchor.midY - size.height / 2)
        case .below: return CGPoint(x: anchor.midX - size.width / 2, y: anchor.minY - gap - size.height)
        }
    }

    /// Where the Settings-icon context menu's top-left corner goes (`NSMenu.popUp(positioning:at:in:)`).
    public static func contextMenuOrigin(dock: RailDock, anchor: CGRect) -> CGPoint {
        switch dock.popoverDirection {
        case .towardRight: return CGPoint(x: anchor.maxX + 4, y: anchor.maxY)
        case .towardLeft: return CGPoint(x: anchor.minX - 4, y: anchor.maxY)
        case .below: return CGPoint(x: anchor.minX, y: anchor.minY - 4)
        }
    }
}
