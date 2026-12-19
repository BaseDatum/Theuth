//! Whiteboard canvas data model (`WB_SCHEMA = 1`, matching `whiteboard/canvas/model.ts`
//! and `crates/document/src/wb/model.rs`).
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Yjs whiteboard schema version written to `meta.v`.
pub const WB_SCHEMA: u32 = 1;

/// The seven top-level Yjs maps of a whiteboard document, exact names from `model.ts`.
pub const MAPS: [&str; 7] = [
    "meta", "cards", "links", "frames", "ink", "marks", "aliases",
];

/// Transaction origin tags matching `whiteboard/canvas/model.ts`.
pub const OWNER: &str = "wb-owner";
pub const LOCAL: &str = "wb-local";
pub const ENGINE: &str = "engine";

/// Standard device presets (CSS px), matching `PRESETS` in `model.ts`.
pub const PRESET_PHONE: (f64, f64) = (390.0, 844.0);
pub const PRESET_TABLET: (f64, f64) = (820.0, 1180.0);
pub const PRESET_DESKTOP: (f64, f64) = (1280.0, 800.0);

/// Character length limits matching `ops.ts` / `crates/document/src/wb/model.rs`.
pub const STICKY_MAX: usize = 280;
pub const CARD_TITLE_MAX: usize = 120;
pub const FRAME_TITLE_MAX: usize = 80;
pub const LINK_LABEL_MAX: usize = 80;

/// World-space bounding box `[x, y, w, h]`.
pub type BoxRect = [f64; 4];

// ============================================================================
// Frozen cross-lane seam types (re-exported by `src/whiteboard/mod.rs`)
// ============================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Port {
    #[default]
    North,
    East,
    South,
    West,
}

impl Port {
    /// All four cardinal ports in clockwise order.
    pub const ALL: [Self; 4] = [Self::North, Self::East, Self::South, Self::West];

    /// Yjs `WB_SCHEMA = 1` wire string (`top` | `right` | `bottom` | `left`).
    pub fn to_yjs_str(self) -> &'static str {
        match self {
            Self::North => "top",
            Self::East => "right",
            Self::South => "bottom",
            Self::West => "left",
        }
    }

    /// Tolerant parser accepting both Yjs (`top`/`right`/`bottom`/`left`) and cardinal names.
    pub fn from_yjs_str(s: &str) -> Option<Self> {
        match s {
            "top" | "north" | "n" => Some(Self::North),
            "right" | "east" | "e" => Some(Self::East),
            "bottom" | "south" | "s" => Some(Self::South),
            "left" | "west" | "w" => Some(Self::West),
            _ => None,
        }
    }

    /// The opposite cardinal side.
    pub fn opposite(self) -> Self {
        match self {
            Self::North => Self::South,
            Self::East => Self::West,
            Self::South => Self::North,
            Self::West => Self::East,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

impl FrameColour {
    pub const ALL: [Self; 6] = [
        Self::Neutral,
        Self::Blue,
        Self::Green,
        Self::Amber,
        Self::Red,
        Self::Violet,
    ];

    pub fn to_yjs_str(self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::Blue => "blue",
            Self::Green => "green",
            Self::Amber => "amber",
            Self::Red => "red",
            Self::Violet => "violet",
        }
    }

    pub fn from_yjs_str(s: &str) -> Option<Self> {
        match s {
            "neutral" => Some(Self::Neutral),
            "blue" => Some(Self::Blue),
            "green" => Some(Self::Green),
            "amber" => Some(Self::Amber),
            "red" => Some(Self::Red),
            "violet" => Some(Self::Violet),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InkTool {
    #[default]
    Select,
    Hand,
    Pen,
    Monoline,
    Highlighter,
    Eraser,
    Lasso,
}

impl InkTool {
    /// Yjs `WB_SCHEMA = 1` wire string (`pen` | `marker` | `monoline`).
    pub fn to_yjs_str(self) -> &'static str {
        match self {
            Self::Highlighter => "marker",
            Self::Pen => "pen",
            Self::Monoline => "monoline",
            _ => "monoline",
        }
    }

    /// Tolerant parser for Yjs ink tool strings (`monoline` | `pen` | `marker`).
    pub fn from_yjs_str(s: &str) -> Option<Self> {
        match s {
            "pen" => Some(Self::Pen),
            "monoline" => Some(Self::Monoline),
            "marker" | "highlighter" => Some(Self::Highlighter),
            "eraser" => Some(Self::Eraser),
            "lasso" => Some(Self::Lasso),
            "hand" => Some(Self::Hand),
            "select" => Some(Self::Select),
            _ => None,
        }
    }

    /// True if this tool lays down ink strokes.
    pub fn is_drawing(self) -> bool {
        matches!(self, Self::Pen | Self::Monoline | Self::Highlighter)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

impl InkColour {
    pub const ALL: [Self; 6] = [
        Self::Ink,
        Self::Red,
        Self::Blue,
        Self::Green,
        Self::Amber,
        Self::Violet,
    ];

    pub fn to_yjs_str(self) -> &'static str {
        match self {
            Self::Ink => "ink",
            Self::Blue => "blue",
            Self::Green => "green",
            Self::Amber => "amber",
            Self::Red => "red",
            Self::Violet => "violet",
        }
    }

    /// Parse named colours (`ink` | `red` | `blue` | `green` | `amber` | `violet`) or map a `#RRGGBB`
    /// hex value to the nearest named palette entry.
    pub fn from_yjs_str(s: &str) -> Option<Self> {
        match s {
            "ink" => Some(Self::Ink),
            "blue" => Some(Self::Blue),
            "green" => Some(Self::Green),
            "amber" => Some(Self::Amber),
            "red" => Some(Self::Red),
            "violet" => Some(Self::Violet),
            _ if is_hex_colour(s) => Some(nearest_named_colour(s)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    Page {
        doc_id: String,
    },
    Diagram {
        lang: String,
    },
    Excerpt {
        path: String,
        start: u32,
        end: u32,
        lang: Option<String>,
    },
    Diff {
        path: Option<String>,
        base: Option<String>,
        head: Option<String>,
    },
    Note {
        doc_id: String,
    },
    Terminal {
        pty_id: String,
    },
    Web {
        url: String,
        live: bool,
    },
    Image {
        blob_id: Option<String>,
        url: Option<String>,
        caption: String,
    },
    Session {
        session_id: String,
    },
    View {
        path: String,
        tile_kind: Option<String>,
    },
    Task {
        task_id: String,
    },
    Deck {
        doc_id: String,
        section: Option<String>,
    },
    Model {
        path: Option<String>,
        artifact_id: Option<String>,
    },
}

impl CardKind {
    /// Canonical lowercase React/Yjs kind name (`sticky`, `page`, `diagram`, ...).
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Sticky => "sticky",
            Self::Page { .. } => "page",
            Self::Diagram { .. } => "diagram",
            Self::Excerpt { .. } => "excerpt",
            Self::Diff { .. } => "diff",
            Self::Note { .. } => "note",
            Self::Terminal { .. } => "terminal",
            Self::Web { .. } => "web",
            Self::Image { .. } => "image",
            Self::Session { .. } => "session",
            Self::View { .. } => "view",
            Self::Task { .. } => "task",
            Self::Deck { .. } => "deck",
            Self::Model { .. } => "model",
        }
    }

    /// Whether this Rune card kind maps to an auto-fit-to-content kind in `WB_SCHEMA = 1` (`fit.ts`).
    pub fn fits_content(&self) -> bool {
        matches!(
            self,
            Self::Page { .. }
                | Self::Diagram { .. }
                | Self::Excerpt { .. }
                | Self::Note { .. }
                | Self::Image { .. }
                | Self::Task { .. }
                | Self::Model { .. }
        )
    }

    /// Canonical Yjs `WB_SCHEMA = 1` kind for this Rune card.
    pub fn to_wb_kind(&self, _body: &str) -> WbCardKind {
        match self {
            Self::Sticky => WbCardKind::Sticky,
            Self::Page { .. } => WbCardKind::Page,
            Self::Diagram { .. } => WbCardKind::Diagram,
            Self::Excerpt { .. } => WbCardKind::Excerpt,
            Self::Diff { .. } => WbCardKind::Diff,
            Self::Note { .. } => WbCardKind::Note,
            Self::Terminal { .. } => WbCardKind::Terminal,
            Self::Web { .. } => WbCardKind::Web,
            Self::Image { .. } => WbCardKind::Image,
            Self::Session { .. } => WbCardKind::Session,
            Self::View { .. } => WbCardKind::View,
            Self::Task { .. } => WbCardKind::Task,
            Self::Deck { .. } => WbCardKind::Deck,
            Self::Model { .. } => WbCardKind::Model,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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

impl Card {
    pub fn rect(&self) -> BoxRect {
        [self.x, self.y, self.w, self.h]
    }

    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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

impl Frame {
    pub fn rect(&self) -> BoxRect {
        [self.x, self.y, self.w, self.h]
    }

    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub id: String,
    pub from_id: String,
    pub from_port: Port,
    pub to_id: String,
    pub to_port: Port,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InkStroke {
    pub id: String,
    pub tool: InkTool,
    pub colour: InkColour,
    pub width: f64,
    pub points: Vec<[f64; 3]>,
}

impl InkStroke {
    /// World-space bounding box of this stroke's points padded by `width / 2`.
    pub fn bbox(&self) -> BoxRect {
        stroke_bbox(&self.points, self.width * 0.5)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub x: f64,
    pub y: f64,
    pub zoom: f64,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            zoom: 1.0,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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

impl Board {
    /// Cards sorted back-to-front by `z` (tie-break by `id`), matching `binding.ts`.
    pub fn cards_sorted_by_z(&self) -> Vec<&Card> {
        let mut out: Vec<&Card> = self.cards.values().collect();
        out.sort_by(|a, b| a.z.cmp(&b.z).then_with(|| a.id.cmp(&b.id)));
        out
    }

    /// Frames sorted in reading order (`y`, then `x`, then `id`), matching `binding.ts` & `rows.ts`.
    pub fn frames_in_reading_order(&self) -> Vec<&Frame> {
        let mut out: Vec<&Frame> = self.frames.values().collect();
        out.sort_by(|a, b| {
            a.y.total_cmp(&b.y)
                .then_with(|| a.x.total_cmp(&b.x))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    /// Maximum `z` index among all cards (0 when empty).
    pub fn max_z(&self) -> i32 {
        self.cards.values().map(|c| c.z).max().unwrap_or(0)
    }

    /// Minimum `z` index among all cards (0 when empty).
    pub fn min_z(&self) -> i32 {
        self.cards.values().map(|c| c.z).min().unwrap_or(0)
    }

    /// Reverse lookup: mark id containing `stroke_id`, if any.
    pub fn mark_of_stroke(&self, stroke_id: &str) -> Option<&str> {
        for (mark_id, val) in &self.marks {
            if let Some(arr) = val.get("strokes").and_then(Value::as_array) {
                if arr.iter().any(|s| s.as_str() == Some(stroke_id)) {
                    return Some(mark_id.as_str());
                }
            }
        }
        None
    }

    /// Lifecycle state of an ink stroke (`fresh` | `sent` | `answered` | `pinned`), matching `lifeOf`.
    pub fn ink_life(&self, stroke_id: &str) -> InkLife {
        let Some(mark_id) = self.mark_of_stroke(stroke_id) else {
            return InkLife::Fresh;
        };
        match self
            .marks
            .get(mark_id)
            .and_then(|v| v.get("state"))
            .and_then(Value::as_str)
        {
            Some("sent") => InkLife::Sent,
            Some("answered") => InkLife::Answered,
            Some("pinned") => InkLife::Pinned,
            _ => InkLife::Fresh,
        }
    }

    /// Alias of an entity id (`c1`, `f1`, `l1`, `m1`), falling back to `id`.
    pub fn alias_of<'a>(&'a self, id: &'a str) -> &'a str {
        self.aliases.get(id).map(String::as_str).unwrap_or(id)
    }

    /// Resolve a short alias (`c3`) or full ULID to an entity id present on this board.
    pub fn resolve_alias(&self, alias_or_id: &str) -> Option<String> {
        let q = alias_or_id.trim();
        if let Some((id, _)) = self.aliases.iter().find(|(_, a)| a.as_str() == q) {
            return Some(id.clone());
        }
        if self.cards.contains_key(q)
            || self.frames.contains_key(q)
            || self.links.contains_key(q)
            || self.marks.contains_key(q)
        {
            return Some(q.to_owned());
        }
        let upper = q.to_ascii_uppercase();
        if self.cards.contains_key(&upper)
            || self.frames.contains_key(&upper)
            || self.links.contains_key(&upper)
            || self.marks.contains_key(&upper)
        {
            return Some(upper);
        }
        None
    }
}

// ============================================================================
// Full-fidelity Yjs `WB_SCHEMA = 1` wire model (1:1 twin of `canvas/model.ts`
// and `crates/document/src/wb/model.rs`)
// ============================================================================

/// All 14 canonical Yjs card kinds (`model.ts` `CARD_KINDS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WbCardKind {
    Page,
    Diagram,
    Note,
    Excerpt,
    Diff,
    Terminal,
    Web,
    Image,
    Sticky,
    Session,
    View,
    Task,
    Deck,
    Model,
}

impl WbCardKind {
    pub const ALL: [Self; 14] = [
        Self::Page,
        Self::Diagram,
        Self::Note,
        Self::Excerpt,
        Self::Diff,
        Self::Terminal,
        Self::Web,
        Self::Image,
        Self::Sticky,
        Self::Session,
        Self::View,
        Self::Task,
        Self::Deck,
        Self::Model,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Diagram => "diagram",
            Self::Note => "note",
            Self::Excerpt => "excerpt",
            Self::Diff => "diff",
            Self::Terminal => "terminal",
            Self::Web => "web",
            Self::Image => "image",
            Self::Sticky => "sticky",
            Self::Session => "session",
            Self::View => "view",
            Self::Task => "task",
            Self::Deck => "deck",
            Self::Model => "model",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "page" => Some(Self::Page),
            "diagram" => Some(Self::Diagram),
            "note" => Some(Self::Note),
            "excerpt" => Some(Self::Excerpt),
            "diff" => Some(Self::Diff),
            "terminal" => Some(Self::Terminal),
            "web" => Some(Self::Web),
            "image" => Some(Self::Image),
            "sticky" => Some(Self::Sticky),
            "session" => Some(Self::Session),
            "view" => Some(Self::View),
            "task" => Some(Self::Task),
            "deck" => Some(Self::Deck),
            "model" => Some(Self::Model),
            _ => None,
        }
    }

    /// Kinds that replace their single version in place (`ops.ts` `IN_PLACE`).
    pub fn in_place(self) -> bool {
        matches!(self, Self::Sticky | Self::Note | Self::Diagram | Self::Deck)
    }

    /// Kinds sized to their rendered content (`fit.ts` `FIT_KINDS`).
    pub fn fits_content(self) -> bool {
        matches!(
            self,
            Self::Page
                | Self::Diagram
                | Self::Note
                | Self::Excerpt
                | Self::Image
                | Self::Task
                | Self::Model
        )
    }
}

/// Diagram card language (`json-render` | `openui` | `mermaid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiagramLang {
    #[serde(rename = "json-render")]
    JsonRender,
    #[serde(rename = "openui")]
    OpenUi,
    #[serde(rename = "mermaid")]
    Mermaid,
}

impl DiagramLang {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::JsonRender => "json-render",
            Self::OpenUi => "openui",
            Self::Mermaid => "mermaid",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "json-render" => Some(Self::JsonRender),
            "openui" => Some(Self::OpenUi),
            "mermaid" => Some(Self::Mermaid),
            _ => None,
        }
    }
}

/// Frozen artifact reference `{ session, call_id }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub session: String,
    pub call_id: String,
}

/// Exact tagged version source matching `model.ts` `Source` & `wb/model.rs` `Source`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum WbSource {
    Page {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        call_id: String,
    },
    Diagram {
        lang: DiagramLang,
        code: String,
    },
    Note {
        doc: String,
    },
    Excerpt {
        path: String,
        start: u32,
        end: u32,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lang: Option<String>,
    },
    Diff {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        spec: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frozen: Option<ArtifactRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        as_of: Option<i64>,
    },
    Terminal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        job: String,
    },
    Web {
        url: String,
    },
    Image {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blob: Option<String>,
    },
    Sticky {
        text: String,
    },
    Session {
        session: String,
    },
    View {
        path: String,
    },
    Task {
        task: String,
    },
    Deck {
        deck: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        section: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot_id: Option<String>,
    },
    Model {
        artifact: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
    },
}

impl WbSource {
    pub fn kind(&self) -> WbCardKind {
        match self {
            Self::Page { .. } => WbCardKind::Page,
            Self::Diagram { .. } => WbCardKind::Diagram,
            Self::Note { .. } => WbCardKind::Note,
            Self::Excerpt { .. } => WbCardKind::Excerpt,
            Self::Diff { .. } => WbCardKind::Diff,
            Self::Terminal { .. } => WbCardKind::Terminal,
            Self::Web { .. } => WbCardKind::Web,
            Self::Image { .. } => WbCardKind::Image,
            Self::Sticky { .. } => WbCardKind::Sticky,
            Self::Session { .. } => WbCardKind::Session,
            Self::View { .. } => WbCardKind::View,
            Self::Task { .. } => WbCardKind::Task,
            Self::Deck { .. } => WbCardKind::Deck,
            Self::Model { .. } => WbCardKind::Model,
        }
    }
}

/// One version of a whiteboard card (`model.ts` `Version`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WbVersion {
    pub source: WbSource,
    pub at: i64,
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Device preset for `page` cards and frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DevicePreset {
    Phone,
    Tablet,
    Desktop,
    Auto,
    Custom,
}

impl DevicePreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Phone => "phone",
            Self::Tablet => "tablet",
            Self::Desktop => "desktop",
            Self::Auto => "auto",
            Self::Custom => "custom",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "phone" => Some(Self::Phone),
            "tablet" => Some(Self::Tablet),
            "desktop" => Some(Self::Desktop),
            "auto" => Some(Self::Auto),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn preset_size(self) -> Option<(f64, f64)> {
        match self {
            Self::Phone => Some(PRESET_PHONE),
            Self::Tablet => Some(PRESET_TABLET),
            Self::Desktop => Some(PRESET_DESKTOP),
            Self::Auto | Self::Custom => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceViewport {
    pub w: f64,
    pub h: f64,
    pub preset: DevicePreset,
}

/// Canonical Yjs card life state (`live` | `dimmed` | `archived`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WbCardState {
    #[default]
    Live,
    Dimmed,
    Archived,
}

impl WbCardState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Dimmed => "dimmed",
            Self::Archived => "archived",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "live" => Some(Self::Live),
            "dimmed" => Some(Self::Dimmed),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// Snapshot metadata stored on `card.snap`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardSnap {
    pub v: u32,
    pub at: i64,
    pub theme: String,
}

/// Full-fidelity Yjs `cards` entry matching `model.ts` `Card`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WbCard {
    pub id: String,
    pub kind: WbCardKind,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub z: i64,
    pub title: String,
    pub versions: Vec<WbVersion>,
    pub viewport: Option<DeviceViewport>,
    pub state: WbCardState,
    pub tag: Option<String>,
    pub frame: Option<String>,
    pub placeholder: Option<String>,
    pub snap: Option<CardSnap>,
    pub pin: bool,
    pub by: String,
    pub fit: bool,
    pub sized: bool,
    pub scale: Option<f64>,
    /// Optional Rune-specific card colour/kind hint ignored by React's tolerant reader.
    pub colour: Option<FrameColour>,
    pub rune_kind: Option<String>,
}

impl WbCard {
    /// The version a card shows: the 1-based scrubbed version or the latest (last), matching `versionOf`.
    pub fn version_of(&self, scrub: Option<usize>) -> Option<&WbVersion> {
        if let Some(idx) = scrub {
            if idx >= 1 && idx <= self.versions.len() {
                return self.versions.get(idx - 1);
            }
        }
        self.versions.last()
    }

    pub fn rect(&self) -> BoxRect {
        [self.x, self.y, self.w, self.h]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkStyle {
    #[default]
    Solid,
    Dashed,
}

impl LinkStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Dashed => "dashed",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "solid" => Some(Self::Solid),
            "dashed" => Some(Self::Dashed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkArrow {
    #[default]
    End,
    Both,
    None,
}

impl LinkArrow {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::End => "end",
            Self::Both => "both",
            Self::None => "none",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "end" => Some(Self::End),
            "both" => Some(Self::Both),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::End => "→",
            Self::Both => "↔",
            Self::None => "—",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LinkSync {
    #[serde(rename = "task-blocker")]
    TaskBlocker,
}

impl LinkSync {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TaskBlocker => "task-blocker",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "task-blocker" => Some(Self::TaskBlocker),
            _ => None,
        }
    }
}

/// Full-fidelity Yjs `links` entry matching `model.ts` `Link`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WbLink {
    pub id: String,
    pub from: String,
    pub to: String,
    pub from_port: Option<Port>,
    pub to_port: Option<Port>,
    pub label: Option<String>,
    pub style: LinkStyle,
    pub arrow: LinkArrow,
    pub by: String,
    pub sync: Option<LinkSync>,
}

/// Full-fidelity Yjs `frames` entry matching `model.ts` `Frame`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WbFrame {
    pub id: String,
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub colour: FrameColour,
    pub preset: Option<DevicePreset>,
    pub by: String,
}

/// Full-fidelity Yjs `ink` entry matching `model.ts` `Stroke`.
#[derive(Clone, Debug, PartialEq)]
pub struct WbStroke {
    pub id: String,
    /// Packed 6-bytes-per-point little-endian buffer (`int16 dx, int16 dy, u8 pressure, u8 dt`).
    pub pts: Vec<u8>,
    pub n: u32,
    pub o: [f64; 2],
    pub bb: BoxRect,
    /// Raw wire tool (`"monoline"` | `"pen"` | `"marker"`).
    pub tool: String,
    /// Raw wire colour (`"ink"` | `"red"` | ... | `"#RRGGBB"`).
    pub colour: String,
    pub width: f64,
    /// `1` if pressure-sensitive, `0` otherwise.
    pub p: u8,
    pub card: Option<String>,
    pub ver: Option<u32>,
    pub cs: Option<[f64; 2]>,
    pub at: i64,
    pub by: String,
}

/// Mark lifecycle state (`sent` | `answered` | `pinned`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkState {
    Sent,
    Answered,
    Pinned,
}

impl MarkState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Answered => "answered",
            Self::Pinned => "pinned",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "sent" => Some(Self::Sent),
            "answered" => Some(Self::Answered),
            "pinned" => Some(Self::Pinned),
            _ => None,
        }
    }
}

/// Stroke lifecycle derived from `marks` (`fresh` | `sent` | `answered` | `pinned`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InkLife {
    #[default]
    Fresh,
    Sent,
    Answered,
    Pinned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegionKind {
    Page,
    Lines,
    Hunk,
    Text,
}

impl RegionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Lines => "lines",
            Self::Hunk => "hunk",
            Self::Text => "text",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "page" => Some(Self::Page),
            "lines" => Some(Self::Lines),
            "hunk" => Some(Self::Hunk),
            "text" => Some(Self::Text),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarkRegion {
    pub kind: RegionKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<BoxRect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<[u32; 2]>,
}

/// Full-fidelity Yjs `marks` entry matching `model.ts` `Mark`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WbMark {
    pub id: String,
    pub strokes: Vec<String>,
    pub card: Option<String>,
    pub ver: Option<u32>,
    pub bb: BoxRect,
    pub state: MarkState,
    pub region: Option<MarkRegion>,
    pub hw: Option<String>,
    pub sent_at: i64,
    pub to: Option<Vec<String>>,
    pub blob: bool,
    pub baked: bool,
    pub by: String,
}

/// Canvas background pattern stored in `meta.bg`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasBg {
    #[default]
    Dots,
    Paper,
    Grid,
    None,
}

impl CanvasBg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dots => "dots",
            Self::Paper => "paper",
            Self::Grid => "grid",
            Self::None => "none",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "dots" => Some(Self::Dots),
            "paper" => Some(Self::Paper),
            "grid" => Some(Self::Grid),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// `meta.focus` follow/spotlight target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardFocus {
    pub target: String,
    pub spotlight: bool,
    pub at: i64,
    pub by: String,
}

/// Full-fidelity Yjs `meta` map matching `model.ts` `Meta`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WbMeta {
    pub v: u32,
    pub created: i64,
    pub bg: CanvasBg,
    pub focus: Option<BoardFocus>,
    pub title: Option<String>,
}

impl Default for WbMeta {
    fn default() -> Self {
        Self {
            v: WB_SCHEMA,
            created: 0,
            bg: CanvasBg::Dots,
            focus: None,
            title: None,
        }
    }
}

/// Full-fidelity immutable read of all 7 Yjs whiteboard maps (`model.ts` `Board`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WbBoard {
    pub meta: WbMeta,
    pub cards: BTreeMap<String, WbCard>,
    pub links: BTreeMap<String, WbLink>,
    pub frames: BTreeMap<String, WbFrame>,
    pub ink: BTreeMap<String, WbStroke>,
    pub marks: BTreeMap<String, WbMark>,
    pub aliases: BTreeMap<String, String>,
    /// Reverse index: stroke id -> mark id (`indexMarks`).
    pub mark_of: BTreeMap<String, String>,
}

impl WbBoard {
    /// Rebuild `mark_of` from `marks` (`model.ts` `indexMarks`).
    pub fn index_marks(marks: &BTreeMap<String, WbMark>) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for m in marks.values() {
            for s in &m.strokes {
                out.insert(s.clone(), m.id.clone());
            }
        }
        out
    }

    /// Stroke lifecycle (`fresh` | `sent` | `answered` | `pinned`), matching `model.ts` `lifeOf`.
    pub fn life_of(&self, stroke_id: &str) -> InkLife {
        let Some(mark_id) = self.mark_of.get(stroke_id) else {
            return InkLife::Fresh;
        };
        match self.marks.get(mark_id).map(|m| m.state) {
            Some(MarkState::Sent) => InkLife::Sent,
            Some(MarkState::Answered) => InkLife::Answered,
            Some(MarkState::Pinned) => InkLife::Pinned,
            None => InkLife::Fresh,
        }
    }
}

// ============================================================================
// ULID generator (`canvas/ids.ts` port, zero external deps)
// ============================================================================

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
static ULID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Current Unix epoch time in milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Generate a 26-character Crockford base32 ULID (`ids.ts` `ulid()`).
pub fn ulid() -> String {
    ulid_at(now_ms().max(0) as u64)
}

/// Generate a ULID at explicit millisecond timestamp `ms` (`ids.ts` `ulid(now)`).
pub fn ulid_at(ms: u64) -> String {
    let seq = ULID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    // Mix monotonic counter, subsec nanos, stack address, and timestamp via SplitMix64.
    let addr = (&seq as *const u64 as usize) as u64;
    let hi = splitmix64(seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ nanos ^ addr);
    let lo = splitmix64(hi ^ ms.rotate_left(17) ^ seq.wrapping_add(1));
    let rand80 = (((hi as u128) << 16) ^ (lo as u128)) & ((1u128 << 80) - 1);
    let time48 = (ms as u128) & ((1u128 << 48) - 1);
    let value: u128 = (time48 << 80) | rand80;
    let mut buf = [0u8; 26];
    for (i, slot) in buf.iter_mut().enumerate() {
        let shift = (25 - i) * 5;
        *slot = CROCKFORD[((value >> shift) & 31) as usize];
    }
    String::from_utf8(buf.to_vec()).unwrap_or_default()
}

/// Validate `^[0-9A-HJKMNP-TV-Z]{26}$` (`ids.ts` `isUlid`).
pub fn is_ulid(s: &str) -> bool {
    s.len() == 26 && s.bytes().all(|b| CROCKFORD.contains(&b))
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

// ============================================================================
// Packed stroke binary codec (exact match with `ink/pack.ts` & `wb/pack.rs`)
// ============================================================================

const PACK_STEP: i64 = i16::MAX as i64;

#[inline]
fn quantise_eighth(v: f64) -> i64 {
    (v * 8.0).round() as i64
}

/// Pack `[x, y, pressure (0..1), t_ms]` points into 6-byte LE records relative to `origin`.
pub fn pack_stroke_points(origin: [f64; 2], pts: &[[f64; 4]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pts.len() * 6);
    let (mut px, mut py) = (0i64, 0i64);
    let mut pt: u32 = 0;
    let mut prev: Option<[f64; 4]> = None;

    for (i, &cur) in pts.iter().enumerate() {
        let [x, y, p, t_f] = cur;
        let t = t_f.max(0.0).round() as u32;
        let qx = quantise_eighth(x - origin[0]);
        let qy = quantise_eighth(y - origin[1]);

        if let Some([x0, y0, p0, t0_f]) = prev {
            let max_delta = (qx - px).abs().max((qy - py).abs());
            let steps = (max_delta + PACK_STEP - 1) / PACK_STEP;
            for k in 1..steps {
                let f = k as f64 / steps as f64;
                let ix = quantise_eighth(x0 + (x - x0) * f - origin[0]);
                let iy = quantise_eighth(y0 + (y - y0) * f - origin[1]);
                let ip = p0 + (p - p0) * f;
                let it = (t0_f + (t_f - t0_f) * f).max(0.0).round() as u32;
                push_packed_pt(&mut out, ix - px, iy - py, ip, pack_dt(it, pt));
                px = ix;
                py = iy;
                pt = it;
            }
        }

        let (dx, dy, d) = if i == 0 {
            (qx, qy, 0)
        } else {
            (qx - px, qy - py, pack_dt(t, pt))
        };
        push_packed_pt(&mut out, dx, dy, p, d);
        px = qx;
        py = qy;
        pt = t;
        prev = Some(cur);
    }
    out
}

/// Unpack 6-byte LE stroke bytes into `[x, y, pressure (0..1), t_ms]`.
pub fn unpack_stroke_points(origin: [f64; 2], bytes: &[u8]) -> Vec<[f64; 4]> {
    let mut out = Vec::with_capacity(bytes.len() / 6);
    let (mut sx, mut sy, mut st) = (0i64, 0i64, 0u32);
    for c in bytes.chunks_exact(6) {
        sx += i16::from_le_bytes([c[0], c[1]]) as i64;
        sy += i16::from_le_bytes([c[2], c[3]]) as i64;
        st += c[5] as u32 * 4;
        out.push([
            origin[0] + sx as f64 / 8.0,
            origin[1] + sy as f64 / 8.0,
            c[4] as f64 / 255.0,
            st as f64,
        ]);
    }
    out
}

/// Pack `[x, y, pressure]` points (synthetic 8 ms cadence) into 6-byte LE records.
pub fn pack_simple_points(origin: [f64; 2], pts: &[[f64; 3]]) -> Vec<u8> {
    let with_t: Vec<[f64; 4]> = pts
        .iter()
        .enumerate()
        .map(|(i, &[x, y, p])| [x, y, p, (i as f64) * 8.0])
        .collect();
    pack_stroke_points(origin, &with_t)
}

/// Unpack 6-byte LE stroke bytes into `[x, y, pressure]` for `InkStroke::points`.
pub fn unpack_simple_points(origin: [f64; 2], bytes: &[u8]) -> Vec<[f64; 3]> {
    unpack_stroke_points(origin, bytes)
        .into_iter()
        .map(|[x, y, p, _]| [x, y, p])
        .collect()
}

/// Bounding box `[x, y, w, h]` of `[x, y, pressure]` points padded by `pad`.
pub fn stroke_bbox(pts: &[[f64; 3]], pad: f64) -> BoxRect {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for &[x, y, _] in pts {
        if x < x0 {
            x0 = x;
        }
        if y < y0 {
            y0 = y;
        }
        if x > x1 {
            x1 = x;
        }
        if y > y1 {
            y1 = y;
        }
    }
    if !x0.is_finite() {
        return [0.0, 0.0, 0.0, 0.0];
    }
    [x0 - pad, y0 - pad, (x1 - x0) + 2.0 * pad, (y1 - y0) + 2.0 * pad]
}

fn pack_dt(t: u32, prev: u32) -> u8 {
    ((t.saturating_sub(prev) as f64 / 4.0).round() as u32).min(255) as u8
}

fn push_packed_pt(out: &mut Vec<u8>, dx: i64, dy: i64, p: f64, dt: u8) {
    out.extend_from_slice(&(dx.clamp(-PACK_STEP, PACK_STEP) as i16).to_le_bytes());
    out.extend_from_slice(&(dy.clamp(-PACK_STEP, PACK_STEP) as i16).to_le_bytes());
    out.push((p.clamp(0.0, 1.0) * 255.0).round() as u8);
    out.push(dt);
}

// ============================================================================
// Internal helpers
// ============================================================================

/// True if `s` matches `^#[0-9a-fA-F]{6}$`.
pub fn is_hex_colour(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 7 && b[0] == b'#' && b[1..].iter().all(|c| c.is_ascii_hexdigit())
}

fn nearest_named_colour(hex: &str) -> InkColour {
    let r = u8::from_str_radix(&hex[1..3], 16).unwrap_or(0) as i32;
    let g = u8::from_str_radix(&hex[3..5], 16).unwrap_or(0) as i32;
    let b = u8::from_str_radix(&hex[5..7], 16).unwrap_or(0) as i32;
    let palette = [
        (InkColour::Ink, (30, 30, 34)),
        (InkColour::Red, (220, 62, 66)),
        (InkColour::Blue, (59, 130, 246)),
        (InkColour::Green, (34, 160, 107)),
        (InkColour::Amber, (217, 130, 30)),
        (InkColour::Violet, (139, 92, 246)),
    ];
    palette
        .into_iter()
        .min_by_key(|(_, (pr, pg, pb))| {
            let dr = r - pr;
            let dg = g - pg;
            let db = b - pb;
            dr * dr + dg * dg + db * db
        })
        .map(|(c, _)| c)
        .unwrap_or(InkColour::Ink)
}

/// Detect a fenced diagram body (` ```mermaid\n...\n``` `, `json-render`, `openui`).
pub fn parse_fenced_diagram(body: &str) -> Option<(DiagramLang, String)> {
    let trimmed = body.trim();
    let rest = trimmed.strip_prefix("```")?;
    let (header, after_header) = rest.split_once('\n')?;
    let lang = DiagramLang::from_str(header.trim())?;
    let code = after_header
        .strip_suffix("```")
        .map(|s| s.trim_end_matches('\n'))
        .unwrap_or(after_header);
    Some((lang, code.to_owned()))
}

/// Truncate `s` to at most `max_chars` Unicode scalar values.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// True if string contains ASCII control characters (`0x00..=0x1f` or `0x7f`).
pub fn has_control_chars(s: &str) -> bool {
    s.bytes().any(|b| b <= 0x1f || b == 0x7f)
}
