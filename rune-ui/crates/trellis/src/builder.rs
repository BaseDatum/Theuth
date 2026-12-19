//! Authoring DSL (`layout::view`, `layout::panel`, `layout::row`, `layout::column`,
//! `layout::split`, `layout::stage`) and `create_document` mirroring `src/model/builder.ts` 1:1.
//! Owned by lane `trellis-model`.

use crate::model::{Axis, FloatingLayer, LayoutDocument, Params, Rect};

#[derive(Clone, Debug)]
pub struct ViewSpec {
    pub view_type: String,
    pub id: Option<String>,
    pub params: Option<Params>,
    pub title: Option<String>,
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
}

/// Compile a `LayoutSpec` into a normalized `LayoutDocument` (matching `createDocument` error
/// invariants: duplicate view IDs, multiple stages, or nested stages return `Err`).
pub fn create_document(
    root: Option<LayoutSpec>,
    options: CreateDocumentOptions,
) -> Result<LayoutDocument, String> {
    todo!("trellis-model: create_document")
}
