//! Port of `crates/desktop/ui/src/components/chat/web-native-frame.ts`:
//! bounds synchronization, occlusion detection, and visibility gating for native embedded
//! web views hosted inside Trellis panes via [`crate::web::web_view`].

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use trellis::Rect;

use crate::app::State;
use crate::panes::lib_panes;

/// Number of animation frames to keep following a layout/scroll transition before going idle.
pub const FOLLOW_FRAMES: u32 = 30;
/// Idle debounce window (ms) after a resize or pane split settles.
pub const FOLLOW_IDLE_MS: u64 = 250;

/// Stable [`crate::web::WebSpec::key`] for a browser / `show_web` pane (`web:<id>`).
pub fn web_slot_key(web_id: &str) -> String {
    format!("web:{web_id}")
}

/// Last synchronized native frame bounds for each `web_id`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SyncedNativeFrame {
    pub bounds: Rect,
    pub visible: bool,
}

fn synced_frames() -> &'static Mutex<HashMap<String, SyncedNativeFrame>> {
    static FRAMES: OnceLock<Mutex<HashMap<String, SyncedNativeFrame>>> = OnceLock::new();
    FRAMES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns `true` when two layout rectangles agree within sub-pixel tolerance (0.5 pt).
pub fn same_rect(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() < 0.5
        && (a.y - b.y).abs() < 0.5
        && (a.w - b.w).abs() < 0.5
        && (a.h - b.h).abs() < 0.5
}

/// True when any modal overlay, popover, dialog, sheet, or sidebar drag is currently occluding
/// the main pane surface and embedded native webviews should park behind a quiet placeholder
/// so they never cover Rune overlays (`web-native-frame.ts:isOccluded`).
///
/// Tooltips are deliberately excluded so hovering toolbar icons never parks the page.
pub fn is_occluded(s: &State) -> bool {
    s.panes.sidebar_drag.is_some()
        || s.pickers.create_project_open
        || s.pickers.browse_open
        || s.pickers.mode_info_open
        || s.session.open_sheet.is_some()
        || s.status.active_popover.is_some()
        || s.composer.add_menu_open
        || s.composer.stop_hold_menu_open
        || s.composer.send_context_menu_open
        || s.sidebar.shell.engine_menu_open
        || s.sidebar.list.bulk_delete_open
        || s.sidebar.spaces.popover_open
        || s.sidebar.spaces.switcher_open
        || s.sidebar.spaces.editor_open
        || (s.panes.floating_dock.open && !s.panes.floating_dock.minimized)
}

/// Synchronize the desired native web-view bounds and visibility for `web_id`.
///
/// Mirrors `useNativeFrame` in `web-native-frame.ts`: suppresses duplicate updates when
/// geometry and visibility are unchanged and forces `visible = false` whenever the frame has
/// degenerate bounds or is occluded by an active overlay. Actual OS child-view positioning is
/// performed automatically by Rune's `El::native_view` inside [`crate::web::web_view`].
pub fn sync_native_frame(s: &mut State, web_id: &str, bounds: Rect, visible: bool) {
    let exists = s.panes.web_views.contains_key(web_id);
    let leaf = web_slot_key(web_id);
    let mounted_in_panes = s.panes.leaves.iter().any(|l| l == &leaf);
    let popped = s
        .panes
        .popouts
        .values()
        .any(|t| matches!(t, crate::panes::PopoutTarget::Web { id, .. } if id == web_id));

    let non_empty = bounds.w >= 2.0 && bounds.h >= 2.0;
    let effective_visible =
        exists && (mounted_in_panes || popped) && visible && non_empty && !is_occluded(s);

    let next = SyncedNativeFrame {
        bounds,
        visible: effective_visible,
    };

    if let Ok(mut guard) = synced_frames().lock() {
        if let Some(prev) = guard.get(web_id)
            && prev.visible == next.visible
            && same_rect(prev.bounds, next.bounds)
        {
            return;
        }
        guard.insert(web_id.to_string(), next);
    }

    let _ = lib_panes::is_web(&leaf);
}

/// Read the last synchronized bounds/visibility recorded for `web_id`, if any.
pub fn last_synced_frame(web_id: &str) -> Option<SyncedNativeFrame> {
    synced_frames()
        .lock()
        .ok()
        .and_then(|g| g.get(web_id).copied())
}

/// Clear cached native frame geometry when a web view closes.
pub fn clear_native_frame(web_id: &str) {
    if let Ok(mut guard) = synced_frames().lock() {
        guard.remove(web_id);
    }
}
