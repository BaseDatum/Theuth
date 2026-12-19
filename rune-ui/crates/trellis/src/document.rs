//! Pure document mutations mirroring `@danfessler/trellis` `src/model/document.ts` 1:1.
//! Owned by lane `trellis-model`.

use crate::model::{
    Edge, FloatingLayer, FloatingPanel, LayoutDocument, LayoutNode, PanelNode, Rect, RestoreTarget,
    SplitNode,
};

#[derive(Clone, Debug, PartialEq)]
pub enum PanelLocation {
    Docked(PanelNode),
    Floating(FloatingPanel),
    Hidden { panel: PanelNode, restore: RestoreTarget },
}

impl PanelLocation {
    pub fn panel(&self) -> &PanelNode {
        match self {
            Self::Docked(p) => p,
            Self::Floating(f) => &f.panel,
            Self::Hidden { panel, .. } => panel,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum InsertTarget {
    Into { into: String, index: Option<usize> },
    Beside { beside: String, edge: Edge, share: Option<f64> },
}

pub fn uid(prefix: &str) -> String {
    todo!("trellis-model: uid")
}

pub fn empty_document() -> LayoutDocument {
    LayoutDocument::default()
}

pub fn all_panels(doc: &LayoutDocument) -> Vec<PanelNode> {
    todo!("trellis-model: all_panels")
}

pub fn locate_panel(doc: &LayoutDocument, panel_id: &str) -> Option<PanelLocation> {
    todo!("trellis-model: locate_panel")
}

pub fn panel_of_view(doc: &LayoutDocument, view_id: &str) -> Option<PanelNode> {
    todo!("trellis-model: panel_of_view")
}

pub fn update_panel(doc: &LayoutDocument, panel: PanelNode) -> LayoutDocument {
    todo!("trellis-model: update_panel")
}

pub fn remove_panel(doc: &LayoutDocument, panel_id: &str) -> LayoutDocument {
    todo!("trellis-model: remove_panel")
}

pub fn detach_view(doc: &LayoutDocument, view_id: &str) -> LayoutDocument {
    todo!("trellis-model: detach_view")
}

pub fn close_view(doc: &LayoutDocument, view_id: &str) -> LayoutDocument {
    todo!("trellis-model: close_view")
}

pub fn select_view(doc: &LayoutDocument, view_id: &str) -> LayoutDocument {
    todo!("trellis-model: select_view")
}

pub fn reorder_tabs(doc: &LayoutDocument, panel_id: &str, order: Vec<String>) -> LayoutDocument {
    todo!("trellis-model: reorder_tabs")
}

pub fn insert_panel(
    doc: &LayoutDocument,
    panel: PanelNode,
    target: InsertTarget,
) -> LayoutDocument {
    todo!("trellis-model: insert_panel")
}

pub fn merge_into(
    doc: &LayoutDocument,
    panel: PanelNode,
    into_id: &str,
    index: Option<usize>,
) -> LayoutDocument {
    todo!("trellis-model: merge_into")
}

pub fn clamp_float(rect: Rect) -> Rect {
    todo!("trellis-model: clamp_float")
}

pub fn float_panel(
    doc: &LayoutDocument,
    panel: PanelNode,
    rect: Rect,
    layer: FloatingLayer,
) -> LayoutDocument {
    todo!("trellis-model: float_panel")
}

pub fn raise_float(doc: &LayoutDocument, panel_id: &str) -> LayoutDocument {
    todo!("trellis-model: raise_float")
}

pub fn parent_split<'a>(root: Option<&'a LayoutNode>, id: &str) -> Option<&'a SplitNode> {
    todo!("trellis-model: parent_split")
}

pub fn restore_target_for(doc: &LayoutDocument, panel_id: &str) -> Option<RestoreTarget> {
    todo!("trellis-model: restore_target_for")
}

pub fn hide_panel(doc: &LayoutDocument, panel_id: &str) -> LayoutDocument {
    todo!("trellis-model: hide_panel")
}

pub fn restore_panel(
    doc: &LayoutDocument,
    panel_id: &str,
    fallback_layer: FloatingLayer,
) -> LayoutDocument {
    todo!("trellis-model: restore_panel")
}

pub fn view_ids(doc: &LayoutDocument) -> Vec<String> {
    todo!("trellis-model: view_ids")
}
