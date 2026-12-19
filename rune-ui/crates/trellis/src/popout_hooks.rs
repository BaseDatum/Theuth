//! Pop-out hooks on `Workspace` allowing the host app to detach any view/panel into a
//! secondary OS window without `trellis` depending on host windowing or domain types.
//! Owned by lane `trellis-tabs`.

use std::sync::Arc;

use crate::model::{PopoutRequest, WorkspaceEvent};
use crate::workspace::Workspace;

/// Optional host callback invoked when a view requests pop-out.
/// Returning `true` indicates the host accepted the pop-out and Trellis should close the view
/// from this workspace (unless `keep_in_source` is requested by the host).
pub type PopoutHook = Arc<dyn Fn(&PopoutRequest) -> bool + Send + Sync>;

/// Request pop-out for `view_id`, invoking `ws.popout_hook` if installed and pushing a
/// [`WorkspaceEvent::PopoutRequested`] onto `ws.pending_events`.
pub fn request_popout(ws: &mut Workspace, view_id: &str) -> Option<PopoutRequest> {
    todo!("trellis-tabs: request_popout")
}
