//! Drop-zone overlays (`source-slot`, `drop-slot`, `"Add as tab"` pill badge, lifted panel
//! preview, free-navigation `marquee`, `marquee-target`, and `snap-preview`) mirroring
//! `@danfessler/trellis` `style.css` + `workspace.ts` + `navigation.ts` 1:1.
//! Owned by lane `trellis-dnd`.

use rune::{Cx, El};

use crate::model::ViewRenderer;
use crate::style::ThemeTokens;
use crate::workspace::{Workspace, WorkspaceAccess};

/// Render `source-slot` (collapsed origin ghost) and `drop-slot` (solid/dashed split preview or
/// `data-kind="tab"` 2 px accent ring + centered `"Add as tab"` pill, 140 ms opacity transition).
pub fn view_drop_slots(ws: &Workspace, tokens: &ThemeTokens) -> Vec<El> {
    todo!("trellis-dnd: view_drop_slots")
}

/// Render the lifted panel following the pointer with `--trellis-shadow-lifted` and smooth
/// compacting toward `380×260`.
pub fn view_lifted_panel<S: 'static, R: ViewRenderer<S>>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    renderer: &R,
    tokens: &ThemeTokens,
) -> Option<El> {
    todo!("trellis-dnd: view_lifted_panel")
}

/// Render free-navigation rectangle-zoom `marquee` + `marquee-target` candidate highlight badge
/// (`"Release to focus <title> · Esc to cancel"`).
pub fn view_marquee(ws: &Workspace, tokens: &ThemeTokens) -> Vec<El> {
    todo!("trellis-dnd: view_marquee")
}

/// Render the free-navigation wheel-snap target preview (`"Release to focus"`).
pub fn view_snap_preview(ws: &Workspace, tokens: &ThemeTokens) -> Option<El> {
    todo!("trellis-dnd: view_snap_preview")
}
