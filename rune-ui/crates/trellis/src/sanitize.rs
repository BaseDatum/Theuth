//! Document sanitization mirroring `@danfessler/trellis` `sanitize()` 1:1.
//! Owned by lane `trellis-model`.

use std::collections::{BTreeMap, HashSet};

use crate::document::clamp_float;
use crate::model::{
    FloatingPanel, HiddenPanel, LayoutDocument, LayoutNode, PanelNode, SplitNode, StageNode,
    ViewRecord,
};
use crate::tree::normalize;

struct Sanitizer<F> {
    is_known_type: F,
    seen_views: HashSet<String>,
    seen_panels: HashSet<String>,
    stages: usize,
}

impl<F> Sanitizer<F>
where
    F: Fn(&str) -> bool,
{
    fn keep_view(&mut self, views_in: &BTreeMap<String, ViewRecord>, id: &str) -> bool {
        let Some(record) = views_in.get(id) else {
            return false;
        };
        if self.seen_views.contains(id) {
            return false;
        }
        if !(self.is_known_type)(&record.view_type) {
            return false;
        }
        self.seen_views.insert(id.to_string());
        true
    }

    fn fix_panel(
        &mut self,
        views_in: &BTreeMap<String, ViewRecord>,
        panel: PanelNode,
    ) -> Option<PanelNode> {
        if self.seen_panels.contains(&panel.id) {
            return None;
        }
        self.seen_panels.insert(panel.id.clone());
        let views: Vec<String> = panel
            .views
            .into_iter()
            .filter(|id| self.keep_view(views_in, id))
            .collect();
        if views.is_empty() {
            return None;
        }
        let selected = if views.iter().any(|id| id == &panel.selected) {
            panel.selected
        } else {
            views[0].clone()
        };
        Some(PanelNode { id: panel.id, views, selected })
    }

    fn fix_node(
        &mut self,
        views_in: &BTreeMap<String, ViewRecord>,
        node: LayoutNode,
    ) -> Option<LayoutNode> {
        match node {
            LayoutNode::Panel(panel) => self.fix_panel(views_in, panel).map(LayoutNode::Panel),
            LayoutNode::Stage(stage) => {
                let prev = self.stages;
                self.stages += 1;
                if prev > 0 {
                    return stage.child.and_then(|c| self.fix_node(views_in, *c));
                }
                let child = stage.child.and_then(|c| self.fix_node(views_in, *c));
                let child = match child {
                    Some(LayoutNode::Stage(_)) => None,
                    other => other,
                };
                Some(LayoutNode::Stage(StageNode {
                    id: stage.id,
                    child: child.map(Box::new),
                }))
            }
            LayoutNode::Split(split) => {
                let mut children = Vec::with_capacity(split.children.len());
                let mut weights = Vec::with_capacity(split.children.len());
                for (i, child) in split.children.into_iter().enumerate() {
                    if let Some(fixed) = self.fix_node(views_in, child) {
                        children.push(fixed);
                        let w = split.weights.get(i).copied();
                        weights.push(match w {
                            Some(v) if v.is_finite() && v > 0.0 => v,
                            _ => 1.0,
                        });
                    }
                }
                if children.is_empty() {
                    return None;
                }
                normalize(LayoutNode::Split(SplitNode {
                    id: split.id,
                    axis: split.axis,
                    weights,
                    children,
                }))
            }
        }
    }
}

/// Deduplicate panel IDs and view IDs, drop unknown types (when `is_known_type` returns `false`),
/// enforce at most one non-nested `StageNode`, clamp floating rects, normalize splits, fix
/// invalid `selected` tabs, and prune orphaned `views` map entries.
pub fn sanitize<F>(input: LayoutDocument, is_known_type: F) -> LayoutDocument
where
    F: Fn(&str) -> bool,
{
    let LayoutDocument {
        schema: _,
        version,
        root,
        floating,
        hidden,
        mut views,
        navigation,
    } = input;

    let mut sanitizer = Sanitizer {
        is_known_type,
        seen_views: HashSet::new(),
        seen_panels: HashSet::new(),
        stages: 0,
    };

    let root = root
        .and_then(|node| sanitizer.fix_node(&views, node))
        .and_then(normalize);

    let floating: Vec<FloatingPanel> = floating
        .into_iter()
        .filter_map(|f| {
            let panel = sanitizer.fix_panel(&views, f.panel)?;
            Some(FloatingPanel {
                panel,
                rect: clamp_float(f.rect),
                z: f.z,
                layer: f.layer,
            })
        })
        .collect();

    let hidden: Vec<HiddenPanel> = hidden
        .into_iter()
        .filter_map(|h| {
            let panel = sanitizer.fix_panel(&views, h.panel)?;
            Some(HiddenPanel { panel, restore: h.restore })
        })
        .collect();

    views.retain(|id, _| sanitizer.seen_views.contains(id));

    LayoutDocument {
        schema: 1,
        version,
        root,
        floating,
        hidden,
        views,
        navigation,
    }
}
