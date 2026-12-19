//! Pure document mutations mirroring `@danfessler/trellis` `src/model/document.ts` 1:1.
//! Owned by lane `trellis-model`.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::{
    Axis, Edge, FloatingLayer, FloatingPanel, HiddenPanel, LayoutDocument, LayoutNode, PanelNode,
    Rect, RestoreTarget, SplitNode, StageNode,
};
use crate::tree::{find_node, find_stage, insert_beside, panels_of, remove_node, replace_node};

static UID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn to_base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut buf = Vec::new();
    while n > 0 {
        buf.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap_or_else(|_| "0".into())
}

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
    let n = UID_COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
    format!("{prefix}-{}", to_base36(n))
}

fn observe_uid(id: &str) {
    if let Some((_, suffix)) = id.rsplit_once('-') {
        if let Ok(n) = u64::from_str_radix(suffix, 36) {
            UID_COUNTER.fetch_max(n, Ordering::Relaxed);
        }
    }
}

fn observe_node_uids(node: &LayoutNode) {
    match node {
        LayoutNode::Panel(p) => observe_uid(&p.id),
        LayoutNode::Split(s) => {
            observe_uid(&s.id);
            for child in &s.children {
                observe_node_uids(child);
            }
        }
        LayoutNode::Stage(st) => {
            observe_uid(&st.id);
            if let Some(child) = st.child.as_deref() {
                observe_node_uids(child);
            }
        }
    }
}

/// Advance the monotonic UID counter past every node ID already present in `doc`
/// so newly created panels/splits never collide with IDs loaded from persistence.
pub fn sync_uid_counter(doc: &LayoutDocument) {
    if let Some(root) = doc.root.as_ref() {
        observe_node_uids(root);
    }
    for f in &doc.floating {
        observe_uid(&f.panel.id);
    }
    for h in &doc.hidden {
        observe_uid(&h.panel.id);
    }
}

pub fn empty_document() -> LayoutDocument {
    LayoutDocument::default()
}

pub fn all_panels(doc: &LayoutDocument) -> Vec<PanelNode> {
    let mut out = panels_of(doc.root.as_ref());
    out.extend(doc.floating.iter().map(|f| f.panel.clone()));
    out.extend(doc.hidden.iter().map(|h| h.panel.clone()));
    out
}

pub fn locate_panel(doc: &LayoutDocument, panel_id: &str) -> Option<PanelLocation> {
    if let Some(LayoutNode::Panel(docked)) = find_node(doc.root.as_ref(), panel_id) {
        return Some(PanelLocation::Docked(docked.clone()));
    }
    if let Some(float) = doc.floating.iter().find(|f| f.panel.id == panel_id) {
        return Some(PanelLocation::Floating(float.clone()));
    }
    if let Some(hidden) = doc.hidden.iter().find(|h| h.panel.id == panel_id) {
        return Some(PanelLocation::Hidden {
            panel: hidden.panel.clone(),
            restore: hidden.restore.clone(),
        });
    }
    None
}

pub fn panel_of_view(doc: &LayoutDocument, view_id: &str) -> Option<PanelNode> {
    all_panels(doc)
        .into_iter()
        .find(|p| p.views.iter().any(|id| id == view_id))
}

pub fn update_panel(doc: &LayoutDocument, mut panel: PanelNode) -> LayoutDocument {
    if panel.views.is_empty() {
        return remove_panel(doc, &panel.id);
    }
    if !panel.views.iter().any(|id| id == &panel.selected) {
        panel.selected = panel.views[0].clone();
    }
    let Some(location) = locate_panel(doc, &panel.id) else {
        return doc.clone();
    };
    let mut next = doc.clone();
    match location {
        PanelLocation::Docked(_) => {
            let panel_id = panel.id.clone();
            next.root = replace_node(next.root, &panel_id, LayoutNode::Panel(panel));
        }
        PanelLocation::Floating(_) => {
            for f in &mut next.floating {
                if f.panel.id == panel.id {
                    f.panel = panel.clone();
                }
            }
        }
        PanelLocation::Hidden { .. } => {
            for h in &mut next.hidden {
                if h.panel.id == panel.id {
                    h.panel = panel.clone();
                }
            }
        }
    }
    next
}

pub fn remove_panel(doc: &LayoutDocument, panel_id: &str) -> LayoutDocument {
    let Some(location) = locate_panel(doc, panel_id) else {
        return doc.clone();
    };
    let mut next = doc.clone();
    match location {
        PanelLocation::Docked(_) => {
            next.root = remove_node(next.root, panel_id);
        }
        PanelLocation::Floating(_) => {
            next.floating.retain(|f| f.panel.id != panel_id);
        }
        PanelLocation::Hidden { .. } => {
            next.hidden.retain(|h| h.panel.id != panel_id);
        }
    }
    next
}

pub fn detach_view(doc: &LayoutDocument, view_id: &str) -> LayoutDocument {
    let Some(panel) = panel_of_view(doc, view_id) else {
        return doc.clone();
    };
    let views: Vec<String> = panel
        .views
        .iter()
        .filter(|id| id.as_str() != view_id)
        .cloned()
        .collect();
    let selected = if panel.selected == view_id {
        let index = panel
            .views
            .iter()
            .position(|id| id == view_id)
            .unwrap_or(0);
        if views.is_empty() {
            String::new()
        } else {
            views[index.min(views.len() - 1)].clone()
        }
    } else {
        panel.selected
    };
    update_panel(doc, PanelNode { id: panel.id, views, selected })
}

pub fn close_view(doc: &LayoutDocument, view_id: &str) -> LayoutDocument {
    let mut next = detach_view(doc, view_id);
    next.views.remove(view_id);
    next
}

pub fn select_view(doc: &LayoutDocument, view_id: &str) -> LayoutDocument {
    let Some(mut panel) = panel_of_view(doc, view_id) else {
        return doc.clone();
    };
    if panel.selected == view_id {
        return doc.clone();
    }
    panel.selected = view_id.to_string();
    update_panel(doc, panel)
}

pub fn reorder_tabs(doc: &LayoutDocument, panel_id: &str, order: Vec<String>) -> LayoutDocument {
    let Some(location) = locate_panel(doc, panel_id) else {
        return doc.clone();
    };
    let views = &location.panel().views;
    if order.len() != views.len()
        || order.iter().any(|id| !views.contains(id))
        || views.iter().any(|id| !order.contains(id))
    {
        return doc.clone();
    }
    let mut panel = location.panel().clone();
    panel.views = order;
    update_panel(doc, panel)
}

pub fn insert_panel(
    doc: &LayoutDocument,
    panel: PanelNode,
    target: InsertTarget,
) -> LayoutDocument {
    match target {
        InsertTarget::Into { into, index } => {
            if let Some(LayoutNode::Stage(stage)) = find_node(doc.root.as_ref(), &into) {
                if stage.child.is_none() {
                    let mut next = doc.clone();
                    let stage_id = stage.id.clone();
                    next.root = replace_node(
                        next.root,
                        &stage_id,
                        LayoutNode::Stage(StageNode {
                            id: stage_id.clone(),
                            child: Some(Box::new(LayoutNode::Panel(panel))),
                        }),
                    );
                    return next;
                }
                if let Some(first) = panels_of(stage.child.as_deref()).into_iter().next() {
                    return merge_into(doc, panel, &first.id, index);
                }
                let mut next = doc.clone();
                let stage_id = stage.id.clone();
                next.root = replace_node(
                    next.root,
                    &stage_id,
                    LayoutNode::Stage(StageNode {
                        id: stage_id.clone(),
                        child: Some(Box::new(LayoutNode::Panel(panel))),
                    }),
                );
                return next;
            }
            merge_into(doc, panel, &into, index)
        }
        InsertTarget::Beside { beside, edge, share } => {
            let Some(root) = doc.root.as_ref() else {
                let mut next = doc.clone();
                next.root = Some(LayoutNode::Panel(panel));
                return next;
            };
            if find_node(Some(root), &beside).is_none() {
                let root_id = root.id().to_string();
                return insert_panel(
                    doc,
                    panel,
                    InsertTarget::Beside { beside: root_id, edge, share: None },
                );
            }
            let mut next = doc.clone();
            next.root = insert_beside(
                next.root,
                &beside,
                LayoutNode::Panel(panel),
                edge,
                uid("split"),
                share.unwrap_or(0.5),
            );
            next
        }
    }
}

pub fn merge_into(
    doc: &LayoutDocument,
    panel: PanelNode,
    into_id: &str,
    index: Option<usize>,
) -> LayoutDocument {
    let Some(location) = locate_panel(doc, into_id) else {
        return doc.clone();
    };
    let mut target = location.panel().clone();
    let pos = index.unwrap_or(target.views.len()).min(target.views.len());
    target.views.splice(pos..pos, panel.views);
    target.selected = panel.selected;
    update_panel(doc, target)
}

pub fn clamp_float(rect: Rect) -> Rect {
    let rw = if rect.w.is_finite() { rect.w } else { 0.4 };
    let rh = if rect.h.is_finite() { rect.h } else { 0.4 };
    let rx = if rect.x.is_finite() { rect.x } else { 0.2 };
    let ry = if rect.y.is_finite() { rect.y } else { 0.2 };
    let w = rw.clamp(0.02, 1.0);
    let h = rh.clamp(0.02, 1.0);
    let x = rx.max(-w + 0.05).min(1.0 - w.min(0.05));
    let y = ry.max(0.0).min(1.0 - h.min(0.05));
    Rect { x, y, w, h }
}

pub fn float_panel(
    doc: &LayoutDocument,
    panel: PanelNode,
    rect: Rect,
    layer: FloatingLayer,
) -> LayoutDocument {
    let z = doc.floating.iter().map(|f| f.z).max().unwrap_or(0) + 1;
    let mut next = remove_panel(doc, &panel.id);
    next.floating.push(FloatingPanel {
        panel,
        rect: clamp_float(rect),
        z,
        layer,
    });
    next
}

pub fn raise_float(doc: &LayoutDocument, panel_id: &str) -> LayoutDocument {
    let top = doc.floating.iter().map(|f| f.z).max().unwrap_or(0);
    let Some(float) = doc.floating.iter().find(|f| f.panel.id == panel_id) else {
        return doc.clone();
    };
    if float.z == top {
        return doc.clone();
    }
    let mut next = doc.clone();
    for f in &mut next.floating {
        if f.panel.id == panel_id {
            f.z = top + 1;
        }
    }
    next
}

pub fn parent_split<'a>(root: Option<&'a LayoutNode>, id: &str) -> Option<&'a SplitNode> {
    let root = root?;
    match root {
        LayoutNode::Panel(_) => None,
        LayoutNode::Stage(stage) => parent_split(stage.child.as_deref(), id),
        LayoutNode::Split(split) => {
            if split.children.iter().any(|c| c.id() == id) {
                return Some(split);
            }
            for child in &split.children {
                if let Some(found) = parent_split(Some(child), id) {
                    return Some(found);
                }
            }
            None
        }
    }
}

pub fn restore_target_for(doc: &LayoutDocument, panel_id: &str) -> Option<RestoreTarget> {
    let location = locate_panel(doc, panel_id)?;
    match location {
        PanelLocation::Floating(float) => {
            Some(RestoreTarget::Floating { rect: float.rect, layer: float.layer })
        }
        PanelLocation::Hidden { restore, .. } => Some(restore),
        PanelLocation::Docked(_) => {
            let Some(parent) = parent_split(doc.root.as_ref(), panel_id) else {
                if let Some(stage) = find_stage(doc.root.as_ref()) {
                    if stage.child.as_deref().is_some_and(|c| c.id() == panel_id) {
                        return Some(RestoreTarget::Tab { panel: stage.id.clone() });
                    }
                }
                return Some(RestoreTarget::Docked {
                    beside: doc.root.as_ref().map(|r| r.id().to_string()).unwrap_or_default(),
                    edge: Edge::Left,
                    share: 0.5,
                });
            };
            let index = parent.children.iter().position(|c| c.id() == panel_id)?;
            if parent.children.len() < 2 {
                return Some(RestoreTarget::Docked {
                    beside: doc.root.as_ref().map(|r| r.id().to_string()).unwrap_or_default(),
                    edge: Edge::Left,
                    share: 0.5,
                });
            }
            let after = index + 1 < parent.children.len();
            let neighbour_index = if after { index + 1 } else { index - 1 };
            let neighbour = &parent.children[neighbour_index];
            let own = parent.weights.get(index).copied().unwrap_or(1.0);
            let neighbour_w = parent.weights.get(neighbour_index).copied().unwrap_or(1.0);
            let denom = own + neighbour_w;
            let share = if denom > 0.0 && denom.is_finite() {
                own / denom
            } else {
                0.5
            };
            let edge = match (parent.axis, after) {
                (Axis::X, true) => Edge::Left,
                (Axis::X, false) => Edge::Right,
                (Axis::Y, true) => Edge::Top,
                (Axis::Y, false) => Edge::Bottom,
            };
            Some(RestoreTarget::Docked {
                beside: neighbour.id().to_string(),
                edge,
                share,
            })
        }
    }
}

pub fn hide_panel(doc: &LayoutDocument, panel_id: &str) -> LayoutDocument {
    let Some(location) = locate_panel(doc, panel_id) else {
        return doc.clone();
    };
    if matches!(location, PanelLocation::Hidden { .. }) {
        return doc.clone();
    }
    let Some(restore) = restore_target_for(doc, panel_id) else {
        return doc.clone();
    };
    let panel = location.panel().clone();
    let mut removed = remove_panel(doc, panel_id);
    removed.hidden.push(HiddenPanel { panel, restore });
    removed
}

pub fn restore_panel(
    doc: &LayoutDocument,
    panel_id: &str,
    fallback_layer: FloatingLayer,
) -> LayoutDocument {
    let Some(hidden) = doc.hidden.iter().find(|h| h.panel.id == panel_id).cloned() else {
        return doc.clone();
    };
    let mut without = doc.clone();
    without.hidden.retain(|h| h.panel.id != panel_id);

    let HiddenPanel { panel, restore } = hidden;
    match restore {
        RestoreTarget::Floating { rect, layer } => float_panel(&without, panel, rect, layer),
        RestoreTarget::Tab { panel: target_panel_id } => {
            let target = locate_panel(&without, &target_panel_id);
            let node = find_node(without.root.as_ref(), &target_panel_id);
            if target.is_some_and(|loc| !matches!(loc, PanelLocation::Hidden { .. }))
                || matches!(node, Some(LayoutNode::Stage(_)))
            {
                return insert_panel(
                    &without,
                    panel,
                    InsertTarget::Into { into: target_panel_id, index: None },
                );
            }
            if without.root.is_some() {
                float_panel(
                    &without,
                    panel,
                    Rect { x: 0.25, y: 0.2, w: 0.5, h: 0.6 },
                    fallback_layer,
                )
            } else {
                without.root = Some(LayoutNode::Panel(panel));
                without
            }
        }
        RestoreTarget::Docked { beside, edge, share } => {
            if find_node(without.root.as_ref(), &beside).is_some() {
                return insert_panel(
                    &without,
                    panel,
                    InsertTarget::Beside { beside, edge, share: Some(share) },
                );
            }
            if without.root.is_some() {
                float_panel(
                    &without,
                    panel,
                    Rect { x: 0.25, y: 0.2, w: 0.5, h: 0.6 },
                    fallback_layer,
                )
            } else {
                without.root = Some(LayoutNode::Panel(panel));
                without
            }
        }
    }
}

pub fn view_ids(doc: &LayoutDocument) -> Vec<String> {
    all_panels(doc).into_iter().flat_map(|p| p.views).collect()
}

pub fn all_panel_ids(doc: &LayoutDocument) -> Vec<String> {
    all_panels(doc).into_iter().map(|p| p.id).collect()
}

pub fn find_view_location(doc: &LayoutDocument, view_id: &str) -> Option<PanelLocation> {
    let panel = panel_of_view(doc, view_id)?;
    locate_panel(doc, &panel.id)
}
