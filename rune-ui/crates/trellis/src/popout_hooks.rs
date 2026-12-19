//! Pop-out hooks on `Workspace` allowing the host app to detach any view/panel into a
//! secondary OS window without `trellis` depending on host windowing or domain types.
//! Owned by lane `trellis-tabs`.

use std::sync::Arc;

use crate::document;
use crate::model::{Point, PopoutRequest, Size, WorkspaceEvent};
use crate::workspace::Workspace;

/// Default out-of-bounds tear-off distance (logical points beyond the workspace viewport)
/// at which a dragged tab/panel can be popped out by the host.
pub const DEFAULT_TEAR_OFF_MARGIN: f64 = 24.0;

/// Optional host callback invoked when a view requests pop-out.
/// Returning `true` indicates the host accepted the pop-out and Trellis should close the view
/// from this workspace (unless the host declines by returning `false`).
pub type PopoutHook = Arc<dyn Fn(&PopoutRequest) -> bool + Send + Sync>;

/// Request pop-out for `view_id`, invoking `ws.popout_hook` if installed and pushing a
/// [`WorkspaceEvent::PopoutRequested`] onto `ws.pending_events`.
///
/// If a `popout_hook` is installed and returns `true`, the view is force-closed in this
/// workspace (`ws.close(view_id, true)`). Returns `None` if `view_id` does not exist in
/// `ws.doc.views`.
pub fn request_popout(ws: &mut Workspace, view_id: &str) -> Option<PopoutRequest> {
    let record = ws.doc.views.get(view_id)?;
    let panel_id = document::panel_of_view(&ws.doc, view_id)
        .map(|p| p.id)
        .or_else(|| {
            ws.dragger
                .lifted_panel()
                .filter(|p| p.views.iter().any(|v| v == view_id))
                .map(|p| p.id.clone())
        })
        .unwrap_or_default();

    let req = PopoutRequest {
        view_id: view_id.to_owned(),
        panel_id,
        view_type: record.view_type.clone(),
        params: record.params.clone().unwrap_or_default(),
    };

    ws.pending_events.push(WorkspaceEvent::PopoutRequested(req.clone()));

    if let Some(hook) = ws.popout_hook.clone() {
        if hook(&req) {
            ws.close(view_id, true);
        }
    }

    Some(req)
}

/// Request pop-out for the currently selected view of `panel_id`.
pub fn popout_panel(ws: &mut Workspace, panel_id: &str) -> Option<PopoutRequest> {
    let panel = ws.find_panel(panel_id)?;
    let view_id = if !panel.selected.is_empty() && panel.views.iter().any(|v| v == &panel.selected) {
        panel.selected
    } else {
        panel.views.first()?.clone()
    };
    request_popout(ws, &view_id)
}

/// Returns `true` if `pointer_local` (relative to the workspace root) has been dragged beyond
/// the workspace viewport by more than `margin` points on any edge, indicating tear-off intent.
pub fn should_tear_off(pointer_local: Point, viewport: Size, margin: f64) -> bool {
    if viewport.width <= 0.0 || viewport.height <= 0.0 {
        return false;
    }
    let m = margin.max(0.0);
    pointer_local.x < -m
        || pointer_local.y < -m
        || pointer_local.x > viewport.width + m
        || pointer_local.y > viewport.height + m
}
