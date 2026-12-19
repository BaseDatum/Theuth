//! Authoring DSL (`layout::view`, `layout::panel`, `layout::row`, `layout::column`,
//! `layout::split`, `layout::stage`) and `create_document` mirroring `src/model/builder.ts` 1:1.
//! Owned by lane `trellis-model`.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::document::uid;
use crate::model::{
    Axis, FloatingLayer, FloatingPanel, LayoutDocument, LayoutNode, PanelNode, Params, Rect,
    SplitNode, StageNode, ViewRecord,
};
use crate::tree::normalize;

#[derive(Clone, Debug)]
pub struct ViewSpec {
    pub view_type: String,
    pub id: Option<String>,
    pub params: Option<Params>,
    pub title: Option<String>,
}

impl ViewSpec {
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn with_params(mut self, params: Params) -> Self {
        self.params = Some(params);
        self
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }
}

impl From<ViewSpec> for LayoutSpec {
    fn from(spec: ViewSpec) -> Self {
        LayoutSpec::View(spec)
    }
}

#[derive(Clone, Debug)]
pub struct PanelSpec {
    pub id: Option<String>,
    pub views: Vec<ViewSpec>,
    pub selected: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct SplitSpec {
    pub id: Option<String>,
    pub axis: Axis,
    pub children: Vec<LayoutSpec>,
    pub weights: Option<Vec<f64>>,
}

#[derive(Clone, Debug)]
pub struct StageSpec {
    pub id: Option<String>,
    pub child: Option<Box<LayoutSpec>>,
}

#[derive(Clone, Debug)]
pub enum LayoutSpec {
    View(ViewSpec),
    Panel(PanelSpec),
    Split(SplitSpec),
    Stage(StageSpec),
}

#[derive(Clone, Debug)]
pub struct FloatSpec {
    pub panel: LayoutSpec,
    pub rect: Rect,
    pub layer: Option<FloatingLayer>,
}

#[derive(Clone, Debug, Default)]
pub struct CreateDocumentOptions {
    pub floating: Vec<FloatSpec>,
    pub version: Option<serde_json::Value>,
}

pub mod layout {
    use super::*;

    pub fn view(view_type: impl Into<String>) -> ViewSpec {
        ViewSpec {
            view_type: view_type.into(),
            id: None,
            params: None,
            title: None,
        }
    }

    pub fn view_with(
        view_type: impl Into<String>,
        id: Option<String>,
        params: Option<Params>,
        title: Option<String>,
    ) -> LayoutSpec {
        LayoutSpec::View(ViewSpec {
            view_type: view_type.into(),
            id,
            params,
            title,
        })
    }

    pub fn panel(views: Vec<ViewSpec>) -> LayoutSpec {
        LayoutSpec::Panel(PanelSpec { id: None, views, selected: None })
    }

    pub fn panel_with(
        views: Vec<ViewSpec>,
        id: Option<String>,
        selected: Option<usize>,
    ) -> LayoutSpec {
        LayoutSpec::Panel(PanelSpec { id, views, selected })
    }

    pub fn split(
        axis: Axis,
        children: Vec<LayoutSpec>,
        weights: Option<Vec<f64>>,
        id: Option<String>,
    ) -> LayoutSpec {
        LayoutSpec::Split(SplitSpec { id, axis, children, weights })
    }

    pub fn row(children: Vec<LayoutSpec>, weights: Option<Vec<f64>>) -> LayoutSpec {
        split(Axis::X, children, weights, None)
    }

    pub fn column(children: Vec<LayoutSpec>, weights: Option<Vec<f64>>) -> LayoutSpec {
        split(Axis::Y, children, weights, None)
    }

    pub fn stage(child: Option<LayoutSpec>, id: Option<String>) -> LayoutSpec {
        LayoutSpec::Stage(StageSpec { id, child: child.map(Box::new) })
    }

    pub fn float(panel: LayoutSpec, rect: Rect, layer: Option<FloatingLayer>) -> FloatSpec {
        FloatSpec { panel, rect, layer }
    }
}

struct DocumentBuilder {
    views: BTreeMap<String, ViewRecord>,
    explicit: HashSet<String>,
    counters: HashMap<String, usize>,
    stages: usize,
}

impl DocumentBuilder {
    fn new() -> Self {
        Self {
            views: BTreeMap::new(),
            explicit: HashSet::new(),
            counters: HashMap::new(),
            stages: 0,
        }
    }

    fn collect_explicit(&mut self, spec: &LayoutSpec) {
        match spec {
            LayoutSpec::View(v) => {
                if let Some(ref id) = v.id {
                    if !id.is_empty() {
                        self.explicit.insert(id.clone());
                    }
                }
            }
            LayoutSpec::Panel(p) => {
                for v in &p.views {
                    if let Some(ref id) = v.id {
                        if !id.is_empty() {
                            self.explicit.insert(id.clone());
                        }
                    }
                }
            }
            LayoutSpec::Split(s) => {
                for child in &s.children {
                    self.collect_explicit(child);
                }
            }
            LayoutSpec::Stage(st) => {
                if let Some(child) = st.child.as_deref() {
                    self.collect_explicit(child);
                }
            }
        }
    }

    fn next_id(&mut self, view_type: &str) -> String {
        loop {
            let entry = self.counters.entry(view_type.to_string()).or_insert(0);
            *entry += 1;
            let candidate = format!("{view_type}-{}", *entry);
            if !self.explicit.contains(&candidate) && !self.views.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    fn add_view(&mut self, spec: ViewSpec) -> Result<String, String> {
        let id = match spec.id {
            Some(id) => id,
            None => self.next_id(&spec.view_type),
        };
        if self.views.contains_key(&id) {
            return Err(format!("Trellis: duplicate view id \"{id}\""));
        }
        self.views.insert(
            id.clone(),
            ViewRecord {
                view_type: spec.view_type,
                params: spec.params,
                title: spec.title,
            },
        );
        Ok(id)
    }

    fn build_panel(&mut self, spec: LayoutSpec) -> Result<PanelNode, String> {
        match spec {
            LayoutSpec::View(view) => {
                let id = self.add_view(view)?;
                Ok(PanelNode {
                    id: uid("panel"),
                    selected: id.clone(),
                    views: vec![id],
                })
            }
            LayoutSpec::Panel(panel) => {
                let mut ids = Vec::with_capacity(panel.views.len());
                for v in panel.views {
                    ids.push(self.add_view(v)?);
                }
                let index = panel.selected.unwrap_or(0);
                let selected = if ids.is_empty() {
                    String::new()
                } else {
                    ids[index.min(ids.len() - 1)].clone()
                };
                let id = panel
                    .id
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| uid("panel"));
                Ok(PanelNode { id, views: ids, selected })
            }
            _ => Err("Trellis: floating panel spec must be a view or panel".into()),
        }
    }

    fn build_node(&mut self, spec: LayoutSpec) -> Result<LayoutNode, String> {
        match spec {
            LayoutSpec::View(_) | LayoutSpec::Panel(_) => {
                Ok(LayoutNode::Panel(self.build_panel(spec)?))
            }
            LayoutSpec::Stage(stage) => {
                if self.stages > 0 {
                    return Err("Trellis: a layout may contain one stage".into());
                }
                self.stages += 1;
                let child = match stage.child {
                    Some(c) => {
                        let built = self.build_node(*c)?;
                        if matches!(built, LayoutNode::Stage(_)) {
                            return Err("Trellis: a stage cannot contain a stage".into());
                        }
                        Some(Box::new(built))
                    }
                    None => None,
                };
                Ok(LayoutNode::Stage(StageNode {
                    id: stage.id.unwrap_or_else(|| "stage".into()),
                    child,
                }))
            }
            LayoutSpec::Split(split) => {
                let mut children = Vec::with_capacity(split.children.len());
                for child in split.children {
                    children.push(self.build_node(child)?);
                }
                let weights = match split.weights {
                    Some(w) if w.len() == children.len() => w,
                    _ => vec![1.0; children.len()],
                };
                Ok(LayoutNode::Split(SplitNode {
                    id: split.id.unwrap_or_else(|| uid("split")),
                    axis: split.axis,
                    weights,
                    children,
                }))
            }
        }
    }
}

/// Compile a `LayoutSpec` into a normalized `LayoutDocument` (matching `createDocument` error
/// invariants: duplicate view IDs, multiple stages, or nested stages return `Err`).
pub fn create_document(
    root: Option<LayoutSpec>,
    options: CreateDocumentOptions,
) -> Result<LayoutDocument, String> {
    let mut builder = DocumentBuilder::new();
    if let Some(ref root_spec) = root {
        builder.collect_explicit(root_spec);
    }
    for f in &options.floating {
        builder.collect_explicit(&f.panel);
    }

    let tree = match root {
        Some(spec) => normalize(builder.build_node(spec)?),
        None => None,
    };

    let mut floating = Vec::with_capacity(options.floating.len());
    for (i, f) in options.floating.into_iter().enumerate() {
        let panel = builder.build_panel(f.panel)?;
        floating.push(FloatingPanel {
            panel,
            rect: f.rect,
            z: (i + 1) as u32,
            layer: f.layer.unwrap_or(FloatingLayer::Overlay),
        });
    }

    Ok(LayoutDocument {
        schema: 1,
        version: options.version,
        root: tree,
        floating,
        hidden: Vec::new(),
        views: builder.views,
        navigation: None,
    })
}
