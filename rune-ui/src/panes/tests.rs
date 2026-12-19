//! Headless Rust tests pinning ALL 9 theuth Trellis test suites:
//! 1. `crates/desktop/ui/src/lib/tiles.test.ts`
//! 2. `crates/desktop/ui/src/lib/tile-groups.test.ts`
//! 3. `crates/desktop/ui/src/lib/chat-tabs.test.ts`
//! 4. `crates/desktop/ui/src/lib/space-tabs.test.ts`
//! 5. `crates/desktop/ui/src/lib/layout-agent.test.ts`
//! 6. `crates/desktop/ui/src/lib/panes.testing.ts` (shared test harness `tiling` / `untile`)
//! 7. `crates/desktop/ui/src/components/chat/Panes.test.ts`
//! 8. `crates/desktop/ui/src/components/chat/PanesTabClose.test.ts`
//! 9. `crates/desktop/ui/src/components/sidebar/sidebar-tabs.test.ts`
//! Owned by lane `panes-adapter-core`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use rune::{Cx, El, Env, Runtime, Tx, col};
use serde_json::{Value, json};
use trellis::{
    Axis, BuiltInMenuId, Edge, LayoutDocument, LayoutNode, MenuEntry, MenuItem, PanelMenuContext,
    PanelNode, Placement, Rect, Region, StorageBackend, menu::MenuAction,
};

use crate::app::{Route, State};
use crate::panes::lib_layout_agent::{
    active_route_string, apply_wire_layout_op, available_views, on_event, parse_session_view_path,
    reset_handled_calls, validate_view_path, view_title,
};
use crate::panes::lib_panes::{
    active_pane_leaf, active_workspace_layout, apply_layout_op, chat_leaves, chat_params,
    close_focused_view, close_leaves, close_web, configure_workspace, end_drag,
    first_panel_id_of_doc, focus_leaf, group_view, hydrate_workspaces, is_draft, is_frame,
    is_tile, is_web, mirror_from_workspace, move_drag, new_draft_id, open_chat,
    open_tab_in_active_pane, panel_of_leaf, parse_stored_document, picked, place_payload,
    place_view, place_web, prepare_stored, prune_session_from_all_workspaces, reopen_closed,
    replace_view_in_place, reset_runtime_bookkeeping, reveal_view, save_active_workspace_layout,
    select_leaf, serialize_layout, start, start_payload_drag, switch_space, target_at, tile_leaf,
    tile_of, web_leaf, zone,
};
use crate::panes::lib_tile_arrival::{
    ARRIVAL_MS, arrival_progress, mark_arrived, mark_leaf_arrived, reset_arrivals,
    take_pending_arrival, tick_arrivals,
};
use crate::panes::lib_tile_shell::{
    corner_tab_inset, ends_shell_on_close, keep_shell_on_close, needs_corner_pad,
    reset_shell_tracking, terminal_of_path,
};
use crate::panes::lib_tiles::{
    ALL_TILE_KINDS, OpenTileOpts, close_all_tiles, close_session_tiles, close_tile,
    decode_uri_component, encode_uri_component, open_tile_of, open_tile_opts, parse_tile_kind,
    promote_draft, set_tile_props, tile_id, tile_id_str, tileable, tiles,
};
use crate::panes::pane_leaf::register_theuth_view_types;
use crate::panes::panes::customize_panel_menu;
use crate::panes::{
    CHAT_TYPE, CLOSED_MAX, DragPayload, DropEdge, INSET_TARGET, LeafId, STORAGE_KEY, TileKind,
    TileRecord, WORKSPACE_LAYOUTS_V2_KEY, WORKSPACES_STORAGE_KEY, WebViewEntry,
    WorkspaceSpaceRecord,
};
use crate::wire;

// ---------------------------------------------------------------------------
// Test serialization & shared memory storage (`panes.testing.ts` harness)
// ---------------------------------------------------------------------------

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn lock_panes_tests() -> MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Default)]
struct SharedMemoryStorage {
    map: Arc<Mutex<BTreeMap<String, String>>>,
}

impl SharedMemoryStorage {
    fn new() -> Self {
        Self::default()
    }

    fn get(&self, key: &str) -> Option<String> {
        self.map.lock().unwrap().get(key).cloned()
    }

    fn set(&self, key: &str, value: &str) {
        self.map
            .lock()
            .unwrap()
            .insert(key.to_owned(), value.to_owned());
    }

    fn remove(&self, key: &str) {
        self.map.lock().unwrap().remove(key);
    }
}

impl StorageBackend for SharedMemoryStorage {
    fn get_item(&self, key: &str) -> Option<String> {
        self.get(key)
    }

    fn set_item(&mut self, key: &str, value: &str) {
        self.set(key, value);
    }

    fn remove_item(&mut self, key: &str) {
        self.remove(key);
    }
}

fn noop_view(_: &State, _: &mut Cx<State>) -> El {
    col()
}

/// Run a closure requiring `(&mut State, &mut Tx)` inside a hermetic headless Rune runtime.
fn with_tx<R>(s: &mut State, f: impl FnOnce(&mut State, &mut Tx) -> R) -> R {
    let taken = std::mem::take(s);
    let mut rt = Runtime::new(taken, noop_view, (1280.0, 800.0), Env::new(true, 1.0));
    let mut out: Option<R> = None;
    rt.update(|st, tx| {
        out = Some(f(st, tx));
    });
    *s = rt.state;
    out.expect("Runtime::update executes synchronously")
}

fn reset_all_statics() {
    reset_runtime_bookkeeping();
    reset_arrivals();
    reset_shell_tracking();
    reset_handled_calls();
}

/// Shared harness mirroring `tiling(leaves)` in `crates/desktop/ui/src/lib/panes.testing.ts`.
fn tiling(leaves: &[&str]) -> State {
    let storage = SharedMemoryStorage::new();
    tiling_with_storage(leaves, storage, false)
}

fn tiling_with_storage(
    leaves: &[&str],
    storage: SharedMemoryStorage,
    persisted: bool,
) -> State {
    reset_all_statics();
    let mut s = State::default();
    s.panes.ws.storage = Some(Box::new(storage));
    s.panes.ws.set_viewport(1200.0, 800.0);

    if persisted {
        start(&mut s);
        s.panes.ws.set_viewport(1200.0, 800.0);
        return s;
    }

    configure_workspace(&mut s, None);
    s.panes.ws.set_viewport(1200.0, 800.0);
    hydrate_workspaces(&mut s);

    if !leaves.is_empty() {
        let mut prev = String::new();
        for leaf in leaves {
            place_view(
                &mut s,
                &prev,
                (*leaf).to_owned(),
                DropEdge::Right,
                CHAT_TYPE,
                chat_params(leaf),
                None,
            );
            prev = (*leaf).to_owned();
        }
        let first = leaves[0].to_owned();
        s.panes.focused = Some(first);
        s.panes.selected = None;
        save_active_workspace_layout(&mut s);
    }
    s
}

/// Tear down the workspace and clear mirrored panes (`untile()` in `panes.testing.ts`).
fn untile(s: &mut State) {
    save_active_workspace_layout(s);
    reset_all_statics();
    s.panes.leaves.clear();
    s.panes.first = None;
    s.panes.focused = None;
    s.panes.selected = None;
    s.panes.tiles.clear();
    s.panes.closed_stack.clear();
    s.panes.sidebar_drag = None;
    s.panes.ws.set_document(trellis::empty_document(), false);
}

/// Format layout tree like `tiles.test.ts` (`x(...)`, `y(...)`, `a|b`, no `*` marker).
fn shape_plain(s: &State) -> String {
    fn walk(node: Option<&LayoutNode>) -> String {
        match node {
            None => String::new(),
            Some(LayoutNode::Panel(p)) => p.views.join("|"),
            Some(LayoutNode::Stage(st)) => walk(st.child.as_deref()),
            Some(LayoutNode::Split(sp)) => {
                let axis = match sp.axis {
                    Axis::X => "x",
                    Axis::Y => "y",
                };
                let parts: Vec<String> = sp.children.iter().map(|c| walk(Some(c))).collect();
                format!("{axis}({})", parts.join(", "))
            }
        }
    }
    let doc = s.panes.ws.get_document();
    walk(doc.root.as_ref())
}

/// Format layout tree like `tile-groups.test.ts` / `chat-tabs.test.ts` / `space-tabs.test.ts`,
/// marking the active tab with `*` when a panel has 2+ tabs.
fn shape(s: &State) -> String {
    fn walk(node: Option<&LayoutNode>) -> String {
        match node {
            None => String::new(),
            Some(LayoutNode::Panel(p)) => {
                if p.views.len() < 2 {
                    p.views.join("")
                } else {
                    p.views
                        .iter()
                        .map(|v| {
                            if v == &p.selected {
                                format!("{v}*")
                            } else {
                                v.clone()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("|")
                }
            }
            Some(LayoutNode::Stage(st)) => walk(st.child.as_deref()),
            Some(LayoutNode::Split(sp)) => {
                let axis = match sp.axis {
                    Axis::X => "x",
                    Axis::Y => "y",
                };
                let parts: Vec<String> = sp.children.iter().map(|c| walk(Some(c))).collect();
                format!("{axis}({})", parts.join(", "))
            }
        }
    }
    let doc = s.panes.ws.get_document();
    walk(doc.root.as_ref())
}

fn panel_of(s: &State, leaf: &str) -> PanelNode {
    let doc = s.panes.ws.get_document();
    panel_of_leaf(doc.root.as_ref(), leaf)
        .cloned()
        .unwrap_or_else(|| panic!("expected panel containing leaf '{leaf}'"))
}

fn t_leaf(kind: &str, session: &str, key: Option<&str>) -> LeafId {
    tile_leaf(&tile_id_str(kind, session, key))
}

fn open_web(s: &mut State, id: &str, session: &str) -> bool {
    s.panes.web_views.insert(
        id.to_owned(),
        WebViewEntry {
            id: id.to_owned(),
            session: session.to_owned(),
            url: format!("https://{id}.example/"),
            title: id.to_owned(),
            ..Default::default()
        },
    );
    place_web(s, session, id)
}

fn open_file(s: &mut State, key: &str, session: &str) -> Option<String> {
    open_tile_opts(
        s,
        OpenTileOpts::new("file", session)
            .with_key(key)
            .with_props(json!({ "path": format!("/{key}") })),
    )
}

fn add_space(s: &mut State, id: &str, name: &str) {
    s.panes.spaces.push(WorkspaceSpaceRecord {
        id: id.to_owned(),
        name: name.to_owned(),
        color: None,
        layout: None,
        focused: None,
        selected: None,
        last_project: None,
    });
}

// ===========================================================================
// 1. tiles.test.ts
// ===========================================================================

#[test]
fn tiles_deterministic_id_and_reuse_semantics() {
    let _g = lock_panes_tests();

    // Deterministic URI-encoded tile IDs (including special chars `:`, `/`, space).
    // Matches `makeTileId = (kind, session, key = '') => [kind, session, key].map(encodeURIComponent).join(':')`.
    assert_eq!(tile_id_str("artifact", "a", None), "artifact:a:");
    assert_eq!(tile_id_str("skill", "a", Some("x")), "skill:a:x");
    assert_eq!(
        tile_id_str("view", "", Some("/tasks/t-1?a=b c")),
        format!("view::{}", encode_uri_component("/tasks/t-1?a=b c"))
    );
    assert_eq!(
        decode_uri_component(&encode_uri_component("/tasks/a:b c?x=1&y=2")),
        "/tasks/a:b c?x=1&y=2"
    );
    assert_eq!(tile_id(TileKind::TasksGraph, "s1", None), "tasksGraph:s1:");
    assert_eq!(parse_tile_kind("tasks-graph"), Some(TileKind::TasksGraph));
    assert_eq!(parse_tile_kind("new-task"), Some(TileKind::NewTask));
    assert_eq!(parse_tile_kind("job-terminal"), Some(TileKind::Terminals));
    assert_eq!(parse_tile_kind("job-log"), Some(TileKind::Jobs));
    assert_eq!(ALL_TILE_KINDS.len(), 24);

    // Tile opens right of its chat; opening again reuses it with new props, never a second one.
    let mut s = tiling(&["a"]);
    let id1 = open_tile_opts(
        &mut s,
        OpenTileOpts::new("artifact", "a").with_props(json!({ "callId": "c1" })),
    );
    assert_eq!(id1, Some(tile_id_str("artifact", "a", None)));
    assert_eq!(shape_plain(&s), format!("x(a, {})", t_leaf("artifact", "a", None)));

    open_tile_opts(
        &mut s,
        OpenTileOpts::new("artifact", "a").with_props(json!({ "callId": "c2" })),
    );
    assert_eq!(s.panes.leaves, vec!["a".to_owned(), t_leaf("artifact", "a", None)]);
    assert_eq!(
        open_tile_of(&s, "artifact", "a", None).map(|t| t.props),
        Some(json!({ "callId": "c2" }))
    );
    // A tile never takes focus: the URL stays on the chat.
    assert_eq!(s.panes.focused.as_deref(), Some("a"));

    // refresh: true updates props only when already open and never opens a closed tile.
    let missing = open_tile_opts(
        &mut s,
        OpenTileOpts::new("prompt", "a")
            .with_props(json!({ "x": 1 }))
            .with_refresh(true),
    );
    assert_eq!(missing, None);
    assert_eq!(s.panes.leaves.len(), 2);

    // Same payload keeps params intact; updated props propagate.
    set_tile_props(&mut s, &tile_id_str("artifact", "a", None), json!({ "callId": "c3" }));
    assert_eq!(
        open_tile_of(&s, "artifact", "a", None).map(|t| t.props),
        Some(json!({ "callId": "c3" }))
    );
}

#[test]
fn tiles_same_kind_tabs_different_kinds_stack_and_trigger_inherits_host() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a"]);

    open_tile_opts(
        &mut s,
        OpenTileOpts::new("skill", "a")
            .with_key("x")
            .with_props(json!({ "name": "x" })),
    );
    open_tile_opts(
        &mut s,
        OpenTileOpts::new("skill", "a")
            .with_key("y")
            .with_props(json!({ "name": "y" })),
    );
    assert_eq!(
        shape_plain(&s),
        format!(
            "x(a, {}|{})",
            t_leaf("skill", "a", Some("x")),
            t_leaf("skill", "a", Some("y"))
        )
    );

    open_tile_opts(&mut s, OpenTileOpts::new("prompt", "a"));
    assert_eq!(
        shape_plain(&s),
        format!(
            "x(a, y({}|{}, {}))",
            t_leaf("skill", "a", Some("x")),
            t_leaf("skill", "a", Some("y")),
            t_leaf("prompt", "a", None)
        )
    );

    // Trigger inside a tile opens for that tile's owning chat.
    let prompt_leaf = t_leaf("prompt", "a", None);
    open_tile_opts(
        &mut s,
        OpenTileOpts::new("job-terminal", &prompt_leaf).with_key("j1"),
    );
    assert_eq!(
        open_tile_of(&s, "job-terminal", "a", Some("j1")).map(|t| t.session),
        Some("a".to_owned())
    );

    // Nothing opens for a chat with no pane.
    assert_eq!(open_tile_opts(&mut s, OpenTileOpts::new("jobs", "z")), None);
}

#[test]
fn tiles_outlive_chat_never_focus_and_open_chat_never_replaces_selected_tile() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a"]);

    let prompt_id = open_tile_opts(&mut s, OpenTileOpts::new("prompt", "a")).unwrap();
    let prompt_leaf = tile_leaf(&prompt_id);
    assert_eq!(chat_leaves(&s), vec!["a".to_owned()]);

    // Trying to focus a tile never steals `focused` from chat `a`.
    focus_leaf(&mut s, &prompt_leaf);
    assert_eq!(s.panes.focused.as_deref(), Some("a"));

    // Closing last tile leaves single chat.
    close_tile(&mut s, &prompt_id);
    assert_eq!(shape_plain(&s), "a");

    // Chat picked while a tile is selected splits beside it; tile stays and URL never names tile.
    open_tile_opts(
        &mut s,
        OpenTileOpts::new("artifact", "a").with_props(json!({ "callId": "c1" })),
    );
    let art_leaf = t_leaf("artifact", "a", None);
    select_leaf(&mut s, &art_leaf);
    assert_eq!(s.panes.focused.as_deref(), Some("a"));
    assert_eq!(s.panes.selected.as_deref(), Some(art_leaf.as_str()));

    with_tx(&mut s, |st, tx| open_chat(st, "b".to_owned(), tx));
    assert!(s.panes.leaves.contains(&art_leaf));
    assert!(s.panes.leaves.contains(&"b".to_owned()));
    assert_eq!(s.panes.focused.as_deref(), Some("b"));
    assert_eq!(s.panes.selected.as_deref(), Some("b"));
    assert_eq!(tiles(&s).len(), 1);
}

#[test]
fn tiles_closed_and_replaced_reopen_newest_first_and_deleted_chat_forgets_closed() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a"]);

    let jobs_id = open_tile_opts(&mut s, OpenTileOpts::new("jobs", "a")).unwrap();
    let prompt_id = open_tile_opts(&mut s, OpenTileOpts::new("prompt", "a")).unwrap();
    let jobs_leaf = tile_leaf(&jobs_id);
    let prompt_leaf = tile_leaf(&prompt_id);

    select_leaf(&mut s, &jobs_leaf);
    open_tile_opts(
        &mut s,
        OpenTileOpts::new("skill", "a")
            .with_key("s")
            .with_props(json!({ "name": "s" })),
    );
    let skill_leaf = t_leaf("skill", "a", Some("s"));
    assert_eq!(
        shape_plain(&s),
        format!("x(a, y({jobs_leaf}|{skill_leaf}, {prompt_leaf}))")
    );

    close_tile(&mut s, &jobs_id);
    replace_view_in_place(
        &mut s,
        &prompt_leaf,
        "b".to_owned(),
        CHAT_TYPE,
        chat_params("b"),
        None,
    );
    let closed_leaves: Vec<String> = s.panes.closed_stack.iter().map(|c| c.leaf.clone()).collect();
    assert_eq!(closed_leaves, vec![jobs_leaf.clone(), prompt_leaf.clone()]);

    // Newest first: prompt reopens beside `b`, then jobs reopens at index 0 beside `skill`.
    assert_eq!(reopen_closed(&mut s, None), Some(prompt_leaf.clone()));
    assert_eq!(reopen_closed(&mut s, None), Some(jobs_leaf.clone()));
    assert_eq!(
        shape_plain(&s),
        format!("x(a, y({jobs_leaf}|{skill_leaf}, b|{prompt_leaf}))")
    );
    assert!(s.panes.closed_stack.is_empty());
    assert_eq!(s.panes.selected.as_deref(), Some(jobs_leaf.as_str()));
    assert_eq!(reopen_closed(&mut s, None), None);

    // Deleting a chat closes its open tiles and purges its entries from closed_stack.
    close_tile(&mut s, &jobs_id);
    assert_eq!(s.panes.closed_stack.len(), 1);
    close_session_tiles(&mut s, "a");
    assert!(s.panes.closed_stack.is_empty());
    assert!(tiles(&s).iter().all(|t| t.session != "a"));

    // close_all_tiles clears all remaining tiles without recording them in closed_stack.
    open_tile_opts(&mut s, OpenTileOpts::new("jobs", "b"));
    assert!(!tiles(&s).is_empty());
    close_all_tiles(&mut s);
    assert!(tiles(&s).is_empty());
    assert!(s.panes.closed_stack.is_empty());
}

#[test]
fn tiles_promote_draft_retargets_in_place_and_closes_clashing_session_tile() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a"]);

    let d = "draft:x";
    place_view(
        &mut s,
        "a",
        d.to_owned(),
        DropEdge::Right,
        crate::panes::DRAFT_TYPE,
        crate::panes::lib_panes::draft_params(None),
        None,
    );
    open_tile_opts(&mut s, OpenTileOpts::new("memory", d));
    open_tile_opts(
        &mut s,
        OpenTileOpts::new("skill", d)
            .with_key("s")
            .with_props(json!({ "name": "s" })),
    );
    assert_eq!(
        shape_plain(&s),
        format!(
            "x(a, {d}, y({}, {}))",
            t_leaf("memory", d, None),
            t_leaf("skill", d, Some("s"))
        )
    );

    promote_draft(&mut s, d, "s1");
    assert_eq!(
        shape_plain(&s),
        format!(
            "x(a, s1, y({}, {}))",
            t_leaf("memory", "s1", None),
            t_leaf("skill", "s1", Some("s"))
        )
    );
    assert_eq!(s.panes.focused.as_deref(), Some("s1"));
    assert!(tiles(&s).iter().all(|t| t.session == "s1"));

    // Clashing session + tile case: draft whose session is already open elsewhere takes over
    // and clashing tile closes cleanly without duplicates.
    let d2 = "draft:y";
    place_view(
        &mut s,
        "a",
        d2.to_owned(),
        DropEdge::Bottom,
        crate::panes::DRAFT_TYPE,
        crate::panes::lib_panes::draft_params(None),
        None,
    );
    open_tile_opts(&mut s, OpenTileOpts::new("memory", d2));
    promote_draft(&mut s, d2, "s1");
    assert_eq!(s.panes.leaves.iter().filter(|l| l.as_str() == "s1").count(), 1);
    assert!(!s.panes.leaves.contains(&d2.to_owned()));
    assert_eq!(
        tiles(&s)
            .iter()
            .filter(|t| t.kind == "memory" && t.session == "s1")
            .count(),
        1
    );
}

#[test]
fn tiles_tileable_arrival_and_shell_close_helpers() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a"]);

    // Desktop with session 'a' open is tileable; mobile or absent session is not.
    assert!(tileable(&s, "a"));
    assert!(!tileable(&s, "missing"));
    s.panes.is_mobile = true;
    assert!(!tileable(&s, "a"));
    s.panes.is_mobile = false;

    // Arrival pulse progresses 0.0 -> 1.0 over ARRIVAL_MS and clears once elapsed.
    mark_arrived(&mut s, "t1", 1000.0);
    assert_eq!(arrival_progress(&s, "t1", 1000.0), Some(0.0));
    assert!(
        (arrival_progress(&s, "t1", 1000.0 + ARRIVAL_MS * 0.5).unwrap() - 0.5).abs() < 1e-5
    );
    assert!(tick_arrivals(&s, 1000.0 + ARRIVAL_MS * 0.5));
    assert_eq!(arrival_progress(&s, "t1", 1000.0 + ARRIVAL_MS + 10.0), None);
    assert!(!tick_arrivals(&s, 1000.0 + ARRIVAL_MS + 10.0));

    mark_leaf_arrived(&mut s, "tile:jobs:a", 2000.0);
    assert_eq!(take_pending_arrival("jobs:a"), Some(2000.0));
    assert_eq!(take_pending_arrival("jobs:a"), None);

    // Shell close tracking (`lib_tile_shell`).
    assert_eq!(terminal_of_path("/terminals/sh-42"), Some("sh-42".to_owned()));
    assert_eq!(terminal_of_path("/terminals/sh-42?x=1"), Some("sh-42".to_owned()));
    assert_eq!(terminal_of_path("/tasks"), None);

    let shell_tile = TileRecord {
        id: "terminals:a:sh-1".to_owned(),
        kind: TileKind::Terminals,
        host_session: "a".to_owned(),
        key: "sh-1".to_owned(),
        title: "Shell".to_owned(),
        subtitle: None,
        props: json!({ "shell": "sh-1", "endsOnClose": true }),
        arrived_at_ms: 0.0,
    };
    assert!(ends_shell_on_close(&shell_tile));
    keep_shell_on_close("sh-1");
    assert!(!ends_shell_on_close(&shell_tile));
}

// ===========================================================================
// 2. tile-groups.test.ts
// ===========================================================================

#[test]
fn tile_groups_same_kind_joins_most_recent_panel_and_different_kinds_split() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a"]);

    // Second show_web lands as active tab of the first one's panel; focus stays on chat `a`.
    assert!(open_web(&mut s, "w1", "a"));
    assert!(open_web(&mut s, "w2", "a"));
    assert_eq!(shape(&s), format!("x(a, {}|{}*)", web_leaf("w1"), web_leaf("w2")));
    assert_eq!(s.panes.focused.as_deref(), Some("a"));

    // Different kinds never group: each splits vertically below the previous frame.
    let mut s2 = tiling(&["a"]);
    open_web(&mut s2, "w1", "a");
    open_file(&mut s2, "f1", "a");
    open_tile_opts(&mut s2, OpenTileOpts::new("job-terminal", "a").with_key("j1"));
    assert_eq!(
        shape(&s2),
        format!(
            "x(a, y({}, {}, {}))",
            web_leaf("w1"),
            t_leaf("file", "a", Some("f1")),
            t_leaf("job-terminal", "a", Some("j1"))
        )
    );

    // Grouping beats joining the selected tile's panel.
    let mut s3 = tiling(&["a"]);
    open_file(&mut s3, "f1", "a");
    open_tile_opts(&mut s3, OpenTileOpts::new("jobs", "a"));
    let jobs_leaf = t_leaf("jobs", "a", None);
    select_leaf(&mut s3, &jobs_leaf);
    open_file(&mut s3, "f2", "a");
    assert_eq!(
        shape(&s3),
        format!(
            "x(a, y({}|{}*, {}))",
            t_leaf("file", "a", Some("f1")),
            t_leaf("file", "a", Some("f2")),
            jobs_leaf
        )
    );
    assert_eq!(s3.panes.selected.as_deref(), Some(jobs_leaf.as_str()));

    // A kind not laid out yet joins the selected tile's panel as its active tab.
    open_tile_opts(&mut s3, OpenTileOpts::new("prompt", "a"));
    assert_eq!(
        shape(&s3),
        format!(
            "x(a, y({}|{}*, {}|{}*))",
            t_leaf("file", "a", Some("f1")),
            t_leaf("file", "a", Some("f2")),
            jobs_leaf,
            t_leaf("prompt", "a", None)
        )
    );

    // A kind split across two panels joins the one used last (MRU).
    let mut s4 = tiling(&["a"]);
    open_file(&mut s4, "f1", "a");
    open_file(&mut s4, "f2", "a");
    let f1 = t_leaf("file", "a", Some("f1"));
    let f2 = t_leaf("file", "a", Some("f2"));
    let p1 = panel_of(&s4, &f1).id;
    s4.panes.ws.dock(
        &f2,
        Placement::Beside {
            beside: p1,
            edge: Edge::Bottom,
            share: None,
        },
    );
    mirror_from_workspace(&mut s4);
    assert_eq!(shape(&s4), format!("x(a, y({f1}, {f2}))"));

    // f2 was moved most recently -> f3 joins f2's panel.
    open_file(&mut s4, "f3", "a");
    let f3 = t_leaf("file", "a", Some("f3"));
    assert_eq!(shape(&s4), format!("x(a, y({f1}, {f2}|{f3}*))"));

    // Picking f1 updates MRU to f1's panel -> f4 joins f1's panel.
    with_tx(&mut s4, |st, tx| picked(st, &f1, tx));
    open_file(&mut s4, "f4", "a");
    let f4 = t_leaf("file", "a", Some("f4"));
    assert_eq!(shape(&s4), format!("x(a, y({f1}|{f4}*, {f2}|{f3}*))"));

    // Reusing f3 updates MRU back to f2/f3's panel -> f5 joins there.
    open_file(&mut s4, "f3", "a");
    open_file(&mut s4, "f5", "a");
    let f5 = t_leaf("file", "a", Some("f5"));
    assert_eq!(panel_of(&s4, &f5).views, vec![f2, f3, f5]);

    // Another chat's surface of the same kind joins the panel too.
    let mut s5 = tiling(&["a", "b"]);
    open_file(&mut s5, "f1", "a");
    open_file(&mut s5, "f2", "b");
    assert_eq!(
        panel_of(&s5, &t_leaf("file", "b", Some("f2"))).views,
        vec![
            t_leaf("file", "a", Some("f1")),
            t_leaf("file", "b", Some("f2"))
        ]
    );
}

#[test]
fn tile_groups_same_key_reuse_beats_grouping_and_roundtrips_saved_layout() {
    let _g = lock_panes_tests();
    let storage = SharedMemoryStorage::new();
    let mut s = tiling_with_storage(&["a"], storage.clone(), false);

    // Same-key reuse brings the open tab to the front, no second view.
    open_file(&mut s, "f1", "a");
    open_file(&mut s, "f2", "a");
    let f1 = t_leaf("file", "a", Some("f1"));
    let f2 = t_leaf("file", "a", Some("f2"));
    assert_eq!(shape(&s), format!("x(a, {f1}|{f2}*)"));

    open_file(&mut s, "f1", "a");
    assert_eq!(shape(&s), format!("x(a, {f1}*|{f2})"));

    open_web(&mut s, "w1", "a");
    open_web(&mut s, "w2", "a");
    open_web(&mut s, "w1", "a");
    let w1 = web_leaf("w1");
    let w2 = web_leaf("w2");
    assert_eq!(panel_of(&s, &w1).selected, w1);
    assert_eq!(panel_of(&s, &w1).views, vec![w1.clone(), w2.clone()]);

    // Round-trip grouped panels through persisted storage.
    let before = shape(&s);
    untile(&mut s);

    let s2 = tiling_with_storage(&[], storage, true);
    assert_eq!(shape(&s2), before);

    // Closing one web tab leaves sibling web tabs intact.
    let mut s3 = tiling(&["a"]);
    open_web(&mut s3, "w1", "a");
    open_web(&mut s3, "w2", "a");
    open_web(&mut s3, "w3", "a");
    close_web(&mut s3, "w2");
    assert_eq!(
        shape(&s3),
        format!("x(a, {}|{}*)", web_leaf("w1"), web_leaf("w3"))
    );
    let mut web_keys: Vec<String> = s3.panes.web_views.keys().cloned().collect();
    web_keys.sort();
    assert_eq!(web_keys, vec!["w1".to_owned(), "w3".to_owned()]);
}

// ===========================================================================
// 3. chat-tabs.test.ts
// ===========================================================================

#[test]
fn chat_tabs_drop_center_tabs_and_edge_splits_and_closing_active_focuses_neighbor() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a", "b"]);

    // Docking chat `b` into chat `a`'s panel tabs them together.
    let pa = panel_of(&s, "a").id;
    s.panes.ws.dock("b", Placement::Into { into: pa, index: None });
    mirror_from_workspace(&mut s);
    assert_eq!(shape(&s), "a|b*");
    assert_eq!(s.panes.leaves, vec!["a".to_owned(), "b".to_owned()]);

    // A chat joins a tile's panel: chats and tiles share tabs.
    let mut s2 = tiling(&["a", "b"]);
    let jobs_leaf = tile_leaf(&open_tile_opts(&mut s2, OpenTileOpts::new("jobs", "a")).unwrap());
    place_view(
        &mut s2,
        &jobs_leaf,
        "c".to_owned(),
        DropEdge::Tab,
        CHAT_TYPE,
        chat_params("c"),
        None,
    );
    assert_eq!(shape(&s2), format!("x(a, {jobs_leaf}|c*, b)"));
    assert_eq!(s2.panes.focused.as_deref(), Some("c"));
    assert_eq!(s2.panes.selected.as_deref(), Some("c"));

    // Sidebar drop hit-testing (`target_at` & `zone`): middle -> Tab, edge band -> split.
    let mut s3 = tiling(&["a", "b"]);
    s3.panes.ws.set_viewport(800.0, 400.0);
    // Middle of left pane (`a`: x in 0..400, y in 0..400).
    let mid = target_at(&s3, 200.0, 200.0).expect("middle hits pane a");
    assert_eq!(mid.leaf, "a");
    assert_eq!(mid.edge, DropEdge::Tab);
    let z_tab = zone(&mid);
    assert!(z_tab.w > 0.0 && z_tab.h > 0.0);

    // Right edge band of right pane (`b`: x near 790, y = 200).
    let right_hit = target_at(&s3, 790.0, 200.0).expect("right band hits pane b");
    assert_eq!(right_hit.leaf, "b");
    assert_eq!(right_hit.edge, DropEdge::Right);
    let z_right = zone(&right_hit);
    assert!((z_right.w - right_hit.rect.w * 0.5).abs() < 1.0);

    // Top edge band of single-tab pane `b` (no visible tabbar in Auto mode -> Top split).
    let top_hit = target_at(&s3, 600.0, 12.0).expect("top edge hits pane b");
    assert_eq!(top_hit.leaf, "b");
    assert_eq!(top_hit.edge, DropEdge::Top);

    // Over a multi-tab panel's visible tabbar (`[data-trellis-part="tabbar"]`) -> always Tab.
    let mut s3_tabs = tiling(&["a", "b"]);
    s3_tabs.panes.ws.set_viewport(800.0, 400.0);
    let pb = panel_of(&s3_tabs, "b").id;
    place_view(
        &mut s3_tabs,
        "b",
        "b2".to_owned(),
        DropEdge::Tab,
        CHAT_TYPE,
        chat_params("b2"),
        None,
    );
    assert_eq!(panel_of(&s3_tabs, "b2").id, pb);
    let tabbar_hit = target_at(&s3_tabs, 500.0, 12.0).expect("tabbar hits multi-tab pane b");
    assert_eq!(tabbar_hit.edge, DropEdge::Tab);

    // Sidebar drag lifecycle commits tab drop cleanly via `start_payload_drag` / `move_drag` / `end_drag`.
    start_payload_drag(
        &mut s3,
        DragPayload::Session {
            session_id: "c".to_owned(),
            title: "C".to_owned(),
        },
        "C".to_owned(),
        0.0,
        0.0,
    );
    move_drag(&mut s3, 200.0, 200.0);
    assert_eq!(
        s3.panes.sidebar_drag.as_ref().and_then(|d| d.target.as_ref()).map(|t| t.edge),
        Some(DropEdge::Tab)
    );
    let placed = with_tx(&mut s3, |st, tx| end_drag(st, true, tx));
    assert_eq!(placed.as_deref(), Some("c"));
    assert_eq!(shape(&s3), "x(a|c*, b)");
    assert_eq!(s3.panes.focused.as_deref(), Some("c"));
    assert_eq!(s3.panes.selected.as_deref(), Some("c"));

    // Closing active chat tab focuses neighbor tab in the same panel (not a chat in another panel).
    close_leaves(&mut s3, &["c".to_owned()], true, false);
    assert_eq!(shape(&s3), "x(a, b)");
    assert_eq!(s3.panes.focused.as_deref(), Some("a"));
    assert_eq!(s3.panes.selected.as_deref(), Some("a"));

    // Routing to a chat behind another tab brings its tab to the front.
    let pa3 = panel_of(&s3, "a").id;
    s3.panes.ws.dock("b", Placement::Into { into: pa3, index: None });
    mirror_from_workspace(&mut s3);
    assert_eq!(shape(&s3), "a|b*");
    with_tx(&mut s3, |st, tx| open_chat(st, "a".to_owned(), tx));
    assert_eq!(shape(&s3), "a*|b");
    assert_eq!(s3.panes.focused.as_deref(), Some("a"));
    assert_eq!(s3.panes.selected.as_deref(), Some("a"));
}

#[test]
fn chat_tabs_agent_surfaces_group_by_kind_only_and_never_join_chats_only_panel() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a", "b"]);

    // Tab `b` into `a`'s panel -> chats-only panel `a|b*`.
    let pa = panel_of(&s, "a").id;
    s.panes.ws.dock("b", Placement::Into { into: pa.clone(), index: None });
    mirror_from_workspace(&mut s);

    // Agent show_web opens in its own panel, NEVER joining the chats-only panel.
    open_web(&mut s, "w1", "a");
    assert_eq!(shape(&s), format!("x(a|b*, {})", web_leaf("w1")));

    // Once user moves the web view into the chats' panel, the next web view joins THAT panel.
    s.panes
        .ws
        .dock(&web_leaf("w1"), Placement::Into { into: pa, index: None });
    mirror_from_workspace(&mut s);
    open_web(&mut s, "w2", "a");
    assert_eq!(
        shape(&s),
        format!("a|b|{}|{}*", web_leaf("w1"), web_leaf("w2"))
    );

    // A tile of another kind still opens by split rules (below the frames of its chat), never as a tab there.
    open_file(&mut s, "f", "a");
    assert_eq!(
        shape(&s),
        format!(
            "y(a|b|{}|{}*, {})",
            web_leaf("w1"),
            web_leaf("w2"),
            t_leaf("file", "a", Some("f"))
        )
    );
    assert_eq!(s.panes.focused.as_deref(), Some("a"));

    // Closing all chats leaves frames open without focusing a frame.
    close_leaves(&mut s, &["a".to_owned(), "b".to_owned()], true, false);
    assert!(s.panes.focused.is_none());
    assert!(s.panes.leaves.iter().all(|l| is_frame(l)));
}

// ===========================================================================
// 4. space-tabs.test.ts
// ===========================================================================

#[test]
fn space_tabs_memory_restores_panes_tabs_active_tab_and_focus_across_restart() {
    let _g = lock_panes_tests();
    let storage = SharedMemoryStorage::new();
    let mut s = tiling_with_storage(&["a1"], storage.clone(), false);

    // Space A (main): 3 tabs with 2nd (`a2`) active.
    with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::Session {
                session_id: "a2".to_owned(),
                title: "A2".to_owned(),
            },
            tx,
        );
        open_tab_in_active_pane(
            st,
            DragPayload::Session {
                session_id: "a3".to_owned(),
                title: "A3".to_owned(),
            },
            tx,
        );
        open_tab_in_active_pane(
            st,
            DragPayload::Session {
                session_id: "a2".to_owned(),
                title: "A2".to_owned(),
            },
            tx,
        );
    });
    assert_eq!(shape(&s), "a1|a2*|a3");
    assert_eq!(s.panes.focused.as_deref(), Some("a2"));
    assert_eq!(s.panes.selected.as_deref(), Some("a2"));

    // Create Space B and switch to it (starts empty).
    add_space(&mut s, "space-b", "Work");
    with_tx(&mut s, |st, tx| switch_space(st, "space-b", tx));
    assert_eq!(shape(&s), "");
    assert!(s.panes.leaves.is_empty());
    assert!(s.panes.focused.is_none());

    // Populate Space B with `b1` + Tasks view tab (Tasks active, `b1` focused).
    place_view(
        &mut s,
        "",
        "b1".to_owned(),
        DropEdge::Right,
        CHAT_TYPE,
        chat_params("b1"),
        None,
    );
    let tasks_leaf = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::View {
                path: "/tasks".to_owned(),
                title: "Tasks".to_owned(),
            },
            tx,
        )
    })
    .expect("tasks tab added");
    assert_eq!(tasks_leaf, t_leaf("view", "", Some("/tasks")));
    assert_eq!(shape(&s), format!("b1|{tasks_leaf}*"));
    assert_eq!(s.panes.focused.as_deref(), Some("b1"));
    assert_eq!(s.panes.selected.as_deref(), Some(tasks_leaf.as_str()));

    // Switch B -> A: restores all 3 tabs with `a2` still active & focused.
    with_tx(&mut s, |st, tx| switch_space(st, "main", tx));
    assert_eq!(shape(&s), "a1|a2*|a3");
    assert_eq!(s.panes.focused.as_deref(), Some("a2"));
    assert_eq!(s.panes.selected.as_deref(), Some("a2"));

    // Multi-pane focus memory: split a second pane in Main (`a4|a5*`), switch A -> B -> A.
    place_view(
        &mut s,
        "a2",
        "a4".to_owned(),
        DropEdge::Right,
        CHAT_TYPE,
        chat_params("a4"),
        None,
    );
    with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::Session {
                session_id: "a5".to_owned(),
                title: "A5".to_owned(),
            },
            tx,
        );
    });
    assert_eq!(shape(&s), "x(a1|a2*|a3, a4|a5*)");
    assert_eq!(s.panes.focused.as_deref(), Some("a5"));

    with_tx(&mut s, |st, tx| switch_space(st, "space-b", tx));
    assert_eq!(shape(&s), format!("b1|{tasks_leaf}*"));
    with_tx(&mut s, |st, tx| switch_space(st, "main", tx));
    assert_eq!(shape(&s), "x(a1|a2*|a3, a4|a5*)");
    assert_eq!(s.panes.focused.as_deref(), Some("a5"));

    // Verify persisted v2 payload exists in storage.
    assert!(storage.get(WORKSPACE_LAYOUTS_V2_KEY).is_some());
    assert!(storage.get(WORKSPACES_STORAGE_KEY).is_some());
    assert!(storage.get(STORAGE_KEY).is_some());

    // Simulate full app restart: tear down and rehydrate from SharedMemoryStorage.
    untile(&mut s);
    let mut s2 = tiling_with_storage(&[], storage, true);
    assert_eq!(s2.panes.active_space_id, "main");
    assert_eq!(shape(&s2), "x(a1|a2*|a3, a4|a5*)");
    assert_eq!(s2.panes.focused.as_deref(), Some("a5"));
    assert_eq!(s2.panes.selected.as_deref(), Some("a5"));

    // Switching to Work after restart restores Work's exact Tasks active tab and `b1` focus.
    with_tx(&mut s2, |st, tx| switch_space(st, "space-b", tx));
    assert_eq!(shape(&s2), format!("b1|{tasks_leaf}*"));
    assert_eq!(s2.panes.focused.as_deref(), Some("b1"));
    assert_eq!(s2.panes.selected.as_deref(), Some(tasks_leaf.as_str()));

    // Pruning a deleted session removes it from both active and inactive spaces.
    prune_session_from_all_workspaces(&mut s2, "a5");
    with_tx(&mut s2, |st, tx| switch_space(st, "main", tx));
    assert!(!s2.panes.leaves.contains(&"a5".to_owned()));
    assert!(s2.panes.leaves.contains(&"a4".to_owned()));
}

#[test]
fn space_tabs_open_tab_in_active_pane_deduplicates_without_replacing() {
    let _g = lock_panes_tests();

    // Empty workspace -> no active pane -> returns None.
    let mut empty = tiling(&[]);
    assert_eq!(active_pane_leaf(&empty), None);
    let res = with_tx(&mut empty, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::View {
                path: "/agents".to_owned(),
                title: "Agents".to_owned(),
            },
            tx,
        )
    });
    assert_eq!(res, None);
    assert_eq!(shape(&empty), "");

    // Active pane -> adds chat, view, and note tabs without replacing existing content.
    let mut s = tiling(&["c1"]);
    let c2 = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::Session {
                session_id: "c2".to_owned(),
                title: "C2".to_owned(),
            },
            tx,
        )
    });
    assert_eq!(c2.as_deref(), Some("c2"));
    assert_eq!(shape(&s), "c1|c2*");
    assert_eq!(s.panes.focused.as_deref(), Some("c2"));

    let agents_leaf = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::View {
                path: "/agents".to_owned(),
                title: "Agents".to_owned(),
            },
            tx,
        )
    })
    .unwrap();
    assert_eq!(agents_leaf, t_leaf("view", "", Some("/agents")));
    assert_eq!(shape(&s), format!("c1|c2|{agents_leaf}*"));
    assert_eq!(s.panes.focused.as_deref(), Some("c2"));
    assert_eq!(s.panes.selected.as_deref(), Some(agents_leaf.as_str()));

    let note_leaf = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::Tile {
                kind: TileKind::Note,
                props: json!({ "doc": "n1", "title": "Spec" }),
                key: Some("n1".to_owned()),
                title: "Spec".to_owned(),
            },
            tx,
        )
    })
    .unwrap();
    assert_eq!(shape(&s), format!("c1|c2|{agents_leaf}|{note_leaf}*"));

    // Picking something already open focuses/reveals it with NO duplicate.
    let again_c1 = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::Session {
                session_id: "c1".to_owned(),
                title: "C1".to_owned(),
            },
            tx,
        )
    });
    assert_eq!(again_c1.as_deref(), Some("c1"));
    assert_eq!(shape(&s), format!("c1*|c2|{agents_leaf}|{note_leaf}"));
    assert_eq!(s.panes.leaves.len(), 4);

    let again_agents = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::View {
                path: "/agents".to_owned(),
                title: "Agents".to_owned(),
            },
            tx,
        )
    });
    assert_eq!(again_agents.as_deref(), Some(agents_leaf.as_str()));
    assert_eq!(shape(&s), format!("c1|c2|{agents_leaf}*|{note_leaf}"));
    assert_eq!(s.panes.leaves.len(), 4);
}

// ===========================================================================
// 5. layout-agent.test.ts
// ===========================================================================

#[test]
fn layout_agent_serialize_open_view_close_focus_move_resize_and_validation() {
    let _g = lock_panes_tests();

    // 1. view_title derivations & explicit overrides.
    assert_eq!(view_title("/tasks", None), "Tasks");
    assert_eq!(view_title("/tasks/t-1", None), "Tasks");
    assert_eq!(view_title("/projects", None), "Projects");
    assert_eq!(view_title("/projects/theuth", None), "Projects");
    assert_eq!(view_title("/notebooks", None), "Notebooks");
    assert_eq!(view_title("/notes", None), "Notes");
    assert_eq!(view_title("/agents", None), "Agents");
    assert_eq!(view_title("/routines", None), "Routines");
    assert_eq!(view_title("/meetings", None), "Meetings");
    assert_eq!(view_title("/meetings/new", None), "Meeting");
    assert_eq!(view_title("/knowledge", None), "Knowledge");
    assert_eq!(view_title("/skills", None), "Skills");
    assert_eq!(view_title("/artifacts", None), "Artifacts");
    assert_eq!(view_title("/whiteboards/wb-1", None), "Whiteboards");
    assert_eq!(view_title("/autoresearch", None), "Autoresearch");
    assert_eq!(view_title("/attention", None), "Inbox");
    assert_eq!(view_title("/costs", None), "Costs");
    assert_eq!(view_title("/settings/appearance", None), "Settings");
    assert_eq!(view_title("/secrets", None), "Vault");
    assert_eq!(view_title("/vault", None), "Vault");
    assert_eq!(view_title("/decks", None), "Decks");
    assert_eq!(view_title("/whiteboards/wb-1", Some("Q4 Roadmap")), "Q4 Roadmap");

    // 2. available_views catalog completeness.
    let views = available_views();
    assert!(views.len() >= 18);
    for required in [
        "/attention",
        "/agents",
        "/projects",
        "/tasks",
        "/tasks/graph",
        "/routines",
        "/autoresearch",
        "/library?type=artifact",
        "/knowledge",
        "/skills",
        "/notes",
        "/whiteboards",
        "/notebooks",
        "/meetings",
        "/meetings/new",
        "/secrets",
        "/costs",
        "/settings/appearance",
        "/c/<session_id>",
    ] {
        assert!(
            views.iter().any(|v| v.path == required),
            "expected catalog path {required}"
        );
    }

    // 3. validate_view_path accepts known routes, normalizes aliases, rejects unknown paths with hint.
    for valid in [
        "/c/01a1da63-45bb-7219-9a5e-529e7e61b8d4",
        "/projects",
        "/projects/my%20app",
        "/tasks",
        "/tasks/t-123",
        "/tasks/graph",
        "/notebooks",
        "/notebooks/nb-1",
        "/notes/n-1",
        "/agents/ops",
        "/agents/ops/memory",
        "/agents/new",
        "/routines/nightly",
        "/routines/nightly/runs",
        "/routines/nightly/graph",
        "/routines/new",
        "/meetings/m-1",
        "/meetings/new",
        "/meetings/briefs",
        "/autoresearch/study-1",
        "/autoresearch/new",
        "/whiteboards/wb-1",
        "/knowledge/facts/my-fact",
        "/artifacts/call-1",
        "/attention/att-1",
        "/skills/pdf",
        "/sources/src-1",
        "/settings/appearance",
        "/secrets",
        "/vault",
        "/costs?range=7d",
        "/decks",
        "/decks/deck-1?section=s1&snapshot=snap-9",
    ] {
        assert_eq!(validate_view_path(valid), Ok(valid.to_owned()), "valid: {valid}");
    }
    assert_eq!(validate_view_path("/tasks/"), Ok("/tasks".to_owned()));
    assert_eq!(
        validate_view_path("/sessions/01a1da63-45bb-7219-9a5e-529e7e61b8d4"),
        Ok("/c/01a1da63-45bb-7219-9a5e-529e7e61b8d4".to_owned())
    );
    assert_eq!(
        validate_view_path("/session/01a1da63-45bb-7219-9a5e-529e7e61b8d4/"),
        Ok("/c/01a1da63-45bb-7219-9a5e-529e7e61b8d4".to_owned())
    );
    assert_eq!(
        validate_view_path("/items/it-42"),
        Ok("/tasks?view=items&item=it-42".to_owned())
    );
    assert_eq!(
        parse_session_view_path("/sessions/abc-1"),
        Some("abc-1".to_owned())
    );

    for invalid in [
        "/does-not-exist",
        "/tasks/a/b/c",
        "/c",
        "/c/",
        "/sessions",
        "/session",
        "/c/session-1/extra",
        "/sessions/session-1/extra",
        "tasks",
        "/tasks/../secrets",
        "https://example.com",
    ] {
        let err = validate_view_path(invalid).expect_err(&format!("must reject {invalid}"));
        assert!(err.contains(&format!("unknown view path '{invalid}'")));
        assert!(err.contains("pane_list()"));
        assert!(err.contains("available_views"));
        assert!(err.contains("/c/<session_id>"));
    }

    // 4. serialize_layout + open_view create, reuse, title override, focus invariant, invalid reject.
    let mut s = tiling(&["a"]);
    let bad = with_tx(&mut s, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::OpenView {
                path: "https://evil.example".to_owned(),
                title: None,
                placement: None,
                target: None,
                focus: None,
            },
            "a",
            tx,
        )
    });
    assert!(matches!(bad, wire::types::LayoutCommandAnswer::Failed { .. }));

    let r1 = with_tx(&mut s, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::OpenView {
                path: "/tasks".to_owned(),
                title: None,
                placement: None,
                target: None,
                focus: Some(true),
            },
            "a",
            tx,
        )
    });
    let tasks_leaf = t_leaf("view", "", Some("/tasks"));
    assert_eq!(
        r1,
        wire::types::LayoutCommandAnswer::Done {
            result: json!({
                "pane": tasks_leaf,
                "path": "/tasks",
                "title": "Tasks",
                "reused": false
            })
        }
    );
    assert_eq!(s.panes.focused.as_deref(), Some("a"));
    assert_eq!(s.panes.selected.as_deref(), Some(tasks_leaf.as_str()));

    let snap = serialize_layout(&s, "/c/a");
    assert_eq!(snap["active_route"], "/c/a");
    assert_eq!(snap["workspace_mounted"], true);
    assert_eq!(snap["focused"], "a");
    assert!(snap["tree"].is_object());
    assert!(snap["available_views"].as_array().is_some_and(|a| a.len() >= 18));

    let r2 = with_tx(&mut s, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::OpenView {
                path: "/tasks".to_owned(),
                title: Some("Sprint Tasks".to_owned()),
                placement: None,
                target: None,
                focus: None,
            },
            "a",
            tx,
        )
    });
    assert_eq!(
        r2,
        wire::types::LayoutCommandAnswer::Done {
            result: json!({
                "pane": tasks_leaf,
                "path": "/tasks",
                "title": "Sprint Tasks",
                "reused": true
            })
        }
    );

    // 5. close closes panes and refuses closing last remaining pane.
    let closed_tasks = with_tx(&mut s, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::Close {
                pane: tasks_leaf.clone(),
            },
            "a",
            tx,
        )
    });
    assert_eq!(
        closed_tasks,
        wire::types::LayoutCommandAnswer::Done {
            result: json!({ "closed": tasks_leaf })
        }
    );
    assert_eq!(s.panes.leaves, vec!["a".to_owned()]);

    let close_last = with_tx(&mut s, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::Close {
                pane: "a".to_owned(),
            },
            "a",
            tx,
        )
    });
    assert_eq!(
        close_last,
        wire::types::LayoutCommandAnswer::Failed {
            reason: "cannot close the last remaining pane".to_owned()
        }
    );

    // 6. focus navigates chats and selects frames without moving chat focus.
    let mut s2 = tiling(&["a", "b"]);
    with_tx(&mut s2, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::OpenView {
                path: "/notes".to_owned(),
                title: None,
                placement: None,
                target: None,
                focus: None,
            },
            "a",
            tx,
        )
    });
    let notes_leaf = t_leaf("view", "", Some("/notes"));
    let foc_frame = with_tx(&mut s2, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::Focus {
                pane: notes_leaf.clone(),
            },
            "a",
            tx,
        )
    });
    assert!(matches!(foc_frame, wire::types::LayoutCommandAnswer::Done { .. }));
    assert_eq!(s2.panes.focused.as_deref(), Some("a"));
    assert_eq!(s2.panes.selected.as_deref(), Some(notes_leaf.as_str()));

    let foc_chat = with_tx(&mut s2, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::Focus {
                pane: "b".to_owned(),
            },
            "a",
            tx,
        )
    });
    assert!(matches!(foc_chat, wire::types::LayoutCommandAnswer::Done { .. }));
    assert_eq!(s2.panes.focused.as_deref(), Some("b"));
    assert_eq!(s2.panes.selected.as_deref(), Some("b"));

    // 7. move refuses chat-on-chat tabbing, allows splitting chats and tabbing views onto chats.
    let bad_move = with_tx(&mut s2, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::Move {
                pane: "b".to_owned(),
                target: "a".to_owned(),
                edge: wire::types::PaneEdge::Tab,
            },
            "a",
            tx,
        )
    });
    assert_eq!(
        bad_move,
        wire::types::LayoutCommandAnswer::Failed {
            reason: "chat tabs are user-only; split instead of tabbing chats together".to_owned()
        }
    );

    let split_ok = with_tx(&mut s2, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::Move {
                pane: "b".to_owned(),
                target: "a".to_owned(),
                edge: wire::types::PaneEdge::Bottom,
            },
            "a",
            tx,
        )
    });
    assert!(matches!(split_ok, wire::types::LayoutCommandAnswer::Done { .. }));

    let tab_view = with_tx(&mut s2, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::Move {
                pane: notes_leaf.clone(),
                target: "a".to_owned(),
                edge: wire::types::PaneEdge::Tab,
            },
            "a",
            tx,
        )
    });
    assert!(matches!(tab_view, wire::types::LayoutCommandAnswer::Done { .. }));
    assert_eq!(panel_of(&s2, &notes_leaf).id, panel_of(&s2, "a").id);

    // 8. resize updates split weights and rejects invalid shares or unsplit layouts.
    let mut s3 = tiling(&["a"]);
    let unsplit_err = with_tx(&mut s3, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::Resize {
                pane: "a".to_owned(),
                share: 0.4,
            },
            "a",
            tx,
        )
    });
    assert!(matches!(unsplit_err, wire::types::LayoutCommandAnswer::Failed { .. }));

    with_tx(&mut s3, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::OpenView {
                path: "/tasks".to_owned(),
                title: None,
                placement: None,
                target: None,
                focus: None,
            },
            "a",
            tx,
        )
    });
    for bad_share in [0.0, 1.0, -0.2, 1.5] {
        let r = with_tx(&mut s3, |st, tx| {
            apply_wire_layout_op(
                st,
                &wire::types::LayoutOp::Resize {
                    pane: tasks_leaf.clone(),
                    share: bad_share,
                },
                "a",
                tx,
            )
        });
        assert!(matches!(r, wire::types::LayoutCommandAnswer::Failed { .. }));
    }

    let resized = with_tx(&mut s3, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::Resize {
                pane: tasks_leaf.clone(),
                share: 0.35,
            },
            "a",
            tx,
        )
    });
    assert_eq!(
        resized,
        wire::types::LayoutCommandAnswer::Done {
            result: json!({ "resized": tasks_leaf, "share": 0.35 })
        }
    );
    let doc = s3.panes.ws.get_document();
    if let Some(LayoutNode::Split(sp)) = doc.root.as_ref() {
        assert!((sp.weights[0] - 0.65).abs() < 1e-5);
        assert!((sp.weights[1] - 0.35).abs() < 1e-5);
    } else {
        panic!("expected split root after resize");
    }
}

#[test]
fn layout_agent_open_chat_session_and_event_deduplication() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a"]);
    s.route = Route::Session("a".to_owned());
    assert_eq!(active_route_string(&s), "/c/a");

    let sid = "01a1da63-45bb-7219-9a5e-529e7e61b8d4";
    let r1 = with_tx(&mut s, |st, tx| {
        apply_wire_layout_op(
            st,
            &wire::types::LayoutOp::OpenView {
                path: format!("/sessions/{sid}"),
                title: Some("Past chat".to_owned()),
                placement: None,
                target: None,
                focus: None,
            },
            "a",
            tx,
        )
    });
    assert_eq!(
        r1,
        wire::types::LayoutCommandAnswer::Done {
            result: json!({
                "pane": sid,
                "path": format!("/c/{sid}"),
                "title": "Past chat",
                "reused": false
            })
        }
    );
    assert_eq!(s.panes.leaves, vec!["a".to_owned(), sid.to_owned()]);
    assert_eq!(s.panes.focused.as_deref(), Some("a"));

    // Event deduplication: delivering the same LayoutCommandRequested twice while unresolved
    // only executes once; LayoutCommandResolved clears the call ID.
    let req_ev = wire::Event::ArtifactLayoutCommandRequested(
        wire::types::LayoutCommandRequested {
            id: wire::types::LayoutCallId::from("call-1"),
            op: wire::types::LayoutOp::OpenView {
                path: "/costs".to_owned(),
                title: None,
                placement: None,
                target: None,
                focus: None,
            },
            session: wire::types::SessionId::from("a"),
            r#type: "LayoutCommandRequested".to_owned(),
        },
    );
    with_tx(&mut s, |st, tx| on_event(st, &req_ev, tx));
    let costs_leaf = t_leaf("view", "", Some("/costs"));
    assert!(s.panes.leaves.contains(&costs_leaf));

    // Close costs, re-deliver same call-1 without resolving -> must be deduplicated (no reopen).
    close_leaves(&mut s, &[costs_leaf.clone()], false, false);
    assert!(!s.panes.leaves.contains(&costs_leaf));
    with_tx(&mut s, |st, tx| on_event(st, &req_ev, tx));
    assert!(!s.panes.leaves.contains(&costs_leaf));

    // Deliver LayoutCommandResolved -> call-1 cleared -> re-delivery executes again.
    let res_ev = wire::Event::ArtifactLayoutCommandResolved(
        wire::types::LayoutCommandResolved {
            id: wire::types::LayoutCallId::from("call-1"),
            r#type: "LayoutCommandResolved".to_owned(),
        },
    );
    with_tx(&mut s, |st, tx| on_event(st, &res_ev, tx));
    with_tx(&mut s, |st, tx| on_event(st, &req_ev, tx));
    assert!(s.panes.leaves.contains(&costs_leaf));
}

// ===========================================================================
// 6. Panes.test.ts
// ===========================================================================

#[test]
fn panes_press_selects_tile_without_stealing_chat_focus_and_corrupt_storage_safety() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a"]);

    // Selecting a tile never steals chat focus; a surface opened from another chat while a tile
    // is selected joins that tile's panel as a tab.
    let jobs_id = open_tile_opts(&mut s, OpenTileOpts::new("jobs", "a")).unwrap();
    let jobs_leaf = tile_leaf(&jobs_id);
    place_view(
        &mut s,
        "a",
        "b".to_owned(),
        DropEdge::Bottom,
        CHAT_TYPE,
        chat_params("b"),
        None,
    );
    focus_leaf(&mut s, "a");
    select_leaf(&mut s, &jobs_leaf);
    assert_eq!(s.panes.focused.as_deref(), Some("a"));
    assert_eq!(s.panes.selected.as_deref(), Some(jobs_leaf.as_str()));

    let prompt_id = open_tile_opts(&mut s, OpenTileOpts::new("prompt", "b")).unwrap();
    let prompt_leaf = tile_leaf(&prompt_id);
    assert_eq!(panel_of(&s, &prompt_leaf).id, panel_of(&s, &jobs_leaf).id);
    assert_eq!(s.panes.focused.as_deref(), Some("a"));

    // Picking a chat body selects AND focuses it.
    with_tx(&mut s, |st, tx| picked(st, "b", tx));
    assert_eq!(s.panes.focused.as_deref(), Some("b"));
    assert_eq!(s.panes.selected.as_deref(), Some("b"));

    // Panel menu customization: strips float/dock/hide, adds Pop out & Recently closed (⌘⇧T).
    close_tile(&mut s, &jobs_id);
    let p_a = panel_of(&s, "a").id;
    let info_a = s.panes.ws.view_info("a").unwrap();
    let menu_ctx = PanelMenuContext {
        panel_id: p_a.clone(),
        view: info_a,
        region: Region::Stage,
    };
    let built_in = vec![
        MenuEntry::Item(MenuItem {
            id: Some("split-right".into()),
            label: "Split right".into(),
            shortcut: None,
            disabled: false,
            checked: None,
            danger: false,
            action: Some(MenuAction::BuiltIn {
                id: BuiltInMenuId::SplitRight,
                panel_id: p_a.clone(),
                view_id: "a".into(),
            }),
            items: None,
        }),
        MenuEntry::Item(MenuItem {
            id: Some("float".into()),
            label: "Float".into(),
            shortcut: None,
            disabled: false,
            checked: None,
            danger: false,
            action: Some(MenuAction::BuiltIn {
                id: BuiltInMenuId::Float,
                panel_id: p_a.clone(),
                view_id: "a".into(),
            }),
            items: None,
        }),
        MenuEntry::Item(MenuItem {
            id: Some("hide".into()),
            label: "Hide".into(),
            shortcut: None,
            disabled: false,
            checked: None,
            danger: false,
            action: Some(MenuAction::BuiltIn {
                id: BuiltInMenuId::Hide,
                panel_id: p_a.clone(),
                view_id: "a".into(),
            }),
            items: None,
        }),
        MenuEntry::Item(MenuItem {
            id: Some("close".into()),
            label: "Close".into(),
            shortcut: None,
            disabled: false,
            checked: None,
            danger: false,
            action: Some(MenuAction::BuiltIn {
                id: BuiltInMenuId::Close,
                panel_id: p_a.clone(),
                view_id: "a".into(),
            }),
            items: None,
        }),
    ];
    let customized = customize_panel_menu(&s, built_in, &menu_ctx);
    assert!(
        !customized.iter().any(|e| matches!(
            e,
            MenuEntry::Item(i) if matches!(
                i.action,
                Some(MenuAction::BuiltIn { id: BuiltInMenuId::Float | BuiltInMenuId::Hide | BuiltInMenuId::Dock, .. })
            )
        )),
        "float/dock/hide must be stripped"
    );
    assert!(
        customized.iter().any(|e| matches!(e, MenuEntry::Item(i) if i.label == "Pop out")),
        "Pop out item must be present"
    );
    let recently_closed = customized
        .iter()
        .find_map(|e| match e {
            MenuEntry::Item(i) if i.label == "Recently closed" => i.items.as_ref(),
            _ => None,
        })
        .expect("Recently closed submenu must be present when closed_stack is non-empty");
    assert_eq!(recently_closed.len(), 1);
    assert_eq!(recently_closed[0].shortcut.as_deref(), Some("⌘⇧T"));

    // CLOSED_MAX = 10 eviction.
    for i in 0..(CLOSED_MAX + 4) {
        let key = format!("k{i}");
        let tid = open_tile_opts(&mut s, OpenTileOpts::new("file", "a").with_key(&key)).unwrap();
        close_tile(&mut s, &tid);
    }
    assert_eq!(s.panes.closed_stack.len(), CLOSED_MAX);

    // Corrupt storage safety: corrupt `theuth.panes` does not clobber `theuth.workspaces`,
    // and `parse_stored_document` / `prepare_stored` drop unknown view types and reject bad JSON/schema.
    let storage = SharedMemoryStorage::new();
    let mut s_persist = tiling_with_storage(&["a", "b"], storage.clone(), false);
    untile(&mut s_persist);

    storage.set(STORAGE_KEY, "{corrupt json");
    let s_recovered = tiling_with_storage(&[], storage.clone(), true);
    assert_eq!(s_recovered.panes.leaves, vec!["a".to_owned(), "b".to_owned()]);

    let mut opts = trellis::WorkspaceOptions::default();
    register_theuth_view_types(&mut opts);
    let types = opts.types;
    assert!(types.contains_key("chat"));
    assert!(types.contains_key("draft"));
    assert!(types.contains_key("web"));
    assert!(types.contains_key("tile:tasks-graph"));
    assert!(types.contains_key("tile:job-terminal"));
    assert!(parse_stored_document("{not valid json", &types).is_none());

    let mut bad_doc = trellis::empty_document();
    bad_doc.schema = 99;
    assert!(prepare_stored(bad_doc, &types).views.is_empty());

    // First-panel top-leftmost invariant + macOS traffic-light corner inset.
    let mut s_inset = tiling(&["a", "b"]);
    let doc_inset = s_inset.panes.ws.get_document();
    let p_a_id = panel_of(&s_inset, "a").id;
    assert_eq!(first_panel_id_of_doc(&doc_inset), Some(p_a_id));

    s_inset.panes.is_mobile = false;
    s_inset.sidebar.shell.rail_enabled = false;
    s_inset.sidebar.shell.open = true;
    assert!(!needs_corner_pad(&s_inset, true));
    assert_eq!(corner_tab_inset(&s_inset), 0.0);

    s_inset.sidebar.shell.open = false;
    s_inset.sidebar.shell.rail_enabled = true;
    if cfg!(target_os = "macos") {
        assert!(needs_corner_pad(&s_inset, true));
        assert!(!needs_corner_pad(&s_inset, false));
        assert_eq!(corner_tab_inset(&s_inset), 24.0);
    }

    s_inset.sidebar.shell.rail_enabled = false;
    if cfg!(target_os = "macos") {
        assert!(needs_corner_pad(&s_inset, true));
        assert_eq!(corner_tab_inset(&s_inset), 80.0);
    }

    // Empty workspace target_at returns INSET_TARGET.
    let mut s_empty = tiling(&[]);
    s_empty.panes.ws.set_viewport(800.0, 600.0);
    let empty_hit = target_at(&s_empty, 400.0, 300.0).expect("empty workspace accepts drop");
    assert_eq!(empty_hit.leaf, INSET_TARGET);
    assert_eq!(empty_hit.edge, DropEdge::Tab);

    // Draft ID helper.
    let d1 = new_draft_id();
    let d2 = new_draft_id();
    assert!(is_draft(&d1));
    assert!(is_draft(&d2));
    assert_ne!(d1, d2);
    assert!(!is_tile(&d1));
    assert!(!is_web(&d1));
    assert!(tile_of("tile:jobs:a") == Some("jobs:a"));
}

// ===========================================================================
// 7. PanesTabClose.test.ts
// ===========================================================================

#[test]
fn panes_tab_close_clicking_inactive_tab_close_closes_without_reordering_or_stranding_focus() {
    let _g = lock_panes_tests();
    let mut s = tiling(&["a"]);

    // Chat `a` in panel 1; two tiles (`first` inactive, `second` active) in panel 2.
    let jobs_id = open_tile_opts(&mut s, OpenTileOpts::new("jobs", "a")).unwrap();
    let prompt_id = open_tile_opts(&mut s, OpenTileOpts::new("prompt", "a")).unwrap();
    let first = tile_leaf(&prompt_id);
    let second = tile_leaf(&jobs_id);
    let second_panel = panel_of(&s, &second).id;
    s.panes
        .ws
        .dock(&first, Placement::Into { into: second_panel.clone(), index: Some(0) });
    s.panes.ws.select(&second);
    mirror_from_workspace(&mut s);
    select_leaf(&mut s, &second);

    // Pre-conditions: `second` is active in panel 2, `first` is inactive, `a` is focused.
    let p_before = panel_of(&s, &second);
    assert_eq!(p_before.views, vec![first.clone(), second.clone()]);
    assert_eq!(p_before.selected, second);
    assert_eq!(s.panes.focused.as_deref(), Some("a"));
    assert_eq!(s.panes.selected.as_deref(), Some(second.as_str()));

    // Closing the inactive tab `first` closes ONLY `first` without activating it,
    // without reordering remaining tabs, without changing `selected`, and without stranding `focused`.
    close_leaves(&mut s, &[first.clone()], true, false);
    assert!(!s.panes.leaves.contains(&first));
    assert!(s.panes.leaves.contains(&second));
    assert_eq!(panel_of(&s, &second).selected, second);
    assert_eq!(s.panes.focused.as_deref(), Some("a"));
    assert_eq!(s.panes.selected.as_deref(), Some(second.as_str()));

    // Also test 3 tabs (`t1`, `t2*`, `t3`) closing inactive `t3` leaves `t1|t2*` in exact order.
    select_leaf(&mut s, "a");
    let f1 = tile_leaf(&open_file(&mut s, "f1", "a").unwrap());
    let f2 = tile_leaf(&open_file(&mut s, "f2", "a").unwrap());
    let f3 = tile_leaf(&open_file(&mut s, "f3", "a").unwrap());
    reveal_view(&mut s, &f2);
    select_leaf(&mut s, &f2);
    assert_eq!(panel_of(&s, &f2).views, vec![f1.clone(), f2.clone(), f3.clone()]);
    assert_eq!(panel_of(&s, &f2).selected, f2);

    close_leaves(&mut s, &[f3.clone()], true, false);
    assert_eq!(panel_of(&s, &f2).views, vec![f1, f2.clone()]);
    assert_eq!(panel_of(&s, &f2).selected, f2);
    assert_eq!(s.panes.focused.as_deref(), Some("a"));
    assert_eq!(s.panes.selected.as_deref(), Some(f2.as_str()));

    // `close_focused_view` closes the currently selected view (`f2`).
    assert!(close_focused_view(&mut s));
    assert!(!s.panes.leaves.contains(&f2));
}

// ===========================================================================
// 8. sidebar-tabs.test.ts
// ===========================================================================

#[test]
fn sidebar_tabs_pick_adds_tab_in_active_pane_deduplicates_and_falls_back_when_empty() {
    let _g = lock_panes_tests();

    // 1. Sidebar chat pick adds new tab in active pane instead of replacing, deduplicates on re-pick.
    let mut s = tiling(&["chat-1"]);
    select_leaf(&mut s, "chat-1");

    let picked_chat2 = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::Session {
                session_id: "chat-2".to_owned(),
                title: "Second chat".to_owned(),
            },
            tx,
        )
    });
    assert_eq!(picked_chat2.as_deref(), Some("chat-2"));
    assert_eq!(shape(&s), "chat-1|chat-2*");
    assert_eq!(s.panes.focused.as_deref(), Some("chat-2"));
    assert_eq!(s.panes.selected.as_deref(), Some("chat-2"));

    let repick_chat1 = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::Session {
                session_id: "chat-1".to_owned(),
                title: "First chat".to_owned(),
            },
            tx,
        )
    });
    assert_eq!(repick_chat1.as_deref(), Some("chat-1"));
    assert_eq!(shape(&s), "chat-1*|chat-2");
    assert_eq!(s.panes.leaves, vec!["chat-1".to_owned(), "chat-2".to_owned()]);
    assert_eq!(s.panes.focused.as_deref(), Some("chat-1"));
    assert_eq!(s.panes.selected.as_deref(), Some("chat-1"));

    // 2. Sidebar view picks (Agents, Projects) add tabs in active pane, deduplicate on re-pick,
    //    while open-in-new-pane (`place_payload` with Right) splits into a separate panel.
    let agents_leaf = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::View {
                path: "/agents".to_owned(),
                title: "Agents".to_owned(),
            },
            tx,
        )
    })
    .unwrap();
    assert_eq!(agents_leaf, t_leaf("view", "", Some("/agents")));
    assert_eq!(shape(&s), format!("chat-1|chat-2|{agents_leaf}*"));

    let projects_leaf = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::View {
                path: "/projects".to_owned(),
                title: "Projects".to_owned(),
            },
            tx,
        )
    })
    .unwrap();
    assert_eq!(
        shape(&s),
        format!("chat-1|chat-2|{agents_leaf}|{projects_leaf}*")
    );

    // Re-pick Agents -> focuses existing tab with no duplicate.
    let repick_agents = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::View {
                path: "/agents".to_owned(),
                title: "Agents".to_owned(),
            },
            tx,
        )
    });
    assert_eq!(repick_agents.as_deref(), Some(agents_leaf.as_str()));
    assert_eq!(
        shape(&s),
        format!("chat-1|chat-2|{agents_leaf}*|{projects_leaf}")
    );
    assert_eq!(s.panes.leaves.len(), 4);

    // Open-in-new-pane on Vault splits into a separate panel.
    let vault_leaf = with_tx(&mut s, |st, tx| {
        place_payload(
            st,
            "chat-1",
            DragPayload::View {
                path: "/secrets".to_owned(),
                title: "Vault".to_owned(),
            },
            DropEdge::Right,
            tx,
        )
    })
    .unwrap();
    assert_ne!(panel_of(&s, &vault_leaf).id, panel_of(&s, "chat-1").id);

    // 3. When no pane is open, sidebar picks return None so caller falls back to normal navigation.
    untile(&mut s);
    let fallback_agents = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::View {
                path: "/agents".to_owned(),
                title: "Agents".to_owned(),
            },
            tx,
        )
    });
    let fallback_chat = with_tx(&mut s, |st, tx| {
        open_tab_in_active_pane(
            st,
            DragPayload::Session {
                session_id: "chat-2".to_owned(),
                title: "Second chat".to_owned(),
            },
            tx,
        )
    });
    assert_eq!(fallback_agents, None);
    assert_eq!(fallback_chat, None);
    assert!(s.panes.leaves.is_empty());
}
