import AppKit
import SwiftUI

/// Borderless, floating, non-activating panel anchored bottom-centre of the screen under the mouse
/// (`origin.y = visibleFrame.minY + 60`). Click-through unless typing mode is active; grows upward
/// as transcript or typing content expands.
@MainActor
final class PillPanel: NSPanel {
    static let bottomMargin: CGFloat = 60
    static let minSize = NSSize(width: 228, height: 76)

    /// Only true while typing mode is active; passive HUD never takes key focus.
    var allowsKey = false
    /// Screen locked when the pill appears (the screen under the mouse) so resizes stay anchored there.
    var targetScreen: NSScreen?

    override var canBecomeKey: Bool { allowsKey }
    override var canBecomeMain: Bool { false }

    init(rootView: PillView) {
        let hosting = NSHostingView(rootView: rootView)
        super.init(
            contentRect: NSRect(origin: .zero, size: Self.minSize),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )

        isOpaque = false
        backgroundColor = .clear
        hasShadow = false
        level = .popUpMenu
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        sharingType = Flags.shareable ? .readOnly : .none
        isMovableByWindowBackground = false
        hidesOnDeactivate = false
        isReleasedWhenClosed = false
        ignoresMouseEvents = true

        contentView = hosting
        hosting.translatesAutoresizingMaskIntoConstraints = false
        if let cv = contentView {
            NSLayoutConstraint.activate([
                hosting.leadingAnchor.constraint(equalTo: cv.leadingAnchor),
                hosting.trailingAnchor.constraint(equalTo: cv.trailingAnchor),
                hosting.topAnchor.constraint(equalTo: cv.topAnchor),
                hosting.bottomAnchor.constraint(equalTo: cv.bottomAnchor),
            ])
        }
    }

    static func screenUnderMouse() -> NSScreen? {
        let mouse = NSEvent.mouseLocation
        return NSScreen.screens.first { $0.frame.contains(mouse) } ?? NSScreen.main ?? NSScreen.screens.first
    }

    /// Compute the bottom-centre frame for `size` on `screen` (growing upward from `visibleFrame.minY + 60`).
    static func centeredFrame(for size: NSSize, on screen: NSScreen?) -> NSRect {
        let w = max(size.width, minSize.width)
        let h = max(size.height, minSize.height)
        guard let screen else { return NSRect(x: 0, y: bottomMargin, width: w, height: h) }
        let v = screen.visibleFrame
        let x = min(max(v.minX + 8, v.midX - w / 2), v.maxX - w - 8)
        let y = v.minY + bottomMargin
        return NSRect(x: x, y: y, width: w, height: h)
    }

    /// Re-measure the SwiftUI view and re-centre horizontally while keeping `origin.y = visibleFrame.minY + 60`.
    func resizeAndCenter() {
        guard let hosting = contentView else { return }
        hosting.layoutSubtreeIfNeeded()
        let fit = hosting.fittingSize
        let size = NSSize(width: max(Self.minSize.width, fit.width), height: max(Self.minSize.height, fit.height))
        let screen = targetScreen ?? Self.screenUnderMouse()
        let rect = Self.centeredFrame(for: size, on: screen)
        super.setFrame(rect, display: true)
    }

    /// Re-centre horizontally and pin `origin.y = visibleFrame.minY + 60` whenever SwiftUI adjusts frame size.
    override func setFrame(_ frameRect: NSRect, display displayFlag: Bool) {
        let screen = targetScreen ?? Self.screenUnderMouse()
        let adjusted = Self.centeredFrame(for: frameRect.size, on: screen)
        super.setFrame(adjusted, display: displayFlag)
    }
}
