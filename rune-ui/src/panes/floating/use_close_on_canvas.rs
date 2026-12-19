//! Port of `crates/desktop/ui/src/components/chat/floating/useCloseOnCanvas.ts`:
//! collapses the floating composer dock and dismisses its popovers when the user presses
//! outside onto an underlying canvas (whiteboard, notes, deck).

use crate::app::State;

/// Collapse the floating composer dock and close its session-picker popover on an outside canvas press.
pub fn close_on_canvas_press(s: &mut State) {
    s.ui.close("floating/session-chip");
    if s.panes.floating_dock.open && !s.panes.floating_dock.minimized {
        s.panes.floating_dock.minimized = true;
    }
}
