//! Standalone, content-agnostic tiling workspace layout crate porting
//! `@danfessler/trellis` 0.3.0 (`dist/index.js`, `dist/index.d.ts`, `dist/style.css`)
//! and `@danfessler/trellis-react` 0.3.0 to Rune.
//!
//! # Decoupling invariant
//! This crate depends ONLY on `rune`, `serde`, and `serde_json`. It knows nothing about
//! `theuth`, RPCs, wire types, sessions, sidebars, or tiles. The host application registers
//! opaque view type IDs and supplies a [`ViewRenderer<S>`] implementation to paint each view's
//! content, tab icon, tab-bar accessory, and empty/backdrop/chrome slots.

#![allow(dead_code, unused_imports, unused_variables)]

// Owned by lane `trellis-model`
pub mod builder;
pub mod document;
pub mod model;
pub mod sanitize;
pub mod spatial;
pub mod tree;
pub mod view;

// Owned by lane `trellis-layout-resize`
pub mod layout;
pub mod navigation;
pub mod resize;
pub mod workspace;

// Owned by lane `trellis-tabs`
pub mod menu;
pub mod panel;
pub mod popout_hooks;
pub mod tabs;

// Owned by lane `trellis-dnd`
pub mod dnd;
pub mod drop_overlay;

// Owned by lane `trellis-persist-keys`
pub mod gestures;
pub mod keymap;
pub mod persist;

// Owned by lane `trellis-style-motion`
pub mod motion;
pub mod style;

#[cfg(test)]
mod tests;

// ---------------------------------------------------------------------------
// Public API re-exports matching `@danfessler/trellis/dist/index.d.ts` 1:1
// ---------------------------------------------------------------------------

pub use builder::{
    FloatSpec, LayoutSpec, PanelSpec, SplitSpec, StageSpec, ViewSpec, create_document,
    layout as spec,
};
pub use document::{PanelLocation, empty_document};
pub use gestures::{GestureKeys, default_gesture_keys};
pub use keymap::{Command, Keymap, default_keymap, format_combo};
pub use layout::{Entry, LayoutMetrics, layout_rects};
pub use menu::{BuiltInMenuId, MenuAlign, MenuEntry, MenuItem, MenuRequest, PanelMenuContext};
pub use model::{
    Axis, DetailOptions, Edge, FloatingLayer, FloatingPanel, Framing, HiddenPanel,
    HiddenPanelInfo, LayoutDocument, LayoutNode, MissingTypePolicy, NavigationState, OpenOptions,
    PanelNode, Params, Placement, Point, PopoutRequest, Rect, Region, RestoreTarget, ReusePolicy,
    Size, SplitNode, StageNode, TabOptions, TabbarMode, ViewAllow, ViewGestures, ViewInfo,
    ViewPlacement, ViewRecord, ViewRenderCtx, ViewRenderer, ViewRules, ViewScaling, ViewState,
    ViewTypeDefinition, WorkspaceEvent, WorkspaceOptions, WorkspaceSnapshot,
};
pub use navigation::NavigationMode;
pub use persist::{FileStorage, MemoryStorage, PersistConfig, StorageBackend};
pub use sanitize::sanitize;
pub use style::{MotionPref, ShadowSpec, Theme, ThemeTokens, resolve_tokens, tokens_for_theme};
pub use workspace::{Workspace, WorkspaceAccess, workspace_view, workspace_view_with_tokens};
