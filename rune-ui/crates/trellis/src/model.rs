//! Core data types mirroring `@danfessler/trellis/dist/index.d.ts` 1:1.
//! Owned by lane `trellis-model`.

use std::collections::BTreeMap;

use rune::{Cx, El};
use serde::{Deserialize, Serialize};

use crate::gestures::GestureKeys;
use crate::keymap::Keymap;
use crate::menu::{MenuEntry, MenuRequest, PanelMenuContext};
use crate::navigation::NavigationMode;
use crate::persist::PersistConfig;
use crate::style::{MotionPref, Theme, ThemeTokens};

/// A rectangle. In the document, rects are fractions of their container (`0.0..=1.0`).
/// In screen/layout space, rects are logical points relative to the workspace root.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const UNIT: Self = Self { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };

    #[inline]
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x <= self.x + self.w && p.y >= self.y && p.y <= self.y + self.h
    }

    #[inline]
    pub fn right(&self) -> f64 {
        self.x + self.w
    }

    #[inline]
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }

    #[inline]
    pub fn area(&self) -> f64 {
        self.w * self.h
    }

    #[inline]
    pub fn center(&self) -> Point {
        Point { x: self.x + self.w * 0.5, y: self.y + self.h * 0.5 }
    }

    #[inline]
    pub fn is_finite(&self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.w.is_finite() && self.h.is_finite()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    X,
    Y,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

/// Arbitrary serializable per-view params (`Record<string, unknown>`).
pub type Params = serde_json::Map<String, serde_json::Value>;

/// A weighted row (`Axis::X`) or column (`Axis::Y`) of panels, splits, and at most one stage.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplitNode {
    pub id: String,
    pub axis: Axis,
    /// Relative sizes, normalized to sum to 1.0.
    #[serde(default)]
    pub weights: Vec<f64>,
    #[serde(default)]
    pub children: Vec<LayoutNode>,
}

/// A tab group of one or more views. The unit users drag, dock, and float.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PanelNode {
    pub id: String,
    #[serde(default)]
    pub views: Vec<String>,
    #[serde(default)]
    pub selected: String,
}

/// The primary region. Never collapses; default destination for new views.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StageNode {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child: Option<Box<LayoutNode>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum LayoutNode {
    Split(SplitNode),
    Panel(PanelNode),
    Stage(StageNode),
}

impl LayoutNode {
    #[inline]
    pub fn id(&self) -> &str {
        match self {
            Self::Split(s) => &s.id,
            Self::Panel(p) => &p.id,
            Self::Stage(st) => &st.id,
        }
    }

    #[inline]
    pub fn is_panel(&self) -> bool {
        matches!(self, Self::Panel(_))
    }

    #[inline]
    pub fn is_split(&self) -> bool {
        matches!(self, Self::Split(_))
    }

    #[inline]
    pub fn is_stage(&self) -> bool {
        matches!(self, Self::Stage(_))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FloatingLayer {
    Stage,
    #[default]
    Overlay,
}

/// Ensures standalone `PanelNode` fields inside `FloatingPanel` / `HiddenPanel` serialize with
/// `"kind": "panel"` for 1:1 wire compatibility with `@danfessler/trellis` 0.3.0, while accepting
/// inputs with or without `"kind"` on deserialization.
mod panel_node_tagged {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::PanelNode;

    #[derive(Serialize)]
    struct TaggedPanelRef<'a> {
        kind: &'static str,
        id: &'a str,
        views: &'a [String],
        selected: &'a str,
    }

    #[derive(Deserialize)]
    struct TaggedPanelOwned {
        #[serde(default)]
        kind: Option<String>,
        id: String,
        #[serde(default)]
        views: Vec<String>,
        #[serde(default)]
        selected: String,
    }

    pub fn serialize<S: Serializer>(panel: &PanelNode, serializer: S) -> Result<S::Ok, S::Error> {
        TaggedPanelRef {
            kind: "panel",
            id: &panel.id,
            views: &panel.views,
            selected: &panel.selected,
        }
        .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PanelNode, D::Error> {
        let raw = TaggedPanelOwned::deserialize(deserializer)?;
        if raw.kind.as_deref().is_some_and(|kind| kind != "panel") {
            return Ok(PanelNode {
                id: raw.id,
                views: Vec::new(),
                selected: String::new(),
            });
        }
        Ok(PanelNode {
            id: raw.id,
            views: raw.views,
            selected: raw.selected,
        })
    }
}

fn default_float_rect() -> Rect {
    Rect { x: 0.2, y: 0.2, w: 0.4, h: 0.4 }
}

fn default_float_z() -> u32 {
    1
}

fn default_restore_target() -> RestoreTarget {
    RestoreTarget::Floating {
        rect: Rect { x: 0.2, y: 0.2, w: 0.5, h: 0.5 },
        layer: FloatingLayer::Overlay,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FloatingPanel {
    #[serde(with = "panel_node_tagged")]
    pub panel: PanelNode,
    /// Fractions of the stage (`FloatingLayer::Stage`) or of the workspace (`FloatingLayer::Overlay`).
    #[serde(default = "default_float_rect")]
    pub rect: Rect,
    #[serde(default = "default_float_z")]
    pub z: u32,
    #[serde(default)]
    pub layer: FloatingLayer,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RestoreTarget {
    Floating {
        rect: Rect,
        layer: FloatingLayer,
    },
    Docked {
        beside: String,
        edge: Edge,
        share: f64,
    },
    Tab {
        panel: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HiddenPanel {
    #[serde(with = "panel_node_tagged")]
    pub panel: PanelNode,
    #[serde(default = "default_restore_target")]
    pub restore: RestoreTarget,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ViewRecord {
    #[serde(rename = "type")]
    pub view_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Params>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Framing {
    pub id: String,
    pub name: String,
    pub frame: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavigationState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub framings: Option<Vec<Framing>>,
}

/// The complete, serializable workspace state (`schema: 1`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutDocument {
    pub schema: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<serde_json::Value>,
    #[serde(default)]
    pub root: Option<LayoutNode>,
    #[serde(default)]
    pub floating: Vec<FloatingPanel>,
    #[serde(default)]
    pub hidden: Vec<HiddenPanel>,
    #[serde(default)]
    pub views: BTreeMap<String, ViewRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation: Option<NavigationState>,
}

impl Default for LayoutDocument {
    fn default() -> Self {
        Self {
            schema: 1,
            version: None,
            root: None,
            floating: Vec::new(),
            hidden: Vec::new(),
            views: BTreeMap::new(),
            navigation: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Placement {
    Stage,
    Float,
    Side,
    Tab,
    Beside {
        beside: String,
        edge: Edge,
        share: Option<f64>,
    },
    Into {
        into: String,
        index: Option<usize>,
    },
    FloatAt {
        rect: Rect,
        layer: Option<FloatingLayer>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewAllow {
    pub stage: bool,
    pub side: bool,
    pub floating: bool,
}

impl Default for ViewAllow {
    fn default() -> Self {
        Self { stage: true, side: true, floating: true }
    }
}

impl ViewAllow {
    pub const ALL: Self = Self { stage: true, side: true, floating: true };
    pub const NONE: Self = Self { stage: false, side: false, floating: false };

    #[inline]
    pub fn allows(&self, region: Region) -> bool {
        match region {
            Region::Stage => self.stage,
            Region::Side => self.side,
            Region::Floating => self.floating,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewScaling {
    #[default]
    Interactive,
    Inert,
    Disabled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabbarMode {
    #[default]
    Always,
    Auto,
    Never,
    Overlay,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewGestures {
    #[default]
    Content,
    Workspace,
    Exclusive,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewRules {
    pub placement: Option<Placement>,
    pub allow: ViewAllow,
    pub singleton: bool,
    pub closable: bool,
    pub min_size: Option<Size>,
    pub scaling: ViewScaling,
    pub tabbar: TabbarMode,
}

impl Default for ViewRules {
    fn default() -> Self {
        Self {
            placement: None,
            allow: ViewAllow::default(),
            singleton: false,
            closable: true,
            min_size: None,
            scaling: ViewScaling::default(),
            tabbar: TabbarMode::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ViewTypeDefinition {
    pub id: String,
    pub title: Option<String>,
    pub rules: ViewRules,
    pub gestures: ViewGestures,
    pub class_name: Option<String>,
    pub menu: Vec<MenuEntry>,
}

impl ViewTypeDefinition {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: None,
            rules: ViewRules::default(),
            gestures: ViewGestures::Content,
            class_name: None,
            menu: Vec::new(),
        }
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_rules(mut self, rules: ViewRules) -> Self {
        self.rules = rules;
        self
    }

    pub fn with_gestures(mut self, gestures: ViewGestures) -> Self {
        self.gestures = gestures;
        self
    }

    pub fn with_class_name(mut self, class_name: impl Into<String>) -> Self {
        self.class_name = Some(class_name.into());
        self
    }

    pub fn with_menu(mut self, menu: Vec<MenuEntry>) -> Self {
        self.menu = menu;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewPlacement {
    Docked,
    Stage,
    Floating,
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Stage,
    Side,
    Floating,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ViewBadge {
    Dot,
    Text(String),
    Count(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewState {
    pub visible: bool,
    pub focused: bool,
    pub selected: bool,
    pub placement: ViewPlacement,
    pub interactive: bool,
    pub size: Size,
    pub scale: f64,
    pub title: String,
    pub badge: Option<ViewBadge>,
    pub panel_id: String,
    pub params: Params,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewInfo {
    pub id: String,
    pub view_type: String,
    pub params: Params,
    pub title: String,
    pub panel_id: String,
    pub placement: ViewPlacement,
    pub selected: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReusePolicy {
    #[default]
    None,
    Type,
    Params,
}

#[derive(Clone, Debug, Default)]
pub struct OpenOptions {
    pub params: Option<Params>,
    pub id: Option<String>,
    pub title: Option<String>,
    pub placement: Option<Placement>,
    pub reuse: Option<ReusePolicy>,
    pub focus: Option<bool>,
    pub from: Option<Rect>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MissingTypePolicy {
    #[default]
    Placeholder,
    Drop,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetailOptions {
    pub size: f64,
    pub outline: usize,
}

impl Default for DetailOptions {
    fn default() -> Self {
        Self { size: 48.0, outline: 2 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabOptions {
    pub fill: bool,
    pub inset: f32,
}

impl Default for TabOptions {
    fn default() -> Self {
        Self { fill: false, inset: 4.0 }
    }
}

#[derive(Clone, Debug)]
pub struct WorkspaceOptions {
    pub types: BTreeMap<String, ViewTypeDefinition>,
    /// `None` disables floating panels (`floating: false`).
    pub floating: Option<FloatingLayer>,
    pub navigation: NavigationMode,
    pub motion: MotionPref,
    pub theme: Theme,
    pub tokens: Option<ThemeTokens>,
    pub keymap: Keymap,
    pub gesture_keys: GestureKeys,
    pub persist: Option<PersistConfig>,
    pub tabs: TabOptions,
    pub panel_menu_enabled: bool,
    pub detail: Option<DetailOptions>,
    pub keep_pushed: bool,
    pub on_missing_type: MissingTypePolicy,
    pub label: String,
}

impl Default for WorkspaceOptions {
    fn default() -> Self {
        Self {
            types: BTreeMap::new(),
            floating: Some(FloatingLayer::Overlay),
            navigation: NavigationMode::Focus,
            motion: MotionPref::System,
            theme: Theme::Light,
            tokens: None,
            keymap: Keymap::default(),
            gesture_keys: GestureKeys::default(),
            persist: None,
            tabs: TabOptions::default(),
            panel_menu_enabled: true,
            detail: Some(DetailOptions::default()),
            keep_pushed: true,
            on_missing_type: MissingTypePolicy::Placeholder,
            label: "Workspace".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HiddenPanelInfo {
    pub panel_id: String,
    pub views: Vec<ViewInfo>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceSnapshot {
    pub document: LayoutDocument,
    pub focused_panel: Option<String>,
    pub focused_view: Option<String>,
    pub views: Vec<ViewInfo>,
    pub hidden: Vec<HiddenPanelInfo>,
    pub framed: Option<String>,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub framings: Vec<Framing>,
    pub dragging: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PopoutRequest {
    pub view_id: String,
    pub panel_id: String,
    pub view_type: String,
    pub params: Params,
}

#[derive(Clone, Debug)]
pub enum WorkspaceEvent {
    Change(LayoutDocument),
    Focus(Option<String>),
    Navigate(Option<String>),
    Camera(Rect),
    ViewOpened(String),
    ViewClosed(String),
    TabActivated { panel_id: String, view_id: String },
    PopoutRequested(PopoutRequest),
    MenuRequested(MenuRequest),
}

/// Contextual information passed to the host's [`ViewRenderer`] for every view rendered inside
/// a Trellis panel.
#[derive(Clone, Debug)]
pub struct ViewRenderCtx {
    pub view_id: String,
    pub view_type: String,
    pub panel_id: String,
    pub title: String,
    pub badge: Option<ViewBadge>,
    pub selected: bool,
    pub focused: bool,
    pub visible: bool,
    pub interactive: bool,
    pub placement: ViewPlacement,
    pub single_in_panel: bool,
    pub is_first_panel: bool,
    pub body_rect: Rect,
    pub scale: f64,
    pub titlebar_overlay_height: f32,
    pub titlebar_overlay_inset_end: f32,
    pub params: Params,
}

/// Content-agnostic host rendering trait. The host app implements this once to map opaque
/// Trellis view IDs to Rune `El` trees without `trellis` knowing anything about the host domain.
pub trait ViewRenderer<S: 'static> {
    fn render_content(&self, state: &S, cx: &mut Cx<S>, ctx: &ViewRenderCtx) -> El;

    fn render_tab_icon(&self, _state: &S, _cx: &mut Cx<S>, _ctx: &ViewRenderCtx) -> Option<El> {
        None
    }

    fn render_tab_accessory(
        &self,
        _state: &S,
        _cx: &mut Cx<S>,
        _ctx: &ViewRenderCtx,
    ) -> Option<El> {
        None
    }

    fn render_empty(&self, _state: &S, _cx: &mut Cx<S>) -> Option<El> {
        None
    }

    fn render_stage_empty(&self, _state: &S, _cx: &mut Cx<S>) -> Option<El> {
        None
    }

    fn render_backdrop(&self, _state: &S, _cx: &mut Cx<S>) -> Option<El> {
        None
    }

    fn render_chrome(&self, _state: &S, _cx: &mut Cx<S>) -> Option<El> {
        None
    }

    fn customize_panel_menu(
        &self,
        _state: &S,
        entries: Vec<MenuEntry>,
        _ctx: &PanelMenuContext,
    ) -> Vec<MenuEntry> {
        entries
    }
}
