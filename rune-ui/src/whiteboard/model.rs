//! Whiteboard canvas data model (`WB_SCHEMA = 1`, matching `whiteboard/canvas/model.ts`).
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const WB_SCHEMA: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Port {
    #[default]
    North,
    East,
    South,
    West,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameColour {
    #[default]
    Blue,
    Green,
    Amber,
    Red,
    Violet,
    Neutral,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InkTool {
    #[default]
    Select,
    Hand,
    Pen,
    Highlighter,
    Eraser,
    Lasso,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InkColour {
    #[default]
    Ink,
    Blue,
    Green,
    Amber,
    Red,
    Violet,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardState {
    #[default]
    Idle,
    Editing,
    AgentUpdating,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CardKind {
    #[default]
    Sticky,
    Text,
    Image { blob_id: Option<String>, url: Option<String>, caption: String },
    Page { doc_id: String },
    Task { task_id: String },
    View { path: String, tile_kind: Option<String> },
    Web { url: String, live: bool },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub kind: CardKind,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub z: i32,
    pub title: String,
    pub body: String,
    pub colour: Option<FrameColour>,
    pub frame_id: Option<String>,
    pub state: CardState,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Frame {
    pub id: String,
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub z: i32,
    pub colour: FrameColour,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Link {
    pub id: String,
    pub from_id: String,
    pub from_port: Port,
    pub to_id: String,
    pub to_port: Port,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InkStroke {
    pub id: String,
    pub tool: InkTool,
    pub colour: InkColour,
    pub width: f64,
    pub points: Vec<[f64; 3]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub x: f64,
    pub y: f64,
    pub zoom: f64,
}

impl Default for Viewport {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, zoom: 1.0 }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Board {
    pub schema: u32,
    pub title: String,
    pub cards: BTreeMap<String, Card>,
    pub frames: BTreeMap<String, Frame>,
    pub links: BTreeMap<String, Link>,
    pub ink: BTreeMap<String, InkStroke>,
    pub marks: BTreeMap<String, serde_json::Value>,
    pub aliases: BTreeMap<String, String>,
}
