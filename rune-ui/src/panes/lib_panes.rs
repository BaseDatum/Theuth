//! Port of `crates/desktop/ui/src/lib/panes.ts` (2,891 lines):
//! theuth layout store wrapping `trellis::Workspace`, Space layout memory (`theuth.panes`,
//! `theuth.workspaces`, `theuth.workspaceLayouts.v2`), same-kind MRU tab grouping (`group_view`),
//! sidebar drag-to-split/tab (`target_at`, `zone`), closed-tile undo stack (`CLOSED_MAX = 10`),
//! web view placement, `serialize_layout`, and `apply_layout_op`.
//! Owned by lane `panes-adapter-core`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rune::{KeyEvent, Tx};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use trellis::{
    Command, Edge, Keymap, LayoutDocument, LayoutNode, MissingTypePolicy, NavigationMode,
    OpenOptions, PanelNode, Params, Placement, Point, Rect, SplitNode, StorageBackend, ViewRecord,
    Workspace, WorkspaceEvent, WorkspaceOptions,
};

use crate::app::{Route, State};
use crate::new_chat::pickers::MAIN_ID;
use crate::panes::{
    CHAT_TYPE, CLOSED_MAX, ClosedTile, DRAFT_TYPE, DragPayload, DropEdge, DropPlacement,
    INSET_TARGET, LeafId, PopoutTarget, STORAGE_KEY, SidebarDragState, SidebarDragTarget,
    TileKind, TileRecord, WEB_TYPE, WORKSPACE_LAYOUTS_V2_KEY, WORKSPACES_STORAGE_KEY,
    WorkspaceSpaceRecord, lib_layout_agent, lib_tile_arrival, lib_tile_shell, lib_tiles, pane_leaf,
};

/// Edge band share for sidebar drag-to-split vs center tabbing (`BAND = 0.25` in `lib/panes.ts`).
pub const DRAG_EDGE_BAND: f64 = 0.25;

/// Default Space / workspace identifier matching `DEFAULT_WORKSPACE_ID = 'main'` in `lib/panes.ts`.
pub const DEFAULT_WORKSPACE_ID: &str = "main";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanePlacement {
    Beside,
    Left,
    Right,
    Top,
    Bottom,
    Tab,
    Replace,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum LayoutOp {
    OpenView {
        path: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        placement: Option<PanePlacement>,
        #[serde(default)]
        calling_session: Option<String>,
    },
    Close {
        pane_id: String,
    },
    Focus {
        pane_id: String,
    },
    Move {
        pane_id: String,
        target_pane_id: String,
        edge: PanePlacement,
    },
    Resize {
        pane_id: String,
        share: f64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayoutCommandAnswer {
    pub ok: bool,
    pub error: Option<String>,
    pub layout: Value,
}

// ---------------------------------------------------------------------------
// Module-level runtime bookkeeping (non-persistent per-view MRU ticks & slots)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RuntimeBookkeeping {
    /// Monotonic MRU clock per leaf ID (mirrors `used` map in `lib/panes.ts`).
    used: HashMap<LeafId, u64>,
    /// Last known `(panel_id, index, title, view_type, params)` per leaf so user-initiated
    /// Trellis closes (tab `×`, `⌥⌘W`) can record accurate `ClosedTile` entries.
    slots: HashMap<LeafId, LeafSlotSnapshot>,
    /// Leaves currently being closed programmatically with `remember = false`.
    unrecorded: HashSet<LeafId>,
    /// True during layout-induced closes (`by_layout = true`, e.g. mobile collapse).
    relayout: bool,
    /// Optional remembered route session restored from a space switch.
    restored_route_session: Option<String>,
    /// Set to `true` once the user mutates panes so late async disk hydration never clobbers
    /// an already-populated workspace.
    user_mutated: bool,
    /// Monotonic token incremented on each async hydration start so stale callbacks drop cleanly.
    hydration_gen: u64,
    /// Tracks whether a tile arrival pulse was active on the previous `poll` so the final
    /// settling tick commits once and then stays idle.
    arrivals_active: bool,
}

#[derive(Clone, Debug)]
struct LeafSlotSnapshot {
    panel_id: String,
    index: usize,
    title: String,
    view_type: String,
    params: Params,
}

static MRU_CLOCK: AtomicU64 = AtomicU64::new(1);
static DRAFT_SEQ: AtomicU64 = AtomicU64::new(1);

fn runtime() -> &'static Mutex<RuntimeBookkeeping> {
    static RT: OnceLock<Mutex<RuntimeBookkeeping>> = OnceLock::new();
    RT.get_or_init(|| Mutex::new(RuntimeBookkeeping::default()))
}

fn mark_user_mutated() {
    if let Ok(mut rt) = runtime().lock() {
        rt.user_mutated = true;
    }
}

#[cfg(test)]
pub fn reset_runtime_bookkeeping() {
    if let Ok(mut rt) = runtime().lock() {
        rt.used.clear();
        rt.slots.clear();
        rt.unrecorded.clear();
        rt.relayout = false;
        rt.restored_route_session = None;
        rt.user_mutated = false;
        rt.hydration_gen = rt.hydration_gen.wrapping_add(1);
        rt.arrivals_active = false;
    }
}

// ---------------------------------------------------------------------------
// Leaf classification & ID helpers
// ---------------------------------------------------------------------------

pub fn is_draft(leaf: &str) -> bool {
    leaf.starts_with("draft:")
}

pub fn is_tile(leaf: &str) -> bool {
    leaf.starts_with("tile:")
}

pub fn is_web(leaf: &str) -> bool {
    leaf.starts_with("web:")
}

/// True for non-chat frame views (`web:*` and `tile:*`). Frames can be selected, NEVER focused.
pub fn is_frame(leaf: &str) -> bool {
    is_web(leaf) || is_tile(leaf)
}

pub fn tile_leaf(tile_id: &str) -> LeafId {
    format!("tile:{tile_id}")
}

pub fn tile_of(leaf: &str) -> Option<&str> {
    leaf.strip_prefix("tile:")
}

pub fn web_leaf(web_id: &str) -> LeafId {
    format!("web:{web_id}")
}

pub fn web_id(leaf: &str) -> Option<&str> {
    leaf.strip_prefix("web:")
}

/// Mint a fresh unique draft leaf ID (`draft:<n>`).
pub fn new_draft_id() -> LeafId {
    let n = DRAFT_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("draft:{n}")
}

/// Normalize a route path for deterministic `view` tile keying (`normalizeViewPath` in `panes.ts`).
pub fn normalize_view_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return "/".to_owned();
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    };
    match with_slash.find(['?', '#']) {
        Some(idx) => {
            let head = &with_slash[..idx];
            let tail = &with_slash[idx..];
            let clean = if head.len() > 1 && head.ends_with('/') {
                &head[..head.len() - 1]
            } else {
                head
            };
            format!("{clean}{tail}")
        }
        None => {
            if with_slash.len() > 1 && with_slash.ends_with('/') {
                with_slash[..with_slash.len() - 1].to_owned()
            } else {
                with_slash
            }
        }
    }
}

/// Build standard `Params` for a chat view (`{ session }`).
pub fn chat_params(session: &str) -> Params {
    let mut m = Map::new();
    m.insert("session".to_owned(), Value::String(session.to_owned()));
    m
}

/// Build standard `Params` for a draft view (`{}`).
pub fn draft_params(project: Option<&str>) -> Params {
    let mut m = Map::new();
    if let Some(p) = project.filter(|s| !s.is_empty()) {
        m.insert("project".to_owned(), Value::String(p.to_owned()));
    }
    m
}

/// Build standard `Params` for a web view (`{ id }`).
pub fn web_params(id: &str) -> Params {
    let mut m = Map::new();
    m.insert("id".to_owned(), Value::String(id.to_owned()));
    m
}

/// Owner chat/draft session of `leaf`, matching `ownerOf(leaf, record)` in `lib/panes.ts`.
pub fn owner_of(leaf: &str, record: Option<&ViewRecord>) -> String {
    if is_tile(leaf) {
        if let Some(sess) = record
            .and_then(|r| r.params.as_ref())
            .and_then(|p| p.get("session"))
            .and_then(|v| v.as_str())
        {
            return sess.to_owned();
        }
        if let Some(tid) = tile_of(leaf)
            && let Some(raw_sess) = tid.split(':').nth(1)
        {
            return lib_tiles::decode_uri_component(raw_sess);
        }
        return String::new();
    }
    if is_web(leaf) {
        return record
            .and_then(|r| r.params.as_ref())
            .and_then(|p| p.get("session"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
    }
    leaf.to_owned()
}

/// Return all non-frame (chat or draft) leaves currently laid out.
pub fn chat_leaves(s: &State) -> Vec<LeafId> {
    s.panes
        .leaves
        .iter()
        .filter(|l| !is_frame(l))
        .cloned()
        .collect()
}

/// Return the active pane leaf for sidebar tab opening (`activePaneLeaf` in `lib/panes.ts`).
pub fn active_pane_leaf(s: &State) -> Option<LeafId> {
    if s.panes.leaves.is_empty() {
        return None;
    }
    if let Some(ref sel) = s.panes.selected
        && s.panes.leaves.contains(sel)
    {
        return Some(sel.clone());
    }
    if let Some(ref foc) = s.panes.focused
        && s.panes.leaves.contains(foc)
    {
        return Some(foc.clone());
    }
    s.panes.leaves.first().cloned()
}

// ---------------------------------------------------------------------------
// Workspace configuration & pure tree helpers
// ---------------------------------------------------------------------------

/// Build theuth's exact `trellis::WorkspaceOptions`:
/// - `floating: None` (`floating: false`)
/// - `navigation: NavigationMode::Focus`
/// - `keymap: { FrameToggle: "Mod+Alt+Enter" }`
/// - `on_missing_type: MissingTypePolicy::Drop`
/// - registers `"chat"`, `"draft"`, `"web"`, and all 24 `"tile:<kind>"` + kebab aliases.
pub fn theuth_workspace_options() -> WorkspaceOptions {
    let mut keymap = Keymap::new();
    keymap.insert(Command::FrameToggle, Some("Mod+Alt+Enter".into()));

    let mut opts = WorkspaceOptions {
        floating: None,
        navigation: NavigationMode::Focus,
        keymap,
        tokens: Some(crate::theme_kit::trellis_tokens(
            crate::theme::tok_for(false),
            false,
        )),
        on_missing_type: MissingTypePolicy::Drop,
        label: "Panes".into(),
        ..WorkspaceOptions::default()
    };
    pane_leaf::register_theuth_view_types(&mut opts);
    opts
}

/// Depth-first list of docked panels in `node` (matches `panels()` in `lib/panes.ts`).
pub fn panels_of_node<'a>(node: Option<&'a LayoutNode>) -> Vec<&'a PanelNode> {
    let mut out = Vec::new();
    fn walk<'a>(n: &'a LayoutNode, out: &mut Vec<&'a PanelNode>) {
        match n {
            LayoutNode::Panel(p) => out.push(p),
            LayoutNode::Split(s) => {
                for child in &s.children {
                    walk(child, out);
                }
            }
            LayoutNode::Stage(st) => {
                if let Some(ref child) = st.child {
                    walk(child, out);
                }
            }
        }
    }
    if let Some(root) = node {
        walk(root, &mut out);
    }
    out
}

/// Find the docked [`PanelNode`] containing `leaf`.
pub fn panel_of_leaf<'a>(node: Option<&'a LayoutNode>, leaf: &str) -> Option<&'a PanelNode> {
    panels_of_node(node)
        .into_iter()
        .find(|p| p.views.iter().any(|v| v == leaf))
}

/// Find a docked [`PanelNode`] by its `panel_id`.
pub fn panel_by_id<'a>(node: Option<&'a LayoutNode>, panel_id: &str) -> Option<&'a PanelNode> {
    panels_of_node(node)
        .into_iter()
        .find(|p| p.id == panel_id)
}

/// Every docked view ID in visual tree order (`order(doc)` in `lib/panes.ts`).
pub fn order_of_doc(doc: &LayoutDocument) -> Vec<LeafId> {
    let mut out = Vec::new();
    for panel in panels_of_node(doc.root.as_ref()) {
        for v in &panel.views {
            if doc.views.contains_key(v) {
                out.push(v.clone());
            }
        }
    }
    out
}

/// Compute the top-leftmost docked panel ID strictly via `trellis::layout_rects` so ONLY the
/// panel touching the top-left corner reserves macOS traffic-light `corner_pad_left` and renders
/// `SidebarToggle`.
pub fn first_panel_id_of_doc(doc: &LayoutDocument) -> Option<String> {
    let root = doc.root.as_ref()?;
    let rects = trellis::layout_rects(Some(root), None);
    let mut best: Option<(&str, f64, f64)> = None;
    for (id, entry) in &rects {
        if !entry.node.is_panel() {
            continue;
        }
        let x = entry.rect.x;
        let y = entry.rect.y;
        let better = match best {
            None => true,
            Some((_, bx, by)) => {
                // Strictly prefer top-leftmost panel: smallest (x + y), breaking ties by y then x.
                let sum = x + y;
                let bsum = bx + by;
                if (sum - bsum).abs() > 1e-6 {
                    sum < bsum
                } else if (y - by).abs() > 1e-6 {
                    y < by
                } else {
                    x < bx
                }
            }
        };
        if better {
            best = Some((id.as_str(), x, y));
        }
    }
    best.map(|(id, _, _)| id.to_owned())
        .or_else(|| panels_of_node(Some(root)).first().map(|p| p.id.clone()))
}

/// Selected (or first) leaf inside the top-leftmost docked panel.
pub fn first_leaf_of_doc(doc: &LayoutDocument) -> Option<LeafId> {
    let pid = first_panel_id_of_doc(doc)?;
    let panel = panel_by_id(doc.root.as_ref(), &pid)?;
    if !panel.selected.is_empty() && panel.views.contains(&panel.selected) {
        Some(panel.selected.clone())
    } else {
        panel.views.first().cloned()
    }
}

/// Record MRU usage of `leaf` and update `State::panes.last_panel_by_kind`.
pub fn touch_leaf(s: &mut State, leaf: &str) {
    let tick = MRU_CLOCK.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut rt) = runtime().lock() {
        rt.used.insert(leaf.to_owned(), tick);
    }
    let doc = s.panes.ws.get_document();
    if let Some(rec) = doc.views.get(leaf)
        && let Some(panel) = panel_of_leaf(doc.root.as_ref(), leaf)
    {
        s.panes
            .last_panel_by_kind
            .insert(rec.view_type.clone(), panel.id.clone());
    }
}

fn leaf_mru_tick(leaf: &str) -> u64 {
    runtime()
        .lock()
        .ok()
        .and_then(|rt| rt.used.get(leaf).copied())
        .unwrap_or(0)
}

/// Record current per-leaf panel/index/title snapshots so user-driven closes can populate
/// `closed_stack` accurately.
fn snapshot_slots(doc: &LayoutDocument, ws: &Workspace) {
    if let Ok(mut rt) = runtime().lock() {
        for panel in panels_of_node(doc.root.as_ref()) {
            for (index, leaf) in panel.views.iter().enumerate() {
                if let Some(rec) = doc.views.get(leaf) {
                    let live_title = ws
                        .view_info(leaf)
                        .map(|v| v.title)
                        .filter(|t| !t.is_empty())
                        .or_else(|| rec.title.clone())
                        .unwrap_or_default();
                    rt.slots.insert(
                        leaf.clone(),
                        LeafSlotSnapshot {
                            panel_id: panel.id.clone(),
                            index,
                            title: live_title,
                            view_type: rec.view_type.clone(),
                            params: rec.params.clone().unwrap_or_default(),
                        },
                    );
                }
            }
        }
    }
}

/// Non-blocking file-backed [`StorageBackend`] with an in-memory read cache.
///
/// - `get_item` reads strictly from memory (0 disk I/O on the UI thread).
/// - `set_item` updates memory and dispatches an atomic off-thread write via
///   [`crate::bg::write_file_atomic`].
/// - `remove_item` removes from memory and dispatches an off-thread delete via
///   [`crate::bg::remove_file`].
/// - File paths are resolved through [`trellis::FileStorage::path_for_key`] to preserve the
///   exact on-disk filename encoding in `~/.config/theuth/rune-panes/`.
#[derive(Clone)]
struct BgFileStorage {
    fs: trellis::FileStorage,
    cache: Arc<Mutex<HashMap<String, String>>>,
}

impl BgFileStorage {
    fn new(dir: PathBuf) -> Self {
        Self {
            fs: trellis::FileStorage::new(dir),
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn path_for_key(&self, key: &str) -> PathBuf {
        self.fs.path_for_key(key)
    }

    /// Seed an entry loaded asynchronously from disk into the memory cache without writing back
    /// to disk and without overwriting a newer in-memory value.
    fn seed_if_absent(&self, key: &str, value: String) {
        let mut guard = match self.cache.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.entry(key.to_owned()).or_insert(value);
    }
}

impl StorageBackend for BgFileStorage {
    fn get_item(&self, key: &str) -> Option<String> {
        let guard = match self.cache.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.get(key).cloned()
    }

    fn set_item(&mut self, key: &str, value: &str) {
        {
            let mut guard = match self.cache.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.insert(key.to_owned(), value.to_owned());
        }
        if !rune::is_headless() {
            let path = self.fs.path_for_key(key);
            crate::bg::write_file_atomic(path, value.as_bytes().to_vec());
        }
    }

    fn remove_item(&mut self, key: &str) {
        {
            let mut guard = match self.cache.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.remove(key);
        }
        if !rune::is_headless() {
            let path = self.fs.path_for_key(key);
            crate::bg::remove_file(path);
        }
    }
}

/// Configure `State::panes.ws` with theuth's options, preserving any already-attached storage
/// backend (useful in tests that attach `MemoryStorage` before calling `start`).
pub fn configure_workspace(s: &mut State, initial: Option<LayoutDocument>) {
    let existing_storage = s.panes.ws.storage.take();
    let opts = theuth_workspace_options();
    let mut ws = Workspace::new(opts, initial);
    if let Some(storage) = existing_storage {
        ws.storage = Some(storage);
    } else if !rune::is_headless() {
        if let Some(dir) = default_storage_dir() {
            ws.storage = Some(Box::new(BgFileStorage::new(dir)));
        }
    }
    ws.first_panel_start_inset = lib_tile_shell::corner_tab_inset(s);
    s.panes.ws = ws;
    mirror_from_workspace(s);
}

fn default_storage_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| {
        PathBuf::from(h)
            .join(".config")
            .join("theuth")
            .join("rune-panes")
    })
}

fn apply_hydrated_active_layout(s: &mut State) {
    if let Some(layout) = active_workspace_layout(s) {
        let prepared = prepare_stored(layout, &s.panes.ws.options.types);
        s.panes.ws.set_document(prepared, false);
        let _ = s.panes.ws.drain_events();
        mirror_from_workspace(s);
        if let Some(active) = s
            .panes
            .spaces
            .iter()
            .find(|sp| sp.id == s.panes.active_space_id)
            .cloned()
        {
            apply_space_focus_selection(s, &active);
            let _ = s.panes.ws.drain_events();
        }
        let chat_leaves: Vec<String> = s
            .panes
            .leaves
            .iter()
            .filter(|leaf| !is_draft(leaf) && !is_tile(leaf) && !is_web(leaf))
            .cloned()
            .collect();
        for sid in chat_leaves {
            crate::session::ensure_loaded(s, &sid);
        }
    }
}

fn hydration_superseded(s: &State, generation: u64) -> bool {
    if !s.panes.leaves.is_empty() || s.panes.ws.get_document().root.is_some() {
        return true;
    }
    runtime()
        .lock()
        .ok()
        .is_none_or(|rt| rt.hydration_gen != generation || rt.user_mutated)
}

fn hydrate_v2_from_bytes(s: &mut State, storage: &BgFileStorage, bytes: Vec<u8>) -> bool {
    let Ok(raw) = String::from_utf8(bytes) else {
        return false;
    };
    let Ok(v2) = serde_json::from_str::<PersistedWorkspacesV2>(&raw) else {
        return false;
    };
    if v2.spaces.is_empty() {
        return false;
    }
    storage.seed_if_absent(WORKSPACE_LAYOUTS_V2_KEY, raw);
    s.panes.spaces = v2.spaces;
    s.panes.active_space_id = v2.active_space_id;
    ensure_default_space(s);
    apply_hydrated_active_layout(s);
    true
}

fn hydrate_legacy_ws_from_bytes(s: &mut State, storage: &BgFileStorage, bytes: Vec<u8>) -> bool {
    let Ok(raw) = String::from_utf8(bytes) else {
        return false;
    };
    let Ok(spaces) = serde_json::from_str::<Vec<WorkspaceSpaceRecord>>(&raw) else {
        return false;
    };
    if spaces.is_empty() {
        return false;
    }
    storage.seed_if_absent(WORKSPACES_STORAGE_KEY, raw);
    s.panes.spaces = spaces;
    ensure_default_space(s);
    apply_hydrated_active_layout(s);
    true
}

fn hydrate_legacy_panes_from_bytes(s: &mut State, storage: &BgFileStorage, bytes: Vec<u8>) -> bool {
    let Ok(raw) = String::from_utf8(bytes) else {
        return false;
    };
    let Some(doc) = parse_stored_document(&raw, &s.panes.ws.options.types) else {
        return false;
    };
    storage.seed_if_absent(STORAGE_KEY, raw);
    ensure_default_space(s);
    if let Some(main) = s.panes.spaces.first_mut() {
        main.layout = Some(doc);
    }
    apply_hydrated_active_layout(s);
    true
}

fn start_async_hydration(storage: BgFileStorage, generation: u64) {
    let path_v2 = storage.path_for_key(WORKSPACE_LAYOUTS_V2_KEY);
    let st_v2 = storage.clone();
    crate::bg::read_file_then(path_v2, move |s, res, tx| {
        if hydration_superseded(s, generation) {
            return;
        }
        if let Ok(bytes) = res
            && hydrate_v2_from_bytes(s, &st_v2, bytes)
        {
            tx.instant();
            return;
        }
        let path_ws = st_v2.path_for_key(WORKSPACES_STORAGE_KEY);
        let st_ws = st_v2.clone();
        crate::bg::read_file_then(path_ws, move |s, res, tx| {
            if hydration_superseded(s, generation) {
                return;
            }
            if let Ok(bytes) = res
                && hydrate_legacy_ws_from_bytes(s, &st_ws, bytes)
            {
                tx.instant();
                return;
            }
            let path_panes = st_ws.path_for_key(STORAGE_KEY);
            let st_panes = st_ws.clone();
            crate::bg::read_file_then(path_panes, move |s, res, tx| {
                if hydration_superseded(s, generation) {
                    return;
                }
                if let Ok(bytes) = res
                    && hydrate_legacy_panes_from_bytes(s, &st_panes, bytes)
                {
                    tx.instant();
                }
            });
        });
    });
}

/// Arm `PANES_SPRING` / `PANES_ARRIVAL` wakes whenever a pane mutation starts a Trellis
/// transition or tile arrival pulse.
pub(crate) fn arm_active_wakes(s: &State, tx: &mut Tx) {
    if rune::is_headless() {
        return;
    }
    if s.panes.ws.is_moving() || !s.panes.ws.settled {
        tx.wake_after_key(crate::bg::wake_keys::PANES_SPRING, Duration::from_millis(16));
    }
    let unix_ms = crate::composer_meta::money::now_ms() as f64;
    if lib_tile_arrival::tick_arrivals(s, unix_ms) {
        if let Ok(mut rt) = runtime().lock() {
            rt.arrivals_active = true;
        }
        tx.wake_after_key(
            crate::bg::wake_keys::PANES_ARRIVAL,
            Duration::from_millis(16),
        );
    }
}

// ---------------------------------------------------------------------------
// Lifecycle hooks (`start`, `poll`, `on_key`)
// ---------------------------------------------------------------------------

pub fn start(s: &mut State) {
    let had_custom_storage = s.panes.ws.storage.is_some();
    configure_workspace(s, None);

    if had_custom_storage {
        // Tests and callers supplying an in-memory StorageBackend hydrate synchronously.
        hydrate_workspaces(s);
        apply_hydrated_active_layout(s);
        return;
    }

    ensure_default_space(s);
    if rune::is_headless() {
        return;
    }

    let Some(dir) = default_storage_dir() else {
        return;
    };
    let bg_storage = BgFileStorage::new(dir);
    s.panes.ws.storage = Some(Box::new(bg_storage.clone()));

    let generation = if let Ok(mut rt) = runtime().lock() {
        rt.user_mutated = false;
        rt.hydration_gen = rt.hydration_gen.wrapping_add(1);
        rt.hydration_gen
    } else {
        0
    };

    start_async_hydration(bg_storage, generation);
}

pub fn poll(s: &mut State, now_secs: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    // Keep first-panel traffic-light start inset synced with live sidebar state.
    let target_inset = lib_tile_shell::corner_tab_inset(s);
    if (s.panes.ws.first_panel_start_inset - target_inset).abs() > 0.01 {
        s.panes.ws.first_panel_start_inset = target_inset;
        changed = true;
    }

    // Advance Trellis springs/tweens/compacting (Rune passes monotonic seconds; Trellis expects ms).
    let ws_was_moving = s.panes.ws.is_moving() || !s.panes.ws.settled;
    let ws_tick_active = s.panes.ws.tick(now_secs * 1000.0);
    let ws_moving_after_tick = s.panes.ws.is_moving() || !s.panes.ws.settled;
    if ws_was_moving || ws_moving_after_tick {
        changed = true;
    }

    // Drain and process workspace events emitted by clicks, drags, tab switches, or closes.
    if process_workspace_events(s, tx) {
        changed = true;
    }

    // Apply any deferred pending drop once workspace is ready.
    if s.panes.pending_drop.is_some() {
        if let Some((payload, placement)) = s.panes.pending_drop.take() {
            place_payload(s, &placement.target, payload, placement.edge, tx);
            changed = true;
        }
    }

    // Arm keyed wakes ONLY while springs/tweens or debounced persists are active; cancel on settle.
    let ws_moving = s.panes.ws.is_moving() || !s.panes.ws.settled;
    let ws_persist_pending = ws_tick_active && !ws_moving;
    if ws_moving && !rune::is_headless() {
        tx.wake_after_key(crate::bg::wake_keys::PANES_SPRING, Duration::from_millis(16));
    } else {
        tx.cancel_wake(crate::bg::wake_keys::PANES_SPRING);
    }
    if ws_persist_pending && !rune::is_headless() {
        tx.wake_after_key(
            crate::bg::wake_keys::PANES_PERSIST,
            Duration::from_millis(120),
        );
    } else {
        tx.cancel_wake(crate::bg::wake_keys::PANES_PERSIST);
    }

    // Tick tile arrival pulse animation only while an arrival is active (`mark_arrived` records Unix ms).
    let unix_ms = crate::composer_meta::money::now_ms() as f64;
    let arrivals_now = lib_tile_arrival::tick_arrivals(s, unix_ms);
    let arrivals_was_active = if let Ok(mut rt) = runtime().lock() {
        let prev = rt.arrivals_active;
        rt.arrivals_active = arrivals_now;
        prev
    } else {
        false
    };
    if arrivals_now {
        changed = true;
        if !rune::is_headless() {
            tx.wake_after_key(
                crate::bg::wake_keys::PANES_ARRIVAL,
                Duration::from_millis(16),
            );
        }
    } else {
        if arrivals_was_active {
            changed = true;
        }
        tx.cancel_wake(crate::bg::wake_keys::PANES_ARRIVAL);
    }

    changed
}

pub fn on_key(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    // ⌘⇧T: reopen most recently closed tile tab.
    if key.is_command('t') && key.mods.shift && !key.mods.alt && !tx.text_focused() {
        if reopen_closed(s, None).is_some() {
            arm_active_wakes(s, tx);
            return true;
        }
    }

    // ⌥⌘W: close focused/selected pane with theuth close hooks & focus continuity.
    if key.is_command('w') && key.mods.alt && !key.mods.shift && !tx.text_focused() {
        if close_focused_view(s) {
            arm_active_wakes(s, tx);
            return true;
        }
    }

    // Delegate remaining Trellis hotkeys (`Mod+Alt+Enter`, `F6`, `Mod+Alt+[`/`]`, etc.).
    let handled = s.panes.ws.handle_key(key, tx.text_focused());
    if handled {
        process_workspace_events(s, tx);
        arm_active_wakes(s, tx);
    }
    handled
}

/// Process all queued [`WorkspaceEvent`]s drained from `s.panes.ws`.
pub fn process_workspace_events(s: &mut State, tx: &mut Tx) -> bool {
    let events = s.panes.ws.drain_events();
    if events.is_empty() {
        return false;
    }

    let mut changed = false;
    for ev in events {
        changed = true;
        match ev {
            WorkspaceEvent::Change(_doc) => {
                mark_user_mutated();
                mirror_from_workspace(s);
                if !s.panes.space_switch_in_flight && !s.panes.ws.dragger.active() {
                    save_active_workspace_layout(s);
                }
            }
            WorkspaceEvent::Focus(Some(view_id)) => {
                picked(s, &view_id, tx);
            }
            WorkspaceEvent::Focus(None) => {
                mirror_from_workspace(s);
            }
            WorkspaceEvent::TabActivated { view_id, .. } => {
                touch_leaf(s, &view_id);
                picked(s, &view_id, tx);
            }
            WorkspaceEvent::ViewOpened(view_id) => {
                mark_user_mutated();
                touch_leaf(s, &view_id);
                mirror_from_workspace(s);
            }
            WorkspaceEvent::ViewClosed(view_id) => {
                mark_user_mutated();
                handle_workspace_view_closed(s, &view_id, tx);
            }
            WorkspaceEvent::PopoutRequested(req) => {
                mark_user_mutated();
                handle_popout_request(s, &req.view_id, tx);
            }
            WorkspaceEvent::Navigate(_) | WorkspaceEvent::Camera(_) | WorkspaceEvent::MenuRequested(_) => {}
        }
    }
    changed
}

fn handle_workspace_view_closed(s: &mut State, leaf: &str, tx: &mut Tx) {
    let (slot, was_unrecorded, is_relayout) = if let Ok(mut rt) = runtime().lock() {
        let slot = rt.slots.remove(leaf);
        let unrec = rt.unrecorded.remove(leaf);
        let rel = rt.relayout;
        (slot, unrec, rel)
    } else {
        (None, false, false)
    };

    if !is_relayout && !s.panes.space_switch_in_flight {
        let mut gone_for_good = false;
        if let Some(tid) = tile_of(leaf) {
            if let Some(tile) = s.panes.tiles.get(tid).cloned() {
                if lib_tile_shell::ends_shell_on_close(&tile) {
                    lib_tile_shell::handle_tile_closed(s, &tile);
                    gone_for_good = true;
                }
            }
        }
        if !was_unrecorded && !gone_for_good && is_tile(leaf) {
            if let Some(slot) = slot {
                push_closed_tile(
                    s,
                    ClosedTile {
                        leaf: leaf.to_owned(),
                        view_type: slot.view_type,
                        params: slot.params,
                        title: slot.title,
                        panel_id: slot.panel_id,
                        index: slot.index,
                    },
                );
            }
        }
    }

    let prev_focused = s.panes.focused.clone();
    mirror_from_workspace(s);

    // If the focused chat was closed and a new chat became focused, move the app route to it.
    if prev_focused.as_deref() == Some(leaf) {
        if let Some(ref next) = s.panes.focused
            && !is_draft(next)
            && !is_frame(next)
            && s.route != Route::Session(next.clone())
        {
            crate::app::navigate(s, Route::Session(next.clone()), tx);
        }
    }

    if !s.panes.space_switch_in_flight && !is_relayout {
        save_active_workspace_layout(s);
    }
}

fn handle_popout_request(s: &mut State, leaf: &str, tx: &mut Tx) {
    if let Some(wid) = web_id(leaf) {
        let entry = s.panes.web_views.get(wid).cloned();
        let target = PopoutTarget::Web {
            id: wid.to_owned(),
            url: entry.as_ref().map(|e| e.url.clone()).unwrap_or_default(),
            title: entry
                .as_ref()
                .map(|e| e.title.clone())
                .unwrap_or_else(|| wid.to_owned()),
        };
        crate::panes::lib_popout::open_popout(s, target, tx);
        close_leaves(s, &[leaf.to_owned()], false, false);
    } else if let Some(tid) = tile_of(leaf) {
        if let Some(tile) = s.panes.tiles.get(tid)
            && let Some(path) = tile.props.get("path").and_then(|v| v.as_str())
            && let Some(term_id) = lib_tile_shell::terminal_of_path(path)
        {
            lib_tile_shell::keep_shell_on_close(&term_id);
        }
        crate::panes::lib_popout::open_popout(s, PopoutTarget::Tile(tid.to_owned()), tx);
        close_leaves(s, &[leaf.to_owned()], false, false);
    } else if !is_draft(leaf) {
        crate::panes::lib_popout::open_popout(s, PopoutTarget::Session(leaf.to_owned()), tx);
        close_leaves(s, &[leaf.to_owned()], false, false);
    }
}

/// Handle custom Trellis panel menu actions registered by `panes::customize_panel_menu`.
pub fn execute_custom_menu_action(s: &mut State, custom: &str, tx: &mut Tx) -> bool {
    if let Some(leaf) = custom.strip_prefix("reopen:") {
        let target = if leaf.is_empty() { None } else { Some(leaf) };
        return reopen_closed(s, target).is_some();
    }
    if let Some(leaf) = custom.strip_prefix("popout:") {
        handle_popout_request(s, leaf, tx);
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Selection, focus, mirroring, and chat routing
// ---------------------------------------------------------------------------

/// Mirror `leaves`, `first`, `focused`, and `selected` from `s.panes.ws`, enforcing the
/// standing invariant that `focused` is NEVER a frame (`web:*` or `tile:*`).
pub fn mirror_from_workspace(s: &mut State) {
    let doc = s.panes.ws.get_document();
    let leaves = order_of_doc(&doc);
    let first = first_leaf_of_doc(&doc);

    snapshot_slots(&doc, &s.panes.ws);

    s.panes.leaves = leaves;
    s.panes.first = first;

    // Enforce invariant: `focused` is always a laid-out non-frame (chat or draft) or `None`.
    let focused_valid = s
        .panes
        .focused
        .as_ref()
        .is_some_and(|f| !is_frame(f) && s.panes.leaves.contains(f));
    if !focused_valid {
        s.panes.focused = s
            .panes
            .leaves
            .iter()
            .find(|l| !is_frame(l))
            .cloned();
    }

    // `selected` can be any laid-out leaf (chat, draft, web, or tile), or `None`.
    // Matches `lib/panes.ts`: "A stale value (no longer laid out) counts as none."
    if s.panes
        .selected
        .as_ref()
        .is_some_and(|sel| !s.panes.leaves.contains(sel))
    {
        s.panes.selected = None;
    }

    // Drop any closed_stack entries that are currently open again.
    s.panes
        .closed_stack
        .retain(|c| !doc.views.contains_key(&c.leaf));
}

/// Focus a non-frame leaf (`focus` in `lib/panes.ts`). Frames are silently ignored for focus.
pub fn focus_leaf(s: &mut State, leaf: &str) {
    if is_frame(leaf) {
        return;
    }
    if s.panes.leaves.iter().any(|l| l == leaf) {
        s.panes.focused = Some(leaf.to_owned());
        persist_active_workspace_focus(s);
    }
}

/// Select any laid-out leaf (`select` in `lib/panes.ts`).
pub fn select_leaf(s: &mut State, leaf: &str) {
    if s.panes.leaves.iter().any(|l| l == leaf) {
        s.panes.selected = Some(leaf.to_owned());
        touch_leaf(s, leaf);
        persist_active_workspace_focus(s);
    }
}

/// The user picked pane `leaf` (pointer press, tab click, or keyboard focus):
/// selects it; if it is a chat or draft, focuses it too; if it is a real chat session, navigates
/// the app route to `Route::Session(leaf)`. Mirrors `picked` in `lib/panes.ts`.
pub fn picked(s: &mut State, leaf: &str, tx: &mut Tx) {
    if !s.panes.leaves.iter().any(|l| l == leaf) {
        return;
    }
    select_leaf(s, leaf);
    if is_frame(leaf) || s.panes.focused.as_deref() == Some(leaf) {
        return;
    }
    focus_leaf(s, leaf);
    if !is_draft(leaf) && s.route != Route::Session(leaf.to_owned()) {
        s.sidebar.store.unread.remove(leaf);
        s.rpc.focus_session(Some(leaf.to_owned()));
        crate::composer_meta::fetch_for_session(s, leaf.to_owned());
        crate::session::ensure_loaded(s, leaf);
        s.route = Route::Session(leaf.to_owned());
        tx.set_title(format!("{} — {leaf}", crate::app::WINDOW_TITLE));
    }
}

/// Route landed on `session_id` (`show(session)` in `lib/panes.ts`):
/// - If already laid out: reveal its tab in its panel, focus and select it.
/// - Else if `selected` is a laid-out frame: NEVER replace the frame — split `session_id` to its
///   left (`DropEdge::Left`).
/// - Else if there is a focused (or first non-frame) chat: replace it in place so clicking through
///   sessions in the sidebar doesn't multiply panes.
/// - Else (empty workspace or only frames left): place on the left of the first frame (or open as
///   the initial pane if empty).
pub fn open_chat(s: &mut State, session_id: String, tx: &mut Tx) {
    mark_user_mutated();
    if let Ok(mut rt) = runtime().lock() {
        rt.restored_route_session = None;
    }

    // Ensure workspace has theuth view types registered (handles default-initialized State in tests).
    if !s.panes.ws.options.types.contains_key(CHAT_TYPE) {
        configure_workspace(s, None);
    }

    if s.panes.leaves.contains(&session_id) {
        reveal_view(s, &session_id);
        s.panes.focused = Some(session_id.clone());
        s.panes.selected = Some(session_id);
        persist_active_workspace_focus(s);
        arm_active_wakes(s, tx);
        return;
    }

    let params = chat_params(&session_id);
    let title = session_title_for(s, &session_id);

    if let Some(ref sel) = s.panes.selected.clone()
        && is_frame(sel)
        && s.panes.leaves.contains(sel)
    {
        place_view(s, sel, session_id.clone(), DropEdge::Left, CHAT_TYPE, params, title);
    } else if let Some(target_chat) = s
        .panes
        .focused
        .clone()
        .filter(|f| !is_frame(f) && s.panes.leaves.contains(f))
        .or_else(|| s.panes.leaves.iter().find(|l| !is_frame(l)).cloned())
    {
        replace_view_in_place(s, &target_chat, session_id.clone(), CHAT_TYPE, params, title);
    } else if let Some(first_frame) = s.panes.leaves.first().cloned() {
        place_view(
            s,
            &first_frame,
            session_id.clone(),
            DropEdge::Left,
            CHAT_TYPE,
            params,
            title,
        );
    } else {
        open_view_in_ws(s, &session_id, CHAT_TYPE, params, title, Placement::Stage);
    }

    s.panes.focused = Some(session_id.clone());
    s.panes.selected = Some(session_id);
    mirror_from_workspace(s);
    persist_active_workspace_focus(s);
    save_active_workspace_layout(s);
    arm_active_wakes(s, tx);
}

fn session_title_for(s: &State, session_id: &str) -> Option<String> {
    let row = if s.sidebar.store.index.len() == s.sidebar.store.sessions.len() {
        s.sidebar
            .store
            .index
            .get(session_id, &s.sidebar.store.sessions)
    } else {
        s.sidebar
            .store
            .sessions
            .iter()
            .find(|row| row.id == session_id)
    };
    row.map(|row| row.title.clone())
        .filter(|t| !t.trim().is_empty())
}

// ---------------------------------------------------------------------------
// Core placement, grouping, revealing, renaming, and closing operations
// ---------------------------------------------------------------------------

fn open_view_in_ws(
    s: &mut State,
    leaf: &str,
    view_type: &str,
    params: Params,
    title: Option<String>,
    placement: Placement,
) {
    // Register view type on the fly if a custom tile kind wasn't pre-registered yet.
    if !s.panes.ws.options.types.contains_key(view_type) {
        s.panes.ws.options.types.insert(
            view_type.to_owned(),
            trellis::ViewTypeDefinition::new(view_type),
        );
    }
    let _ = s.panes.ws.open(
        view_type,
        OpenOptions {
            id: Some(leaf.to_owned()),
            params: Some(params),
            title,
            placement: Some(placement),
            reuse: None,
            focus: Some(false),
            from: None,
        },
    );
}

/// Replace `target` in-place inside its panel (preserving its tab slot and panel id) with `leaf`.
pub fn replace_view_in_place(
    s: &mut State,
    target: &str,
    leaf: LeafId,
    view_type: &str,
    params: Params,
    title: Option<String>,
) {
    if target == leaf {
        return;
    }
    let mut doc = s.panes.ws.get_document();
    // If `leaf` already exists elsewhere, detach it first.
    if doc.views.contains_key(&leaf) {
        doc = trellis::document::detach_view(&doc, &leaf);
    }
    let panel = panel_of_leaf(doc.root.as_ref(), target).cloned();
    if let Some(mut panel) = panel {
        if let Some(pos) = panel.views.iter().position(|v| v == target) {
            if is_tile(target)
                && let Some(old_rec) = doc.views.get(target).cloned()
            {
                let old_title = s
                    .panes
                    .ws
                    .view_info(target)
                    .map(|v| v.title)
                    .filter(|t| !t.is_empty())
                    .or_else(|| old_rec.title.clone())
                    .or_else(|| {
                        tile_of(target)
                            .and_then(|tid| s.panes.tiles.get(tid))
                            .map(|t| t.title.clone())
                    })
                    .unwrap_or_default();
                push_closed_tile(
                    s,
                    ClosedTile {
                        leaf: target.to_owned(),
                        view_type: old_rec.view_type,
                        params: old_rec.params.unwrap_or_default(),
                        title: old_title,
                        panel_id: panel.id.clone(),
                        index: pos + 1,
                    },
                );
            }
            panel.views[pos] = leaf.clone();
            if panel.selected == target {
                panel.selected = leaf.clone();
            }
            doc.views.remove(target);
            doc.views.insert(
                leaf.clone(),
                ViewRecord {
                    view_type: view_type.to_owned(),
                    params: Some(params),
                    title,
                },
            );
            doc = trellis::document::update_panel(&doc, panel);
            if !s.panes.ws.options.types.contains_key(view_type) {
                s.panes.ws.options.types.insert(
                    view_type.to_owned(),
                    trellis::ViewTypeDefinition::new(view_type),
                );
            }
            s.panes.ws.set_document(doc, false);
            touch_leaf(s, &leaf);
            mirror_from_workspace(s);
            return;
        }
    }
    // Fallback if `target` wasn't found.
    open_view_in_ws(s, &leaf, view_type, params, title, Placement::Stage);
    touch_leaf(s, &leaf);
    mirror_from_workspace(s);
}

/// Put `leaf` at `edge` relative to `target` (splitting on Left/Right/Top/Bottom, or tabbing into
/// `target`'s panel on `Tab`). If `leaf` is already open, moves it to the requested placement.
/// Enforces the frame focus invariant: placing a frame never steals `focused`.
pub fn place_view(
    s: &mut State,
    target: &str,
    leaf: LeafId,
    edge: DropEdge,
    view_type: &str,
    params: Params,
    title: Option<String>,
) -> bool {
    if !s.panes.ws.options.types.contains_key(CHAT_TYPE) {
        configure_workspace(s, None);
    }
    if let Ok(mut rt) = runtime().lock() {
        rt.restored_route_session = None;
    }

    if target == leaf {
        if !is_frame(&leaf) {
            s.panes.focused = Some(leaf);
            persist_active_workspace_focus(s);
        }
        return true;
    }

    let prev_selected = s.panes.selected.clone();
    let prev_focused = s.panes.focused.clone();
    let doc_before = s.panes.ws.get_document();
    let target_panel = if target.is_empty() || target == INSET_TARGET {
        panels_of_node(doc_before.root.as_ref()).first().copied().cloned()
    } else {
        panel_of_leaf(doc_before.root.as_ref(), target).cloned()
    };

    let already_open = doc_before.views.contains_key(&leaf);
    if already_open {
        // Move existing view cleanly via document surgery so params/title are preserved or updated.
        let mut doc = doc_before.clone();
        let existing_rec = doc.views.get(&leaf).cloned();
        let rec = ViewRecord {
            view_type: view_type.to_owned(),
            params: Some(params.clone()),
            title: title.clone().or_else(|| existing_rec.and_then(|r| r.title)),
        };
        doc = trellis::document::detach_view(&doc, &leaf);
        doc.views.insert(leaf.clone(), rec);
        let target_after = if target.is_empty() || target == INSET_TARGET {
            panels_of_node(doc.root.as_ref()).first().copied().cloned()
        } else {
            panel_of_leaf(doc.root.as_ref(), target).cloned()
        };
        let next_doc = match (edge, target_after) {
            (DropEdge::Tab, Some(tp)) => {
                let mut updated = tp;
                if !updated.views.contains(&leaf) {
                    updated.views.push(leaf.clone());
                }
                updated.selected = leaf.clone();
                trellis::document::update_panel(&doc, updated)
            }
            (split_edge, Some(tp)) => {
                let trellis_edge = drop_edge_to_trellis(split_edge).unwrap_or(Edge::Right);
                let new_panel = PanelNode {
                    id: trellis::document::uid("panel"),
                    views: vec![leaf.clone()],
                    selected: leaf.clone(),
                };
                trellis::document::insert_panel(
                    &doc,
                    new_panel,
                    trellis::document::InsertTarget::Beside {
                        beside: tp.id,
                        edge: trellis_edge,
                        share: None,
                    },
                )
            }
            (_, None) => {
                let new_panel = PanelNode {
                    id: trellis::document::uid("panel"),
                    views: vec![leaf.clone()],
                    selected: leaf.clone(),
                };
                doc.root = Some(LayoutNode::Panel(new_panel));
                doc
            }
        };
        s.panes.ws.set_document(next_doc, false);
    } else {
        let placement = match (edge, target_panel.as_ref()) {
            (DropEdge::Tab, Some(tp)) => Placement::Into {
                into: tp.id.clone(),
                index: None,
            },
            (split_edge, Some(tp)) => Placement::Beside {
                beside: tp.id.clone(),
                edge: drop_edge_to_trellis(split_edge).unwrap_or(Edge::Right),
                share: None,
            },
            (_, None) => Placement::Stage,
        };
        open_view_in_ws(s, &leaf, view_type, params, title, placement);
        s.panes.ws.select(&leaf);
    }

    touch_leaf(s, &leaf);
    mirror_from_workspace(s);

    // Focus/selection rules matching `placeView` in `lib/panes.ts`:
    // - A frame never steals `focused` (kept on previous focused chat, or `target` if chat).
    // - A frame becomes `selected` only if it covered the previously selected leaf as a tab.
    // - A placed chat/draft becomes both `focused` and `selected`.
    let covered_selected = prev_selected.as_ref().is_some_and(|sel| {
        edge == DropEdge::Tab
            && target_panel
                .as_ref()
                .is_some_and(|tp| tp.views.iter().any(|v| v == sel))
    });
    let kept_focus = prev_focused
        .filter(|f| !is_frame(f) && s.panes.leaves.contains(f))
        .or_else(|| {
            if !target.is_empty()
                && target != INSET_TARGET
                && !is_frame(target)
                && s.panes.leaves.contains(&target.to_owned())
            {
                Some(target.to_owned())
            } else {
                s.panes.focused.clone()
            }
        });
    if is_frame(&leaf) {
        s.panes.focused = kept_focus;
        if covered_selected {
            s.panes.selected = Some(leaf);
        }
    } else {
        s.panes.focused = Some(leaf.clone());
        s.panes.selected = Some(leaf);
    }

    persist_active_workspace_focus(s);
    save_active_workspace_layout(s);
    true
}

/// Group same-kind agent surfaces into the most recently used panel holding that `view_type`
/// (`groupView` + `groupOf` in `lib/panes.ts`).
/// Returns `true` when `leaf` joined an existing panel; `false` when no docked panel holds
/// `view_type`, `leaf` is not a frame, or `leaf` is already open.
pub fn group_view(
    s: &mut State,
    leaf: LeafId,
    view_type: &str,
    params: Params,
    title: Option<String>,
) -> bool {
    if !is_frame(&leaf) {
        return false;
    }
    let doc = s.panes.ws.get_document();
    if doc.views.contains_key(&leaf) {
        return false;
    }

    // Find all docked panels that hold at least one view of `view_type`.
    let matching: Vec<&PanelNode> = panels_of_node(doc.root.as_ref())
        .into_iter()
        .filter(|panel| {
            panel.views.iter().any(|v| {
                doc.views
                    .get(v)
                    .is_some_and(|rec| rec.view_type == view_type)
            })
        })
        .collect();

    if matching.is_empty() {
        return false;
    }

    // Choose panel with highest MRU usage across its views of `view_type` (checking
    // `last_panel_by_kind` as tie-breaker / fast-path, else layout order on tie).
    let preferred_id = s.panes.last_panel_by_kind.get(view_type).map(String::as_str);
    let mut chosen: &PanelNode = matching[0];
    let mut best_score: (u64, u8) = (0, 0);
    for (idx, panel) in matching.iter().enumerate() {
        let max_tick = panel
            .views
            .iter()
            .filter(|v| {
                doc.views
                    .get(*v)
                    .is_some_and(|rec| rec.view_type == view_type)
            })
            .map(|v| leaf_mru_tick(v))
            .max()
            .unwrap_or(0);
        let is_pref = u8::from(preferred_id == Some(panel.id.as_str()));
        let score = (max_tick, is_pref);
        if idx == 0 || score > best_score {
            best_score = score;
            chosen = panel;
        }
    }

    let panel_id = chosen.id.clone();
    let panel_views = chosen.views.clone();
    let prev_selected = s.panes.selected.clone();

    if let Ok(mut rt) = runtime().lock() {
        rt.restored_route_session = None;
    }

    open_view_in_ws(
        s,
        &leaf,
        view_type,
        params,
        title,
        Placement::Into {
            into: panel_id,
            index: None,
        },
    );
    s.panes.ws.select(&leaf);
    touch_leaf(s, &leaf);
    mirror_from_workspace(s);

    // Move selection to `leaf` only if the previous selection lived in that panel. Focus NEVER moves.
    if prev_selected
        .as_ref()
        .is_some_and(|sel| panel_views.iter().any(|v| v == sel))
    {
        s.panes.selected = Some(leaf);
        persist_active_workspace_focus(s);
    }
    save_active_workspace_layout(s);
    true
}

/// Make laid-out `leaf` its panel's active tab (`revealView` in `lib/panes.ts`).
/// If `selected` was another tab in the same panel, updates `selected` to `leaf`.
pub fn reveal_view(s: &mut State, leaf: &str) {
    let doc = s.panes.ws.get_document();
    let Some(panel) = panel_of_leaf(doc.root.as_ref(), leaf).cloned() else {
        return;
    };
    if panel.selected != leaf {
        s.panes.ws.select(leaf);
        mirror_from_workspace(s);
    }
    touch_leaf(s, leaf);
    if let Some(ref sel) = s.panes.selected
        && sel != leaf
        && panel.views.iter().any(|v| v == sel)
    {
        s.panes.selected = Some(leaf.to_owned());
        persist_active_workspace_focus(s);
    }
}

/// Rename one or more leaves in place (`rename(map)` in `lib/panes.ts`, used by `promote_draft`).
pub fn rename_leaves(
    s: &mut State,
    map: &HashMap<LeafId, (LeafId, String, Params, Option<String>)>,
) {
    if map.is_empty() {
        return;
    }
    let mut doc = s.panes.ws.get_document();

    // If any target leaf already exists elsewhere outside the renamed keys, detach it first.
    let target_ids: HashSet<&str> = map.values().map(|(id, _, _, _)| id.as_str()).collect();
    for &tid in &target_ids {
        if !map.contains_key(tid) && doc.views.contains_key(tid) {
            doc = trellis::document::detach_view(&doc, tid);
            doc.views.remove(tid);
        }
    }

    fn remap_node(
        node: LayoutNode,
        map: &HashMap<LeafId, (LeafId, String, Params, Option<String>)>,
    ) -> LayoutNode {
        match node {
            LayoutNode::Panel(mut p) => {
                for v in &mut p.views {
                    if let Some((next, _, _, _)) = map.get(v) {
                        *v = next.clone();
                    }
                }
                if let Some((next, _, _, _)) = map.get(&p.selected) {
                    p.selected = next.clone();
                }
                LayoutNode::Panel(p)
            }
            LayoutNode::Split(mut sp) => {
                sp.children = sp
                    .children
                    .into_iter()
                    .map(|c| remap_node(c, map))
                    .collect();
                LayoutNode::Split(sp)
            }
            LayoutNode::Stage(mut st) => {
                st.child = st.child.map(|c| Box::new(remap_node(*c, map)));
                LayoutNode::Stage(st)
            }
        }
    }

    doc.root = doc.root.map(|r| remap_node(r, map));
    for (old_leaf, (next_leaf, view_type, params, title)) in map {
        let old_title = doc.views.remove(old_leaf).and_then(|r| r.title);
        if !s.panes.ws.options.types.contains_key(view_type) {
            s.panes.ws.options.types.insert(
                view_type.clone(),
                trellis::ViewTypeDefinition::new(view_type.clone()),
            );
        }
        doc.views.insert(
            next_leaf.clone(),
            ViewRecord {
                view_type: view_type.clone(),
                params: Some(params.clone()),
                title: title.clone().or(old_title),
            },
        );
    }

    if let Some(ref foc) = s.panes.focused.clone()
        && let Some((next, _, _, _)) = map.get(foc)
    {
        s.panes.focused = Some(next.clone());
    }
    if let Some(ref sel) = s.panes.selected.clone()
        && let Some((next, _, _, _)) = map.get(sel)
    {
        s.panes.selected = Some(next.clone());
    }

    s.panes.ws.set_document(doc, false);
    mirror_from_workspace(s);
    persist_active_workspace_focus(s);
    save_active_workspace_layout(s);
}

fn push_closed_tile(s: &mut State, entry: ClosedTile) {
    s.panes.closed_stack.retain(|c| c.leaf != entry.leaf);
    s.panes.closed_stack.push_back(entry);
    while s.panes.closed_stack.len() > CLOSED_MAX {
        s.panes.closed_stack.pop_front();
    }
}

/// Forget any remembered closed tiles matching `drop_pred` (`forgetClosed` in `lib/panes.ts`).
pub fn forget_closed(s: &mut State, drop_pred: impl Fn(&ClosedTile) -> bool) {
    s.panes.closed_stack.retain(|c| !drop_pred(c));
}

/// Close `ids` for good (`closeLeaves` in `lib/panes.ts`).
/// - Preserves neighbor tab focus when closing an active chat tab in a multi-tab panel.
/// - Closing an inactive tab leaves focus, selection, and remaining tab order untouched.
/// - Records closed tiles in `closed_stack` (up to `CLOSED_MAX = 10`) when `remember && !by_layout`,
///   unless a shell close hook marks the view gone for good.
pub fn close_leaves(s: &mut State, ids: &[LeafId], remember: bool, by_layout: bool) {
    if ids.is_empty() {
        return;
    }

    let doc_before = s.panes.ws.get_document();
    let prev_focused = s.panes.focused.clone();
    let prev_selected = s.panes.selected.clone();

    // Compute neighbor chat/view before removal so closing an active tab selects its neighbor
    // inside the same panel (matching `chat-tabs.test.ts` and `PanesTabClose.test.ts`).
    let mut neighbor_for_focus: Option<LeafId> = None;
    let mut neighbor_for_select: Option<LeafId> = None;
    let closing_set: HashSet<&str> = ids.iter().map(String::as_str).collect();

    if let Some(ref foc) = prev_focused
        && closing_set.contains(foc.as_str())
        && let Some(panel) = panel_of_leaf(doc_before.root.as_ref(), foc)
    {
        if let Some(idx) = panel.views.iter().position(|v| v == foc) {
            // Prefer right neighbor, then left neighbor, within the same panel (non-frame for focus).
            let candidate = panel.views[idx + 1..]
                .iter()
                .find(|v| !closing_set.contains(v.as_str()) && !is_frame(v))
                .or_else(|| {
                    panel.views[..idx]
                        .iter()
                        .rev()
                        .find(|v| !closing_set.contains(v.as_str()) && !is_frame(v))
                });
            neighbor_for_focus = candidate.cloned();
        }
    }

    if let Some(ref sel) = prev_selected
        && closing_set.contains(sel.as_str())
        && let Some(panel) = panel_of_leaf(doc_before.root.as_ref(), sel)
    {
        if let Some(idx) = panel.views.iter().position(|v| v == sel) {
            let candidate = panel.views[idx + 1..]
                .iter()
                .find(|v| !closing_set.contains(v.as_str()))
                .or_else(|| {
                    panel.views[..idx]
                        .iter()
                        .rev()
                        .find(|v| !closing_set.contains(v.as_str()))
                });
            neighbor_for_select = candidate.cloned();
        }
    }

    if let Ok(mut rt) = runtime().lock() {
        rt.relayout = by_layout;
        if !remember {
            for id in ids {
                rt.unrecorded.insert(id.clone());
            }
        }
    }

    for id in ids {
        let doc_now = s.panes.ws.get_document();
        let panel_snap = panel_of_leaf(doc_now.root.as_ref(), id).cloned();
        let rec_snap = doc_now.views.get(id).cloned();

        let mut gone_for_good = false;
        if !by_layout
            && let Some(tid) = tile_of(id)
            && let Some(tile) = s.panes.tiles.get(tid).cloned()
            && lib_tile_shell::ends_shell_on_close(&tile)
        {
            lib_tile_shell::handle_tile_closed(s, &tile);
            gone_for_good = true;
        }

        let live_title = s
            .panes
            .ws
            .view_info(id)
            .map(|v| v.title)
            .filter(|t| !t.is_empty())
            .or_else(|| rec_snap.as_ref().and_then(|r| r.title.clone()))
            .or_else(|| {
                tile_of(id)
                    .and_then(|tid| s.panes.tiles.get(tid))
                    .map(|t| t.title.clone())
            })
            .unwrap_or_default();

        s.panes.ws.close(id, true);

        if remember && !by_layout && !gone_for_good && is_tile(id) {
            if let (Some(panel), Some(rec)) = (panel_snap, rec_snap) {
                let index = panel.views.iter().position(|v| v == id).unwrap_or(0);
                push_closed_tile(
                    s,
                    ClosedTile {
                        leaf: id.clone(),
                        view_type: rec.view_type,
                        params: rec.params.unwrap_or_default(),
                        title: live_title,
                        panel_id: panel.id,
                        index,
                    },
                );
            }
        }
    }

    // Drain redundant Close events generated synchronously by `ws.close` so we don't double-push.
    let _ = s.panes.ws.drain_events();

    if let Ok(mut rt) = runtime().lock() {
        rt.relayout = false;
        for id in ids {
            rt.unrecorded.remove(id);
        }
    }

    let mut closed_deck_ids: Vec<String> = Vec::new();
    for leaf in ids {
        if let Some(tid) = tile_of(leaf) {
            if let Some(tile) = s.panes.tiles.get(tid) {
                if tile.kind == crate::panes::TileKind::Deck {
                    if let Some(did) = tile
                        .props
                        .get("id")
                        .or_else(|| tile.props.get("deckId"))
                        .and_then(|v| v.as_str())
                        .filter(|v| !v.is_empty())
                    {
                        closed_deck_ids.push(did.to_owned());
                    }
                } else if tile.kind == crate::panes::TileKind::View {
                    if let Some(path) = tile.props.get("path").and_then(|v| v.as_str()) {
                        if let crate::library::router::LibraryRoute::DeckDetail { deck_id, .. } =
                            crate::library::router::parse_route(path)
                        {
                            closed_deck_ids.push(deck_id);
                        }
                    }
                }
            }
            let pop_key = crate::panes::lib_popout::popout_label(
                &crate::panes::PopoutTarget::Tile(tid.to_owned()),
            );
            if !s.panes.popouts.contains_key(&pop_key) {
                crate::panes::tiles::kinds::view::cleanup_tile_history(s, tid);
            }
        }
    }

    mirror_from_workspace(s);

    for deck_id in closed_deck_ids {
        let on_main_route = match &s.route {
            crate::app::Route::View(p) => matches!(
                crate::library::router::parse_route(p),
                crate::library::router::LibraryRoute::DeckDetail { deck_id: ref d, .. }
                    if d == &deck_id
            ),
            _ => false,
        };
        let in_other_tile = s.panes.leaves.iter().any(|leaf| {
            tile_of(leaf)
                .and_then(|tid| s.panes.tiles.get(tid))
                .is_some_and(|t| {
                    (t.kind == crate::panes::TileKind::Deck
                        && t.props
                            .get("id")
                            .or_else(|| t.props.get("deckId"))
                            .and_then(|v| v.as_str())
                            == Some(deck_id.as_str()))
                        || (t.kind == crate::panes::TileKind::View
                            && t.props
                                .get("path")
                                .and_then(|v| v.as_str())
                                .is_some_and(|p| {
                                    matches!(
                                        crate::library::router::parse_route(p),
                                        crate::library::router::LibraryRoute::DeckDetail {
                                            deck_id: ref d,
                                            ..
                                        } if d == &deck_id
                                    )
                                }))
                })
        });
        if !on_main_route && !in_other_tile {
            crate::deck::store::close_deck_without_tx(s, &deck_id);
        }
    }

    // Apply neighbor continuity if calculated.
    if let Some(nf) = neighbor_for_focus.filter(|n| s.panes.leaves.contains(n)) {
        s.panes.focused = Some(nf);
    }
    if let Some(ns) = neighbor_for_select.filter(|n| s.panes.leaves.contains(n)) {
        s.panes.selected = Some(ns);
    }

    persist_active_workspace_focus(s);
    if !by_layout && !s.panes.space_switch_in_flight {
        save_active_workspace_layout(s);
    }
}

/// Close the currently selected (or focused) view (`closeFocusedView` in `lib/panes.ts`).
pub fn close_focused_view(s: &mut State) -> bool {
    let target = s
        .panes
        .selected
        .clone()
        .filter(|l| s.panes.leaves.contains(l))
        .or_else(|| {
            s.panes
                .focused
                .clone()
                .filter(|l| s.panes.leaves.contains(l))
        })
        .or_else(|| s.panes.ws.focused_view.clone());
    let Some(leaf) = target else {
        return false;
    };
    if !s.panes.leaves.contains(&leaf) {
        return false;
    }
    close_leaves(s, &[leaf], true, false);
    true
}

/// Reopen closed tile `leaf` (default: the most recently closed tile) at its previous panel and
/// tab index when that panel is still docked, else to the right of its owner/focused/first pane.
/// Mirrors `reopenClosed` in `lib/panes.ts`.
pub fn reopen_closed(s: &mut State, leaf: Option<&str>) -> Option<LeafId> {
    let idx = match leaf {
        None => s.panes.closed_stack.len().checked_sub(1)?,
        Some(target) => s.panes.closed_stack.iter().position(|c| c.leaf == target)?,
    };
    let entry = s.panes.closed_stack.remove(idx)?;

    if !s.panes.leaves.contains(&entry.leaf) {
        let doc = s.panes.ws.get_document();
        let old_panel = panel_by_id(doc.root.as_ref(), &entry.panel_id).cloned();
        let owner = entry
            .params
            .get("session")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let title = if entry.title.is_empty() {
            None
        } else {
            Some(entry.title.clone())
        };

        if let Some(panel) = old_panel {
            let insert_idx = entry.index.min(panel.views.len());
            open_view_in_ws(
                s,
                &entry.leaf,
                &entry.view_type,
                entry.params.clone(),
                title,
                Placement::Into {
                    into: panel.id,
                    index: Some(insert_idx),
                },
            );
            s.panes.ws.select(&entry.leaf);
            mirror_from_workspace(s);
        } else {
            let anchor = if !owner.is_empty() && s.panes.leaves.contains(&owner) {
                owner
            } else {
                s.panes
                    .focused
                    .clone()
                    .or_else(|| s.panes.leaves.first().cloned())
                    .unwrap_or_default()
            };
            place_view(
                s,
                &anchor,
                entry.leaf.clone(),
                DropEdge::Right,
                &entry.view_type,
                entry.params.clone(),
                title,
            );
        }
    }

    reveal_view(s, &entry.leaf);
    select_leaf(s, &entry.leaf);
    save_active_workspace_layout(s);
    Some(entry.leaf)
}

// ---------------------------------------------------------------------------
// DragPayload resolution, sidebar tabs, and drag-to-split/tab hit-testing
// ---------------------------------------------------------------------------

/// Resolve a [`DragPayload`] into `(leaf_id, trellis_view_type, params, title)`.
pub fn payload_leaf_and_spec(payload: &DragPayload) -> (LeafId, String, Params, Option<String>) {
    match payload {
        DragPayload::Session { session_id, title } => {
            if is_web(session_id) {
                let wid = web_id(session_id).unwrap_or(session_id);
                (
                    session_id.clone(),
                    WEB_TYPE.to_owned(),
                    web_params(wid),
                    non_empty(title),
                )
            } else {
                (
                    session_id.clone(),
                    CHAT_TYPE.to_owned(),
                    chat_params(session_id),
                    non_empty(title),
                )
            }
        }
        DragPayload::NewDraft { draft_id, title } => {
            let leaf = if is_draft(draft_id) {
                draft_id.clone()
            } else if draft_id.is_empty() {
                new_draft_id()
            } else {
                format!("draft:{draft_id}")
            };
            (
                leaf,
                DRAFT_TYPE.to_owned(),
                draft_params(None),
                non_empty(title).or_else(|| Some("New chat".to_owned())),
            )
        }
        DragPayload::View { path, title } => {
            let norm = normalize_view_path(path);
            let tid = lib_tiles::tile_id_str("view", "", Some(&norm));
            let leaf = tile_leaf(&tid);
            let mut props = Map::new();
            props.insert("path".to_owned(), Value::String(norm.clone()));
            if let Some(t) = non_empty(title) {
                props.insert("title".to_owned(), Value::String(t));
            }
            let resolved = lib_layout_agent::view_title(&norm, non_empty(title).as_deref());
            (
                leaf,
                TileKind::View.trellis_type(),
                lib_tiles::tile_params("", &Value::Object(props)),
                Some(resolved),
            )
        }
        DragPayload::Tile {
            kind,
            props,
            key,
            title,
        } => {
            let tid = lib_tiles::tile_id(*kind, "", key.as_deref());
            let leaf = tile_leaf(&tid);
            (
                leaf,
                kind.trellis_type(),
                lib_tiles::tile_params("", props),
                non_empty(title),
            )
        }
        DragPayload::Web {
            web_id: wid,
            url: _,
            title,
        } => {
            let leaf = web_leaf(wid);
            (
                leaf,
                WEB_TYPE.to_owned(),
                web_params(wid),
                non_empty(title),
            )
        }
        DragPayload::Deferred { title } => {
            let leaf = new_draft_id();
            (
                leaf,
                DRAFT_TYPE.to_owned(),
                draft_params(None),
                non_empty(title),
            )
        }
    }
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}

fn ensure_tile_record_for_payload(s: &mut State, payload: &DragPayload, leaf: &str) {
    let Some(tid) = tile_of(leaf) else {
        return;
    };
    let now_ms = crate::composer_meta::money::now_ms() as f64;
    match payload {
        DragPayload::View { path, title } => {
            let norm = normalize_view_path(path);
            let mut props = Map::new();
            props.insert("path".to_owned(), Value::String(norm.clone()));
            if let Some(t) = non_empty(title) {
                props.insert("title".to_owned(), Value::String(t));
            }
            let resolved = lib_layout_agent::view_title(&norm, non_empty(title).as_deref());
            s.panes.tiles.insert(
                tid.to_owned(),
                TileRecord {
                    id: tid.to_owned(),
                    kind: TileKind::View,
                    host_session: String::new(),
                    key: norm,
                    title: resolved,
                    subtitle: None,
                    props: Value::Object(props),
                    arrived_at_ms: now_ms,
                },
            );
        }
        DragPayload::Tile {
            kind,
            props,
            key,
            title,
        } => {
            s.panes.tiles.insert(
                tid.to_owned(),
                TileRecord {
                    id: tid.to_owned(),
                    kind: *kind,
                    host_session: String::new(),
                    key: key.clone().unwrap_or_default(),
                    title: non_empty(title).unwrap_or_else(|| kind.as_str().to_owned()),
                    subtitle: None,
                    props: props.clone(),
                    arrived_at_ms: now_ms,
                },
            );
        }
        _ => {}
    }
}

/// User sidebar pick: open `payload` as a NEW TAB in the active pane's panel instead of replacing
/// its content. If already open, selects/reveals it without duplicating. Returns `None` when the
/// workspace is empty so callers keep normal single-route navigation.
/// Mirrors `openTabInActivePane` in `lib/panes.ts`.
pub fn open_tab_in_active_pane(
    s: &mut State,
    payload: DragPayload,
    tx: &mut Tx,
) -> Option<LeafId> {
    let anchor = active_pane_leaf(s)?;
    if let Ok(mut rt) = runtime().lock() {
        rt.restored_route_session = None;
    }

    let (leaf, view_type, params, title) = payload_leaf_and_spec(&payload);
    ensure_tile_record_for_payload(s, &payload, &leaf);

    if s.panes.leaves.contains(&leaf) {
        if is_tile(&leaf)
            && let Some(props) = params.get("props").cloned()
        {
            let mut patch = Map::new();
            patch.insert("props".to_owned(), props);
            s.panes.ws.set_params(&leaf, patch);
        }
        s.panes.ws.select(&leaf);
        touch_leaf(s, &leaf);
        reveal_view(s, &leaf);
        if !is_frame(&leaf) {
            s.panes.focused = Some(leaf.clone());
            if !is_draft(&leaf) {
                s.route = Route::Session(leaf.clone());
                s.rpc.focus_session(Some(leaf.clone()));
                crate::session::ensure_loaded(s, &leaf);
                tx.set_title(format!("{} — {leaf}", crate::app::WINDOW_TITLE));
            }
        }
        s.panes.selected = Some(leaf.clone());
        persist_active_workspace_focus(s);
        return Some(leaf);
    }

    place_view(s, &anchor, leaf.clone(), DropEdge::Tab, &view_type, params, title);
    if !is_frame(&leaf) && !is_draft(&leaf) {
        s.route = Route::Session(leaf.clone());
        s.rpc.focus_session(Some(leaf.clone()));
        crate::session::ensure_loaded(s, &leaf);
        tx.set_title(format!("{} — {leaf}", crate::app::WINDOW_TITLE));
    }
    persist_active_workspace_focus(s);
    Some(leaf)
}

/// Place any [`DragPayload`] at `edge` relative to `target`.
pub fn place_payload(
    s: &mut State,
    target: &str,
    payload: DragPayload,
    edge: DropEdge,
    tx: &mut Tx,
) -> Option<LeafId> {
    let (leaf, view_type, params, title) = payload_leaf_and_spec(&payload);
    ensure_tile_record_for_payload(s, &payload, &leaf);
    if place_view(s, target, leaf.clone(), edge, &view_type, params, title) {
        if !is_frame(&leaf) && !is_draft(&leaf) {
            s.route = Route::Session(leaf.clone());
            s.rpc.focus_session(Some(leaf.clone()));
            crate::session::ensure_loaded(s, &leaf);
            tx.set_title(format!("{} — {leaf}", crate::app::WINDOW_TITLE));
        }
        arm_active_wakes(s, tx);
        Some(leaf)
    } else {
        None
    }
}

pub fn start_payload_drag(s: &mut State, payload: DragPayload, label: String, x: f64, y: f64) {
    let target = target_at(s, x, y);
    s.panes.sidebar_drag = Some(SidebarDragState {
        payload,
        label,
        pointer_x: x,
        pointer_y: y,
        target,
    });
}

pub fn move_drag(s: &mut State, x: f64, y: f64) {
    let target = target_at(s, x, y);
    if let Some(ref mut drag) = s.panes.sidebar_drag {
        drag.pointer_x = x;
        drag.pointer_y = y;
        drag.target = target;
    }
}

pub fn end_drag(s: &mut State, commit: bool, tx: &mut Tx) -> Option<LeafId> {
    let drag = s.panes.sidebar_drag.take()?;
    if !commit {
        return None;
    }
    let target = drag.target?;
    place_payload(s, &target.leaf, drag.payload, target.edge, tx)
}

/// Resolve the screen-space rect of each docked panel in `s.panes.ws`.
fn panel_screen_rect(s: &State, panel_id: &str, world: Rect) -> Rect {
    if let Some(&cached) = s.panes.ws.last_rects.get(panel_id) {
        if cached.w > 1.0 || cached.h > 1.0 {
            return cached;
        }
    }
    let vw = s.panes.ws.viewport.width;
    let vh = s.panes.ws.viewport.height;
    if vw > 0.0 && vh > 0.0 {
        Rect {
            x: world.x * vw,
            y: world.y * vh,
            w: world.w * vw,
            h: world.h * vh,
        }
    } else {
        world
    }
}

/// Hit-test `(x, y)` in workspace coordinates against docked panels (or empty inset), returning
/// the target leaf, drop edge (`Left`/`Right`/`Top`/`Bottom`/`Tab`), and panel rect.
/// Mirrors `targetAt` in `lib/panes.ts`.
pub fn target_at(s: &State, x: f64, y: f64) -> Option<SidebarDragTarget> {
    let pt = Point { x, y };
    let doc = s.panes.ws.get_document();
    if s.panes.leaves.is_empty() || doc.root.is_none() {
        let vw = s.panes.ws.viewport.width;
        let vh = s.panes.ws.viewport.height;
        if vw > 0.0 && vh > 0.0 {
            let rect = Rect {
                x: 0.0,
                y: 0.0,
                w: vw,
                h: vh,
            };
            if rect.contains(pt) {
                return Some(SidebarDragTarget {
                    leaf: INSET_TARGET.to_owned(),
                    edge: DropEdge::Tab,
                    rect,
                });
            }
        }
        return None;
    }

    let entries = trellis::layout_rects(doc.root.as_ref(), None);
    let tabbar_h = f64::from(s.panes.ws.resolved_tokens().tabbar_height);

    for panel in panels_of_node(doc.root.as_ref()) {
        let world = entries
            .get(&panel.id)
            .map(|e| e.rect)
            .unwrap_or(Rect::UNIT);
        let rect = panel_screen_rect(s, &panel.id, world);
        if rect.w <= 0.0 || rect.h <= 0.0 || !rect.contains(pt) {
            continue;
        }
        let leaf = if !panel.selected.is_empty() {
            panel.selected.clone()
        } else {
            panel.views.first().cloned().unwrap_or_default()
        };
        // Over a panel's visible tabbar (`[data-trellis-part="tabbar"]` in `lib/panes.ts`):
        // always drop as a tab of that panel.
        if !matches!(
            trellis::tabs::bar_mode(&s.panes.ws, panel),
            trellis::tabs::BarMode::Hidden
        ) && (y - rect.y) <= tabbar_h
        {
            return Some(SidebarDragTarget {
                leaf,
                edge: DropEdge::Tab,
                rect,
            });
        }
        let fx = (x - rect.x) / rect.w;
        let fy = (y - rect.y) / rect.h;
        let edge = if fx < DRAG_EDGE_BAND {
            DropEdge::Left
        } else if fx > 1.0 - DRAG_EDGE_BAND {
            DropEdge::Right
        } else if fy < DRAG_EDGE_BAND {
            DropEdge::Top
        } else if fy > 1.0 - DRAG_EDGE_BAND {
            DropEdge::Bottom
        } else {
            DropEdge::Tab
        };
        return Some(SidebarDragTarget { leaf, edge, rect });
    }
    None
}

/// Compute the highlight rectangle a drop at `target` will occupy (`zone` in `lib/panes.ts`).
pub fn zone(target: &SidebarDragTarget) -> Rect {
    let r = target.rect;
    let hw = r.w * 0.5;
    let hh = r.h * 0.5;
    match target.edge {
        DropEdge::Left => Rect {
            x: r.x,
            y: r.y,
            w: hw,
            h: r.h,
        },
        DropEdge::Right => Rect {
            x: r.x + hw,
            y: r.y,
            w: hw,
            h: r.h,
        },
        DropEdge::Top => Rect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: hh,
        },
        DropEdge::Bottom => Rect {
            x: r.x,
            y: r.y + hh,
            w: r.w,
            h: hh,
        },
        DropEdge::Tab => r,
    }
}

// ---------------------------------------------------------------------------
// Per-Space layout persistence (`theuth.panes`, `theuth.workspaces`,
// `theuth.workspaceLayouts.v2`) & Space switching
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedWorkspacesV2 {
    version: u8,
    active_space_id: String,
    spaces: Vec<WorkspaceSpaceRecord>,
}

fn ensure_default_space(s: &mut State) {
    if s.panes.spaces.is_empty() {
        s.panes.spaces.push(WorkspaceSpaceRecord {
            id: DEFAULT_WORKSPACE_ID.to_owned(),
            name: "Main".to_owned(),
            color: None,
            layout: None,
            focused: None,
            selected: None,
            last_project: None,
        });
    }
    if s.panes.active_space_id.is_empty()
        || !s
            .panes
            .spaces
            .iter()
            .any(|sp| sp.id == s.panes.active_space_id)
    {
        s.panes.active_space_id = s.panes.spaces[0].id.clone();
    }
}

/// Sanitize a stored layout document, dropping unknown view types and normalizing empty/corrupt
/// trees so corrupt localStorage never crashes or strands the workspace.
pub fn prepare_stored(
    doc: LayoutDocument,
    known_types: &BTreeMap<String, trellis::ViewTypeDefinition>,
) -> LayoutDocument {
    if doc.schema != 1 {
        return trellis::empty_document();
    }
    trellis::persist::prepare_document(doc, known_types, MissingTypePolicy::Drop)
}

/// Parse a raw JSON string into a sanitized [`LayoutDocument`], returning `None` on corrupt JSON
/// or unsupported schema.
pub fn parse_stored_document(
    raw: &str,
    known_types: &BTreeMap<String, trellis::ViewTypeDefinition>,
) -> Option<LayoutDocument> {
    let parsed: LayoutDocument = serde_json::from_str(raw).ok()?;
    if parsed.schema != 1 {
        return None;
    }
    Some(prepare_stored(parsed, known_types))
}

/// Hydrate per-Space workspace layouts from `s.panes.ws.storage` (`theuth.workspaceLayouts.v2`,
/// falling back to legacy `theuth.workspaces` and `theuth.panes`).
pub fn hydrate_workspaces(s: &mut State) {
    let (raw_v2, raw_legacy_ws, raw_legacy_panes) = match s.panes.ws.storage.as_deref() {
        Some(st) => (
            st.get_item(WORKSPACE_LAYOUTS_V2_KEY),
            st.get_item(WORKSPACES_STORAGE_KEY),
            st.get_item(STORAGE_KEY),
        ),
        None => (None, None, None),
    };

    if let Some(raw) = raw_v2
        && let Ok(v2) = serde_json::from_str::<PersistedWorkspacesV2>(&raw)
        && !v2.spaces.is_empty()
    {
        s.panes.spaces = v2.spaces;
        s.panes.active_space_id = v2.active_space_id;
        ensure_default_space(s);
        return;
    }

    if let Some(raw) = raw_legacy_ws
        && let Ok(spaces) = serde_json::from_str::<Vec<WorkspaceSpaceRecord>>(&raw)
        && !spaces.is_empty()
    {
        s.panes.spaces = spaces;
        ensure_default_space(s);
        return;
    }

    ensure_default_space(s);

    if let Some(raw) = raw_legacy_panes
        && let Some(doc) = parse_stored_document(&raw, &s.panes.ws.options.types)
    {
        if let Some(main) = s.panes.spaces.first_mut() {
            main.layout = Some(doc);
        }
    }
}

fn persist_all_spaces(s: &mut State) {
    mark_user_mutated();
    ensure_default_space(s);
    let payload = PersistedWorkspacesV2 {
        version: 2,
        active_space_id: s.panes.active_space_id.clone(),
        spaces: s.panes.spaces.clone(),
    };
    let active_layout_json = s
        .panes
        .spaces
        .iter()
        .find(|sp| sp.id == s.panes.active_space_id)
        .and_then(|sp| sp.layout.as_ref())
        .and_then(|doc| serde_json::to_string(doc).ok());

    if let Some(ref mut storage) = s.panes.ws.storage {
        if let Ok(v2_json) = serde_json::to_string(&payload) {
            storage.set_item(WORKSPACE_LAYOUTS_V2_KEY, &v2_json);
        }
        if let Ok(legacy_ws_json) = serde_json::to_string(&s.panes.spaces) {
            storage.set_item(WORKSPACES_STORAGE_KEY, &legacy_ws_json);
        }
        match active_layout_json {
            Some(doc_json) => storage.set_item(STORAGE_KEY, &doc_json),
            None => storage.remove_item(STORAGE_KEY),
        }
    }
}

fn persist_active_workspace_focus(s: &mut State) {
    ensure_default_space(s);
    let active_id = s.panes.active_space_id.clone();
    if let Some(space) = s.panes.spaces.iter_mut().find(|sp| sp.id == active_id) {
        space.focused = s.panes.focused.clone();
        space.selected = s.panes.selected.clone();
    }
    persist_all_spaces(s);
}

pub fn save_active_workspace_layout(s: &mut State) {
    ensure_default_space(s);
    let doc = s.panes.ws.get_document();
    let active_id = s.panes.active_space_id.clone();
    if let Some(space) = s.panes.spaces.iter_mut().find(|sp| sp.id == active_id) {
        space.layout = if doc.root.is_some() && !doc.views.is_empty() {
            Some(doc)
        } else {
            None
        };
        space.focused = s.panes.focused.clone();
        space.selected = s.panes.selected.clone();
    }
    persist_all_spaces(s);
}

pub fn active_workspace_layout(s: &State) -> Option<LayoutDocument> {
    s.panes
        .spaces
        .iter()
        .find(|sp| sp.id == s.panes.active_space_id)
        .and_then(|sp| sp.layout.clone())
}

fn apply_space_focus_selection(s: &mut State, target: &WorkspaceSpaceRecord) {
    let next_focused = target
        .focused
        .clone()
        .filter(|f| !is_frame(f) && s.panes.leaves.contains(f))
        .or_else(|| s.panes.leaves.iter().find(|l| !is_frame(l)).cloned());
    let next_selected = target
        .selected
        .clone()
        .filter(|sel| s.panes.leaves.contains(sel))
        .or_else(|| next_focused.clone())
        .or_else(|| s.panes.first.clone());
    s.panes.focused = next_focused;
    s.panes.selected = next_selected.clone();
    if let Some(ref sel) = next_selected {
        s.panes.ws.select(sel);
    }
}

/// Switch active Space (`switchWorkspace` in `lib/panes.ts`): saves the outgoing Space's layout,
/// focus, and selection, clears transient MRU/closed state, loads the incoming Space's saved
/// layout without animation, and restores its focused chat & selected tab.
pub fn switch_space(s: &mut State, space_id: &str, tx: &mut Tx) {
    mark_user_mutated();
    ensure_default_space(s);
    if s.panes.active_space_id == space_id {
        return;
    }

    // Save outgoing space before switching.
    save_active_workspace_layout(s);

    // Ensure target space record exists (sync name/color from `s.pickers.lenses` if present).
    if !s.panes.spaces.iter().any(|sp| sp.id == space_id) {
        let lens = s.pickers.lenses.iter().find(|l| l.id == space_id);
        s.panes.spaces.push(WorkspaceSpaceRecord {
            id: space_id.to_owned(),
            name: lens
                .map(|l| l.name.clone())
                .unwrap_or_else(|| space_id.to_owned()),
            color: lens.and_then(|l| l.color.clone()),
            layout: None,
            focused: None,
            selected: None,
            last_project: None,
        });
    }

    let target = s
        .panes
        .spaces
        .iter()
        .find(|sp| sp.id == space_id)
        .cloned()
        .unwrap();

    let next_doc = target
        .layout
        .clone()
        .map(|doc| prepare_stored(doc, &s.panes.ws.options.types))
        .unwrap_or_else(trellis::empty_document);

    if let Ok(mut rt) = runtime().lock() {
        rt.used.clear();
        rt.unrecorded.clear();
        rt.restored_route_session = target.focused.clone();
    }

    s.panes.space_switch_in_flight = true;
    s.panes.active_space_id = space_id.to_owned();
    s.panes.closed_stack.clear();
    s.panes.sidebar_drag = None;
    s.panes.last_panel_by_kind.clear();

    s.panes.ws.set_document(next_doc, false);
    let _ = s.panes.ws.drain_events();
    mirror_from_workspace(s);
    apply_space_focus_selection(s, &target);

    s.panes.space_switch_in_flight = false;
    persist_all_spaces(s);

    // Follow space switch route when a real chat session is focused in the incoming space.
    if let Some(foc) = s.panes.focused.clone()
        && !is_draft(&foc)
        && !is_frame(&foc)
        && s.route != Route::Session(foc.clone())
    {
        s.route = Route::Session(foc.clone());
        s.rpc.focus_session(Some(foc.clone()));
        crate::session::ensure_loaded(s, &foc);
        tx.set_title(format!("{} — {foc}", crate::app::WINDOW_TITLE));
    }
    arm_active_wakes(s, tx);
}

/// Remove a deleted `session_id` (and all tiles owned by it) from every Space's persisted layout
/// and from the live workspace. Mirrors `pruneSessionFromAllWorkspaces` in `lib/panes.ts`.
pub fn prune_session_from_all_workspaces(s: &mut State, session_id: &str) {
    // 1. Prune from live workspace first.
    let live_doc = s.panes.ws.get_document();
    let live_ids: Vec<LeafId> = live_doc
        .views
        .iter()
        .filter(|(leaf, rec)| *leaf == session_id || owner_of(leaf, Some(rec)) == session_id)
        .map(|(leaf, _)| leaf.clone())
        .collect();
    if !live_ids.is_empty() {
        close_leaves(s, &live_ids, false, false);
    }
    lib_tiles::close_session_tiles(s, session_id);

    // 2. Prune from every persisted space layout.
    for space in &mut s.panes.spaces {
        if let Some(mut doc) = space.layout.take() {
            let to_remove: Vec<LeafId> = doc
                .views
                .iter()
                .filter(|(leaf, rec)| {
                    *leaf == session_id || owner_of(leaf, Some(rec)) == session_id
                })
                .map(|(leaf, _)| leaf.clone())
                .collect();
            for leaf in &to_remove {
                doc = trellis::document::close_view(&doc, leaf);
            }
            if doc.root.is_some() && !doc.views.is_empty() {
                space.layout = Some(doc);
            } else {
                space.layout = None;
            }
        }
        if space.focused.as_deref() == Some(session_id) {
            space.focused = space
                .layout
                .as_ref()
                .and_then(|d| order_of_doc(d).into_iter().find(|l| !is_frame(l)));
        }
        if space.selected.as_deref() == Some(session_id) {
            space.selected = space.focused.clone();
        }
    }

    persist_all_spaces(s);
}

/// Chat leaves persisted for the active workspace (or legacy `theuth.panes`).
pub fn stored_chat_leaves(s: &State) -> Vec<LeafId> {
    if let Some(doc) = active_workspace_layout(s) {
        return doc
            .views
            .iter()
            .filter(|(_, v)| v.view_type == CHAT_TYPE)
            .map(|(id, _)| id.clone())
            .collect();
    }
    if let Some(storage) = s.panes.ws.storage.as_deref()
        && let Some(raw) = storage.get_item(STORAGE_KEY)
        && let Ok(doc) = serde_json::from_str::<LayoutDocument>(&raw)
    {
        return doc
            .views
            .iter()
            .filter(|(_, v)| v.view_type == CHAT_TYPE)
            .map(|(id, _)| id.clone())
            .collect();
    }
    Vec::new()
}

// ---------------------------------------------------------------------------
// Web frame placement (`place_web`, `close_web`)
// ---------------------------------------------------------------------------

/// Place web frame `web_id` as a tab of the panel holding existing web frames (`group_view`), else
/// to the right of `session`'s pane. If already open, reveals it. Returns `false` if `session`
/// has no pane in the workspace. Mirrors `placeWeb` in `lib/panes.ts`.
pub fn place_web(s: &mut State, session: &str, web_id: &str) -> bool {
    let leaf = web_leaf(web_id);
    if s.panes.leaves.contains(&leaf) {
        reveal_view(s, &leaf);
        return true;
    }
    if !s.panes.leaves.iter().any(|l| l == session) {
        return false;
    }
    let mut params = web_params(web_id);
    params.insert("session".to_owned(), Value::String(session.to_owned()));
    let title = s
        .panes
        .web_views
        .get(web_id)
        .map(|w| w.title.clone())
        .filter(|t| !t.is_empty());

    group_view(s, leaf.clone(), WEB_TYPE, params.clone(), title.clone())
        || place_view(s, session, leaf, DropEdge::Right, WEB_TYPE, params, title)
}

/// Close web frame `web_id` and remove its entry from `State::panes.web_views`.
pub fn close_web(s: &mut State, web_id: &str) {
    let leaf = web_leaf(web_id);
    close_leaves(s, &[leaf], false, false);
    s.panes.web_views.remove(web_id);
}

// ---------------------------------------------------------------------------
// Agent layout serialization & operations (`serialize_layout`, `apply_layout_op`)
// ---------------------------------------------------------------------------

fn pane_title_of(s: &State, id: &str, record: Option<&ViewRecord>) -> String {
    let props = record
        .and_then(|r| r.params.as_ref())
        .and_then(|p| p.get("props"));
    if record.is_some_and(|r| r.view_type == TileKind::View.trellis_type()) {
        let path = props
            .and_then(|p| p.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("/");
        let explicit = props.and_then(|p| p.get("title")).and_then(|v| v.as_str());
        return lib_layout_agent::view_title(path, explicit);
    }
    if let Some(live) = s
        .panes
        .ws
        .view_info(id)
        .map(|v| v.title)
        .filter(|t| !t.is_empty())
    {
        return live;
    }
    if let Some(rec_title) = record.and_then(|r| r.title.clone()).filter(|t| !t.is_empty()) {
        return rec_title;
    }
    if let Some(wid) = web_id(id) {
        return s
            .panes
            .web_views
            .get(wid)
            .map(|w| w.title.clone())
            .unwrap_or_default();
    }
    if is_draft(id) {
        return "New chat".to_owned();
    }
    if let Some(tid) = tile_of(id) {
        if let Some(tile) = s.panes.tiles.get(tid)
            && !tile.title.is_empty()
        {
            return tile.title.clone();
        }
        for key in ["title", "label", "name"] {
            if let Some(label) = props
                .and_then(|p| p.get(key))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                return label.to_owned();
            }
        }
        return record
            .and_then(|r| r.view_type.strip_prefix("tile:"))
            .unwrap_or("")
            .to_owned();
    }
    session_title_for(s, id).unwrap_or_default()
}

/// Snapshot the current workspace layout for `pane_list` / `list` layout commands.
/// Matches `serializeLayout` in `lib/panes.ts` 1:1.
pub fn serialize_layout(s: &State, active_route: &str) -> Value {
    let doc = s.panes.ws.get_document();
    let mut panel_by_leaf: HashMap<&str, &PanelNode> = HashMap::new();
    for panel in panels_of_node(doc.root.as_ref()) {
        for v in &panel.views {
            panel_by_leaf.insert(v.as_str(), panel);
        }
    }

    let panes: Vec<Value> = s
        .panes
        .leaves
        .iter()
        .map(|id| {
            let record = doc.views.get(id);
            let panel = panel_by_leaf.get(id.as_str()).copied();
            let kind = record
                .map(|r| r.view_type.clone())
                .unwrap_or_else(|| {
                    if is_web(id) {
                        WEB_TYPE.to_owned()
                    } else if is_draft(id) {
                        DRAFT_TYPE.to_owned()
                    } else {
                        CHAT_TYPE.to_owned()
                    }
                });
            let tab_index: i64 = panel
                .and_then(|p| p.views.iter().position(|v| v == id))
                .map(|i| i as i64)
                .unwrap_or(-1);
            let mut obj = Map::new();
            obj.insert("id".into(), Value::String(id.clone()));
            obj.insert("kind".into(), Value::String(kind.clone()));
            obj.insert("title".into(), Value::String(pane_title_of(s, id, record)));
            obj.insert("session".into(), Value::String(owner_of(id, record)));
            obj.insert(
                "panel_id".into(),
                panel
                    .map(|p| Value::String(p.id.clone()))
                    .unwrap_or(Value::Null),
            );
            obj.insert(
                "active_in_panel".into(),
                Value::Bool(panel.is_some_and(|p| p.selected == *id)),
            );
            obj.insert("tab_index".into(), json!(tab_index));
            if kind == TileKind::View.trellis_type()
                && let Some(path) = record
                    .and_then(|r| r.params.as_ref())
                    .and_then(|p| p.get("props"))
                    .and_then(|p| p.get("path"))
                    .and_then(|v| v.as_str())
            {
                obj.insert("path".into(), Value::String(path.to_owned()));
            }
            Value::Object(obj)
        })
        .collect();

    json!({
        "active_route": active_route,
        "workspace_mounted": true,
        "focused": s.panes.focused,
        "selected": s.panes.selected,
        "panes": panes,
        "tree": doc.root,
        "available_views": lib_layout_agent::available_views(),
    })
}

fn resize_in_tree(node: &LayoutNode, panel_id: &str, share: f64) -> (LayoutNode, bool, bool) {
    match node {
        LayoutNode::Panel(p) => (node.clone(), false, p.id == panel_id),
        LayoutNode::Stage(st) => {
            let Some(ref child) = st.child else {
                return (node.clone(), false, false);
            };
            let (next_child, resized, found) = resize_in_tree(child, panel_id, share);
            if !resized {
                return (node.clone(), false, found);
            }
            let mut updated = st.clone();
            updated.child = Some(Box::new(next_child));
            (LayoutNode::Stage(updated), true, true)
        }
        LayoutNode::Split(sp) => {
            for (i, child) in sp.children.iter().enumerate() {
                let (next_child, resized, found) = resize_in_tree(child, panel_id, share);
                if resized {
                    let mut updated = sp.clone();
                    updated.children[i] = next_child;
                    return (LayoutNode::Split(updated), true, true);
                }
                if found {
                    if sp.children.len() < 2 {
                        return (node.clone(), false, true);
                    }
                    let n = sp.children.len();
                    let old: Vec<f64> = if sp.weights.len() == n {
                        sp.weights.clone()
                    } else {
                        vec![1.0 / (n as f64); n]
                    };
                    let other_sum: f64 = old
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, w)| *w)
                        .sum();
                    let rest = 1.0 - share;
                    let weights: Vec<f64> = old
                        .iter()
                        .enumerate()
                        .map(|(j, &w)| {
                            if j == i {
                                share
                            } else if other_sum > 0.0 {
                                (w / other_sum) * rest
                            } else {
                                rest / ((n - 1) as f64)
                            }
                        })
                        .collect();
                    let mut updated: SplitNode = sp.clone();
                    updated.weights = weights;
                    return (LayoutNode::Split(updated), true, true);
                }
            }
            (node.clone(), false, false)
        }
    }
}

/// Full `open_view` executor supporting `target` and `focus` (called by both `apply_layout_op`
/// and `lib_layout_agent::apply_wire_layout_op`).
#[allow(clippy::too_many_arguments)]
pub fn apply_open_view_op(
    s: &mut State,
    raw_path: &str,
    explicit_title: Option<&str>,
    placement: Option<PanePlacement>,
    target: Option<&str>,
    focus: bool,
    calling_session: Option<&str>,
    tx: &mut Tx,
) -> LayoutCommandAnswer {
    let normalized = match lib_layout_agent::validate_view_path(raw_path) {
        Ok(p) => p,
        Err(reason) => {
            return LayoutCommandAnswer {
                ok: false,
                error: Some(reason),
                layout: Value::Null,
            };
        }
    };

    if let Some(t) = target
        && !s.panes.leaves.iter().any(|l| l == t)
    {
        return LayoutCommandAnswer {
            ok: false,
            error: Some(format!("target pane not found: {t}")),
            layout: Value::Null,
        };
    }

    let edge = placement_to_edge(placement);
    let is_replace = matches!(placement, Some(PanePlacement::Replace));
    let session = calling_session.unwrap_or("");
    let anchor = target
        .map(str::to_owned)
        .or_else(|| {
            if !session.is_empty() && s.panes.leaves.iter().any(|l| l == session) {
                Some(session.to_owned())
            } else {
                None
            }
        })
        .or_else(|| s.panes.focused.clone())
        .or_else(|| s.panes.selected.clone())
        .or_else(|| s.panes.leaves.first().cloned())
        .unwrap_or_default();

    // Case 1: chat session route (`/c/<id>`, `/sessions/<id>`, `/session/<id>`).
    if let Some(chat_session) = lib_layout_agent::parse_session_view_path(&normalized) {
        if edge == DropEdge::Tab && !anchor.is_empty() && !is_frame(&anchor) {
            return LayoutCommandAnswer {
                ok: false,
                error: Some(
                    "chat tabs are user-only; split instead of tabbing chats together".into(),
                ),
                layout: Value::Null,
            };
        }

        let leaf = chat_session;
        let reused = s.panes.leaves.contains(&leaf);
        let prev_focused = s.panes.focused.clone();
        let prev_selected = s.panes.selected.clone();
        let params = chat_params(&leaf);
        let live_title = pane_title_of(s, &leaf, s.panes.ws.get_document().views.get(&leaf));
        let title = explicit_title
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                if !live_title.is_empty() && live_title != CHAT_TYPE {
                    Some(live_title)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| lib_layout_agent::view_title(&normalized, None));

        if is_replace && !anchor.is_empty() {
            replace_view_in_place(s, &anchor, leaf.clone(), CHAT_TYPE, params, Some(title.clone()));
        } else if reused {
            if target.is_some() || placement.is_some_and(|p| p != PanePlacement::Beside) {
                if anchor != leaf {
                    place_view(s, &anchor, leaf.clone(), edge, CHAT_TYPE, params, Some(title.clone()));
                } else {
                    reveal_view(s, &leaf);
                }
            } else {
                reveal_view(s, &leaf);
            }
        } else {
            let place_edge = if placement.is_some() {
                edge
            } else {
                DropEdge::Right
            };
            place_view(s, &anchor, leaf.clone(), place_edge, CHAT_TYPE, params, Some(title.clone()));
        }

        let replaced_focused = is_replace
            && prev_focused
                .as_ref()
                .is_some_and(|pf| !s.panes.leaves.contains(pf));
        if replaced_focused {
            s.panes.focused = Some(leaf.clone());
            s.panes.selected = Some(leaf.clone());
            if !is_draft(&leaf) {
                s.route = Route::Session(leaf.clone());
                tx.set_title(format!("{} — {leaf}", crate::app::WINDOW_TITLE));
            }
        } else {
            let next_focused = prev_focused
                .filter(|pf| s.panes.leaves.contains(pf))
                .or_else(|| s.panes.focused.clone())
                .or_else(|| Some(leaf.clone()));
            let next_selected = if focus {
                reveal_view(s, &leaf);
                Some(leaf.clone())
            } else {
                prev_selected
                    .filter(|ps| s.panes.leaves.contains(ps))
                    .or_else(|| s.panes.selected.clone())
            };
            s.panes.focused = next_focused;
            s.panes.selected = next_selected;
        }

        return LayoutCommandAnswer {
            ok: true,
            error: None,
            layout: json!({
                "pane": leaf,
                "path": normalized,
                "title": title,
                "reused": reused,
            }),
        };
    }

    // Case 2: app view route (`/tasks`, `/projects`, `/notes/<id>`, etc.).
    let title = lib_layout_agent::view_title(&normalized, explicit_title);
    let mut props_map = Map::new();
    props_map.insert("path".into(), Value::String(normalized.clone()));
    if let Some(t) = explicit_title.map(str::trim).filter(|t| !t.is_empty()) {
        props_map.insert("title".into(), Value::String(t.to_owned()));
    }
    let props = Value::Object(props_map);
    let tid = lib_tiles::tile_id_str("view", "", Some(&normalized));
    let leaf = tile_leaf(&tid);
    let view_type = TileKind::View.trellis_type();
    let params = lib_tiles::tile_params("", &props);
    let reused = s.panes.leaves.contains(&leaf);
    let now_ms = crate::composer_meta::money::now_ms() as f64;

    s.panes.tiles.insert(
        tid.clone(),
        TileRecord {
            id: tid,
            kind: TileKind::View,
            host_session: String::new(),
            key: normalized.clone(),
            title: title.clone(),
            subtitle: None,
            props: props.clone(),
            arrived_at_ms: now_ms,
        },
    );

    if is_replace && !anchor.is_empty() {
        replace_view_in_place(s, &anchor, leaf.clone(), &view_type, params, Some(title.clone()));
    } else if reused {
        let mut patch = Map::new();
        patch.insert("props".into(), props);
        s.panes.ws.set_params(&leaf, patch);
        s.panes.ws.set_title(&leaf, title.clone());
        if target.is_some() || placement.is_some_and(|p| p != PanePlacement::Beside) {
            place_view(s, &anchor, leaf.clone(), edge, &view_type, params, Some(title.clone()));
        } else {
            reveal_view(s, &leaf);
        }
    } else if target.is_none() && placement.is_none_or(|p| p == PanePlacement::Beside) {
        if !group_view(s, leaf.clone(), &view_type, params.clone(), Some(title.clone())) {
            place_view(s, &anchor, leaf.clone(), DropEdge::Right, &view_type, params, Some(title.clone()));
        }
    } else {
        place_view(s, &anchor, leaf.clone(), edge, &view_type, params, Some(title.clone()));
    }

    if focus {
        // Frames are selected-only (`focused` always stays on a chat/draft leaf).
        reveal_view(s, &leaf);
        select_leaf(s, &leaf);
    }

    LayoutCommandAnswer {
        ok: true,
        error: None,
        layout: json!({
            "pane": leaf,
            "path": normalized,
            "title": title,
            "reused": reused,
        }),
    }
}

/// Execute an agent [`LayoutOp`] enforcing all standing invariants:
/// - chat tabs are user-only (refuse tabbing chat onto chat)
/// - `focused` stays a chat/draft leaf (never a frame)
/// - the last remaining pane cannot be closed
/// - `resize` rejects `share <= 0.0 || share >= 1.0` or non-split panes.
pub fn apply_layout_op(s: &mut State, op: LayoutOp, tx: &mut Tx) -> LayoutCommandAnswer {
    match op {
        LayoutOp::OpenView {
            path,
            title,
            placement,
            calling_session,
        } => apply_open_view_op(
            s,
            &path,
            title.as_deref(),
            placement,
            None,
            false,
            calling_session.as_deref(),
            tx,
        ),
        LayoutOp::Close { pane_id } => {
            if !s.panes.leaves.contains(&pane_id) {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some(format!("pane not found: {pane_id}")),
                    layout: Value::Null,
                };
            }
            if s.panes.leaves.len() <= 1 {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some("cannot close the last remaining pane".into()),
                    layout: Value::Null,
                };
            }
            close_leaves(s, &[pane_id.clone()], true, false);
            if let Some(ref next) = s.panes.focused
                && !is_draft(next)
                && !is_frame(next)
            {
                s.route = Route::Session(next.clone());
                tx.set_title(format!("{} — {next}", crate::app::WINDOW_TITLE));
            }
            LayoutCommandAnswer {
                ok: true,
                error: None,
                layout: json!({ "closed": pane_id }),
            }
        }
        LayoutOp::Focus { pane_id } => {
            if !s.panes.leaves.contains(&pane_id) {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some(format!("pane not found: {pane_id}")),
                    layout: Value::Null,
                };
            }
            reveal_view(s, &pane_id);
            select_leaf(s, &pane_id);
            if !is_frame(&pane_id) {
                focus_leaf(s, &pane_id);
                if !is_draft(&pane_id) {
                    s.route = Route::Session(pane_id.clone());
                    tx.set_title(format!("{} — {pane_id}", crate::app::WINDOW_TITLE));
                }
            }
            LayoutCommandAnswer {
                ok: true,
                error: None,
                layout: json!({ "focused": pane_id }),
            }
        }
        LayoutOp::Move {
            pane_id,
            target_pane_id,
            edge,
        } => {
            if !s.panes.leaves.contains(&pane_id) {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some(format!("pane not found: {pane_id}")),
                    layout: Value::Null,
                };
            }
            if !s.panes.leaves.contains(&target_pane_id) {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some(format!("target pane not found: {target_pane_id}")),
                    layout: Value::Null,
                };
            }
            let drop_edge = placement_to_edge(Some(edge));
            if drop_edge == DropEdge::Tab && !is_frame(&pane_id) && !is_frame(&target_pane_id) {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some(
                        "chat tabs are user-only; split instead of tabbing chats together".into(),
                    ),
                    layout: Value::Null,
                };
            }
            if pane_id != target_pane_id {
                let doc = s.panes.ws.get_document();
                let (view_type, params, title) = match doc.views.get(&pane_id) {
                    Some(rec) => (
                        rec.view_type.clone(),
                        rec.params.clone().unwrap_or_default(),
                        rec.title.clone(),
                    ),
                    None => (CHAT_TYPE.to_owned(), chat_params(&pane_id), None),
                };
                place_view(
                    s,
                    &target_pane_id,
                    pane_id.clone(),
                    drop_edge,
                    &view_type,
                    params,
                    title,
                );
            }
            LayoutCommandAnswer {
                ok: true,
                error: None,
                layout: json!({
                    "moved": pane_id,
                    "target": target_pane_id,
                    "edge": drop_edge,
                }),
            }
        }
        LayoutOp::Resize { pane_id, share } => {
            if !s.panes.leaves.contains(&pane_id) {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some(format!("pane not found: {pane_id}")),
                    layout: Value::Null,
                };
            }
            if !share.is_finite() || share <= 0.0 || share >= 1.0 {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some("share must be between 0 and 1".into()),
                    layout: Value::Null,
                };
            }
            let doc = s.panes.ws.get_document();
            let Some(panel) = panel_of_leaf(doc.root.as_ref(), &pane_id) else {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some(format!("pane not laid out: {pane_id}")),
                    layout: Value::Null,
                };
            };
            let Some(ref root) = doc.root else {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some(format!("pane not laid out: {pane_id}")),
                    layout: Value::Null,
                };
            };
            let (next_root, resized, _) = resize_in_tree(root, &panel.id, share);
            if !resized {
                return LayoutCommandAnswer {
                    ok: false,
                    error: Some("pane is not in a split; nothing to resize".into()),
                    layout: Value::Null,
                };
            }
            let mut next_doc = doc.clone();
            next_doc.root = Some(next_root);
            s.panes.ws.set_document(next_doc, false);
            mirror_from_workspace(s);
            save_active_workspace_layout(s);
            LayoutCommandAnswer {
                ok: true,
                error: None,
                layout: json!({
                    "resized": pane_id,
                    "share": share,
                }),
            }
        }
    }
}

pub fn placement_to_edge(p: Option<PanePlacement>) -> DropEdge {
    match p {
        Some(PanePlacement::Left) => DropEdge::Left,
        Some(PanePlacement::Top) => DropEdge::Top,
        Some(PanePlacement::Bottom) => DropEdge::Bottom,
        Some(PanePlacement::Tab) => DropEdge::Tab,
        _ => DropEdge::Right,
    }
}

pub fn drop_edge_to_trellis(edge: DropEdge) -> Option<Edge> {
    match edge {
        DropEdge::Left => Some(Edge::Left),
        DropEdge::Right => Some(Edge::Right),
        DropEdge::Top => Some(Edge::Top),
        DropEdge::Bottom => Some(Edge::Bottom),
        DropEdge::Tab => None,
    }
}
