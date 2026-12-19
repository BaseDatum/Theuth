//! Headless inspection scenes for Part A (Trellis panes, tabs, drag overlay, empty workspace).
//! Lane: `s3-scenes`.
//!
//! Every scene populates rich, deterministic in-memory `State` with ZERO network I/O,
//! settled animations, fixed timestamps, and `s.status.bar_hidden = false`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, VecDeque};

use serde_json::json;
use trellis::{
    Axis, LayoutDocument, LayoutNode, PanelNode, Params, Rect, SplitNode, ViewRecord,
};

use crate::app::{Route, State};
use crate::composer_meta::SessionMeta;
use crate::panes::lib_panes::tile_leaf;
use crate::panes::pane_leaf::register_theuth_view_types;
use crate::panes::{
    CHAT_TYPE, ClosedTile, DragPayload, DropEdge, FloatingDockState, SidebarDragState,
    SidebarDragTarget, TileKind, TileRecord, WorkspaceSpaceRecord,
};
use crate::session::{
    Entry, EntryKind, Row, SessionActivity, SessionSlice, ToolStatus, TranscriptScrollState,
    TurnUsage,
};
use crate::wire::types::{ApprovalsState, MemoryMode};

/// Deterministic anchor timestamp: 2025-10-15T16:00:00Z.
const SCENE_NOW_MS: u64 = 1_760_544_000_000;

fn json_params(val: serde_json::Value) -> Params {
    match val {
        serde_json::Value::Object(map) => map,
        _ => Params::new(),
    }
}

fn seed_status_strip(s: &mut State) {
    s.status.bar_hidden = false;
    s.status.buckets = vec![
        0, 0, 1, 0, 2, 1, 0, 3, 2, 1, 0, 0, 1, 4, 2, 1, 0, 1, 2, 0, 1, 3, 5, 2, 1, 0, 2, 1, 0, 1,
        2, 4, 3, 1, 0, 1, 2, 1, 0, 0, 2, 3, 2, 1, 4, 6, 3, 2, 1, 0, 1, 2, 3, 2, 1, 2, 4, 3, 2, 1,
    ];
    s.status.spark_snap_dir = 0;
    s.status.spark_snap_age_s = 1.0;
    s.status.last_rx_ms = SCENE_NOW_MS;
    s.status.last_roll_ms = SCENE_NOW_MS;
}

fn seed_pane_session_slices(s: &mut State) {
    // Primary session shown in the top-left pane (and single pane in drag-overlay scene).
    let entries_1 = vec![
        Entry {
            id: "p1-e1".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 180_000,
            removed: false,
            kind: EntryKind::User {
                text: "Split the workspace so we can inspect the Trellis layout reducer beside the diff."
                    .into(),
                attachments: Vec::new(),
                channel: None,
                edited: false,
            },
        },
        Entry {
            id: "p1-e2".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 165_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-pane-file".into(),
                name: "show_file".into(),
                input: json!({
                    "path": "rune-ui/src/panes/lib_panes.rs",
                    "line": 42,
                    "end_line": 58,
                    "title": "lib_panes.rs"
                }),
                output: Some(json!(
                    "file view opened · lib_panes.rs · tile file:a1b2c3d4e5f60708\npath: /Users/sky/Develop/skymoore/theuth-rune-s3/rune-ui/src/panes/lib_panes.rs#L42-L58"
                )),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 165_000,
                ended_ms: Some(SCENE_NOW_MS - 164_780),
                meta: json!({ "tileId": "file:a1b2c3d4e5f60708" }),
            },
        },
        Entry {
            id: "p1-e3".into(),
            seq: Some(3),
            ts_ms: SCENE_NOW_MS - 150_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: "Opened `lib_panes.rs` and the pending git diff in the right-hand tab group, and pinned the architecture brief below. Both split dividers use 1 px hit-tested gutters with smooth reflow."
                    .into(),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: Some(TurnUsage {
                    input_tokens: 18_420,
                    output_tokens: 184,
                    cache_read_tokens: 14_900,
                    cost_usd: 0.019,
                }),
                stamp: Some("16:00".into()),
            },
        },
        Entry {
            id: "p1-e4".into(),
            seq: Some(4),
            ts_ms: SCENE_NOW_MS - 30_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-art-01".into(),
                name: "show".into(),
                input: json!({
                    "title": "Surface 3 Layout Brief",
                    "kind": "markdown",
                    "content": "# Surface 3 Layout Brief\n\n- **Trellis Core**: pure content-agnostic layout tree, 22 unit tests\n- **Theuth Adapter**: 24 tile kinds, per-space layouts, floating dock\n- **Split Gutters**: 1 px hairline with 6 px hit target and smooth reflow\n"
                }),
                output: Some(json!({
                    "id": "call-art-01",
                    "title": "Surface 3 Layout Brief",
                    "mime": "text/markdown",
                    "content": "# Surface 3 Layout Brief\n\n- **Trellis Core**: pure content-agnostic layout tree, 22 unit tests\n- **Theuth Adapter**: 24 tile kinds, per-space layouts, floating dock\n- **Split Gutters**: 1 px hairline with 6 px hit target and smooth reflow\n"
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 30_000,
                ended_ms: Some(SCENE_NOW_MS - 29_900),
                meta: json!({
                    "artifact": {
                        "id": "call-art-01",
                        "title": "Surface 3 Layout Brief",
                        "mime": "text/markdown",
                        "content": "# Surface 3 Layout Brief\n\n- **Trellis Core**: pure content-agnostic layout tree, 22 unit tests\n- **Theuth Adapter**: 24 tile kinds, per-space layouts, floating dock\n- **Split Gutters**: 1 px hairline with 6 px hit target and smooth reflow\n"
                    }
                }),
            },
        },
    ];
    let rows_1 = vec![
        Row::Entry {
            key: "entry:p1-e1".into(),
            entry_idx: 0,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:p1-e2".into(),
            entry_idx: 1,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:p1-e3".into(),
            entry_idx: 2,
            prompts: Vec::new(),
        },
    ];
    s.session.slices.insert(
        "sess-01".into(),
        SessionSlice {
            id: "sess-01".into(),
            title: "Port Trellis panes & tile adapter".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-opus-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            running: false,
            activity: SessionActivity::Idle,
            entries: entries_1,
            rows: rows_1,
            rows_version: 1,
            prefix_version: 1,
            scroll: TranscriptScrollState {
                pinned_bottom: true,
                active_row: 2,
                ..Default::default()
            },
            ..Default::default()
        },
    );

    // Secondary session parked in the top-right tab group behind the active File tile.
    let entries_2 = vec![
        Entry {
            id: "p2-e1".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 300_000,
            removed: false,
            kind: EntryKind::User {
                text: "Audit virtualizer jump offsets when switching tabs.".into(),
                attachments: Vec::new(),
                channel: None,
                edited: false,
            },
        },
        Entry {
            id: "p2-e2".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 270_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: "Each session slice preserves its `ScrollAnchor` independently, so toggling between tabs restores exact pixel offset without reflow."
                    .into(),
                streaming: false,
                model: Some("anthropic/claude-sonnet-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: Some(TurnUsage {
                    input_tokens: 9_120,
                    output_tokens: 96,
                    cache_read_tokens: 7_800,
                    cost_usd: 0.008,
                }),
                stamp: Some("15:55".into()),
            },
        },
    ];
    let rows_2 = vec![
        Row::Entry {
            key: "entry:p2-e1".into(),
            entry_idx: 0,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:p2-e2".into(),
            entry_idx: 1,
            prompts: Vec::new(),
        },
    ];
    s.session.slices.insert(
        "sess-02".into(),
        SessionSlice {
            id: "sess-02".into(),
            title: "Audit virtualizer jump offsets".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-sonnet-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            running: false,
            activity: SessionActivity::Idle,
            entries: entries_2,
            rows: rows_2,
            rows_version: 1,
            prefix_version: 1,
            scroll: TranscriptScrollState {
                pinned_bottom: true,
                active_row: 1,
                ..Default::default()
            },
            ..Default::default()
        },
    );

    s.meta.sessions.insert(
        "sess-01".into(),
        SessionMeta {
            model: Some("anthropic/claude-opus-4-6".into()),
            effort: Some("high".into()),
            memory_mode: Some(MemoryMode::Endless),
            context_used: Some(42_800),
            context_size: Some(200_000),
            prompt_tokens: Some(38_100),
            cached_tokens: Some(31_400),
            approvals: Some(ApprovalsState {
                global: true,
                pin: None,
                session: true,
            }),
            here: true,
            ..Default::default()
        },
    );
    s.meta.sessions.insert(
        "sess-02".into(),
        SessionMeta {
            model: Some("anthropic/claude-sonnet-4-6".into()),
            effort: Some("medium".into()),
            memory_mode: Some(MemoryMode::Endless),
            context_used: Some(18_400),
            context_size: Some(200_000),
            approvals: Some(ApprovalsState {
                global: true,
                pin: None,
                session: true,
            }),
            here: true,
            ..Default::default()
        },
    );
}

fn seed_split_2x2(s: &mut State, dark: bool) {
    // Collapsed 56 px sidebar rail gives 1144 x 778 px for the 2x2 workspace (0 overflows).
    crate::sidebar::scenes::scene_sidebar_rail(s);
    seed_status_strip(s);
    seed_pane_session_slices(s);

    s.route = Route::Session("sess-01".into());
    s.panes.tiles.clear();
    s.panes.web_views.clear();
    s.panes.sidebar_drag = None;
    s.panes.pending_drop = None;
    s.panes.floating_dock = FloatingDockState::default();

    let file_tile_id = "file:a1b2c3d4e5f60708".to_string();
    let diff_tile_id = "diff:0807f6e5d4c3b2a1".to_string();
    let art_tile_id = "artifact:1122334455667788".to_string();
    let note_tile_id = "note:99aabbccddeeff00".to_string();

    let file_leaf = tile_leaf(&file_tile_id);
    let diff_leaf = tile_leaf(&diff_tile_id);
    let art_leaf = tile_leaf(&art_tile_id);
    let note_leaf = tile_leaf(&note_tile_id);

    let file_snippet = concat!(
        "pub fn place_view(\n",
        "    s: &mut State,\n",
        "    target: &str,\n",
        "    leaf: LeafId,\n",
        "    edge: DropEdge,\n",
        "    view_type: &str,\n",
        "    params: trellis::Params,\n",
        "    title: Option<String>,\n",
        ") -> bool {\n",
        "    let placement = match drop_edge_to_trellis(edge) {\n",
        "        Some(e) => Placement::Beside {\n",
        "            beside: target.to_string(),\n",
        "            edge: e,\n",
        "            share: Some(0.5),\n",
        "        },\n",
        "        None => Placement::Into {\n",
        "            into: target.to_string(),\n",
        "            index: None,\n",
        "        },\n",
        "    };\n",
        "    s.panes.ws.open(view_type, OpenOptions::with_id(leaf, placement, params, title)).is_ok()\n",
        "}\n"
    );

    let diff_patch = concat!(
        "diff --git a/rune-ui/src/panes/lib_panes.rs b/rune-ui/src/panes/lib_panes.rs\n",
        "--- a/rune-ui/src/panes/lib_panes.rs\n",
        "+++ b/rune-ui/src/panes/lib_panes.rs\n",
        "@@ -92,6 +92,10 @@ pub fn group_view(\n",
        "     let kind_group = group_of(view_type);\n",
        "+    if let Some(panel_id) = s.panes.last_panel_by_kind.get(kind_group) {\n",
        "+        if s.panes.ws.panel_exists(panel_id) {\n",
        "+            return place_into_panel(s, panel_id, leaf, view_type, params, title);\n",
        "+        }\n",
        "+    }\n",
        "     place_beside_focused(s, leaf, view_type, params, title)\n",
        " }\n"
    );

    let artifact_md = concat!(
        "# Surface 3 Layout Brief\n\n",
        "The standalone `trellis` crate owns layout geometry, tab chrome, boundary resizing, and drag-and-drop.\n\n",
        "- **One-way seam**: `trellis` has zero imports from `theuth-rune`.\n",
        "- **Same-kind grouping**: Tiles of the same family stack into the MRU panel.\n",
        "- **Per-Space memory**: Switching Spaces restores exact split weights and focus.\n"
    );

    s.panes.tiles.insert(
        file_tile_id.clone(),
        TileRecord {
            id: file_tile_id.clone(),
            kind: TileKind::File,
            host_session: "sess-01".into(),
            key: "rune-ui/src/panes/lib_panes.rs".into(),
            title: "lib_panes.rs".into(),
            subtitle: Some("rune-ui/src/panes/lib_panes.rs · L42–58".into()),
            props: json!({
                "path": "rune-ui/src/panes/lib_panes.rs",
                "title": "lib_panes.rs",
                "line": 42,
                "endLine": 58,
                "language": "rust",
                "content": file_snippet,
                "totalLines": 64
            }),
            arrived_at_ms: SCENE_NOW_MS as f64 - 160_000.0,
        },
    );
    s.panes.tiles.insert(
        diff_tile_id.clone(),
        TileRecord {
            id: diff_tile_id.clone(),
            kind: TileKind::Diff,
            host_session: "sess-01".into(),
            key: "git:HEAD:lib_panes.rs".into(),
            title: "Diff · lib_panes.rs".into(),
            subtitle: Some("+4 −0 · 1 file".into()),
            props: json!({
                "title": "Diff · lib_panes.rs",
                "spec": {
                    "kind": "git",
                    "ref": "HEAD",
                    "paths": ["rune-ui/src/panes/lib_panes.rs"]
                },
                "patch": diff_patch,
                "files": [{
                    "path": "rune-ui/src/panes/lib_panes.rs",
                    "additions": 4,
                    "deletions": 0
                }]
            }),
            arrived_at_ms: SCENE_NOW_MS as f64 - 155_000.0,
        },
    );
    s.panes.tiles.insert(
        art_tile_id.clone(),
        TileRecord {
            id: art_tile_id.clone(),
            kind: TileKind::Artifact,
            host_session: "sess-01".into(),
            key: "call-art-01".into(),
            title: "Surface 3 Layout Brief".into(),
            subtitle: Some("text/markdown · 412 B".into()),
            props: json!({
                "title": "Surface 3 Layout Brief",
                "mime": "text/markdown",
                "content": artifact_md,
                "session": "sess-01",
                "callId": "call-art-01"
            }),
            arrived_at_ms: SCENE_NOW_MS as f64 - 140_000.0,
        },
    );
    // Unported TileKind::Note renders inside the real TileFrame with a typed placeholder body.
    s.panes.tiles.insert(
        note_tile_id.clone(),
        TileRecord {
            id: note_tile_id.clone(),
            kind: TileKind::Note,
            host_session: "sess-01".into(),
            key: "note-arch-01".into(),
            title: "Surface 3 Parity Notes".into(),
            subtitle: Some("Library note · placeholder tile".into()),
            props: json!({
                "noteId": "note-arch-01",
                "title": "Surface 3 Parity Notes",
                "preview": "Checklist of Surface 3 Trellis, Session, and Status Bar parity items."
            }),
            arrived_at_ms: SCENE_NOW_MS as f64 - 120_000.0,
        },
    );

    let mut views = BTreeMap::new();
    views.insert(
        "sess-01".into(),
        ViewRecord {
            view_type: CHAT_TYPE.into(),
            params: Some(json_params(json!({ "sessionId": "sess-01" }))),
            title: Some("Port Trellis panes & tile adapter".into()),
        },
    );
    views.insert(
        "sess-02".into(),
        ViewRecord {
            view_type: CHAT_TYPE.into(),
            params: Some(json_params(json!({ "sessionId": "sess-02" }))),
            title: Some("Audit virtualizer jump offsets".into()),
        },
    );
    views.insert(
        file_leaf.clone(),
        ViewRecord {
            view_type: TileKind::File.trellis_type(),
            params: Some(json_params(json!({
                "tileId": file_tile_id,
                "kind": "file",
                "hostSession": "sess-01"
            }))),
            title: Some("lib_panes.rs".into()),
        },
    );
    views.insert(
        diff_leaf.clone(),
        ViewRecord {
            view_type: TileKind::Diff.trellis_type(),
            params: Some(json_params(json!({
                "tileId": diff_tile_id,
                "kind": "diff",
                "hostSession": "sess-01"
            }))),
            title: Some("Diff · lib_panes.rs".into()),
        },
    );
    views.insert(
        art_leaf.clone(),
        ViewRecord {
            view_type: TileKind::Artifact.trellis_type(),
            params: Some(json_params(json!({
                "tileId": art_tile_id,
                "kind": "artifact",
                "hostSession": "sess-01"
            }))),
            title: Some("Surface 3 Layout Brief".into()),
        },
    );
    views.insert(
        note_leaf.clone(),
        ViewRecord {
            view_type: TileKind::Note.trellis_type(),
            params: Some(json_params(json!({
                "tileId": note_tile_id,
                "kind": "note",
                "hostSession": "sess-01"
            }))),
            title: Some("Surface 3 Parity Notes".into()),
        },
    );

    let doc = LayoutDocument {
        schema: 1,
        version: None,
        root: Some(LayoutNode::Split(SplitNode {
            id: "split-root".into(),
            axis: Axis::X,
            weights: vec![0.5, 0.5],
            children: vec![
                LayoutNode::Split(SplitNode {
                    id: "split-left".into(),
                    axis: Axis::Y,
                    weights: vec![0.54, 0.46],
                    children: vec![
                        LayoutNode::Panel(PanelNode {
                            id: "panel-chat-1".into(),
                            views: vec!["sess-01".into()],
                            selected: "sess-01".into(),
                        }),
                        LayoutNode::Panel(PanelNode {
                            id: "panel-artifact".into(),
                            views: vec![art_leaf.clone()],
                            selected: art_leaf.clone(),
                        }),
                    ],
                }),
                LayoutNode::Split(SplitNode {
                    id: "split-right".into(),
                    axis: Axis::Y,
                    weights: vec![0.54, 0.46],
                    children: vec![
                        LayoutNode::Panel(PanelNode {
                            id: "panel-tabs".into(),
                            views: vec!["sess-02".into(), file_leaf.clone(), diff_leaf.clone()],
                            selected: file_leaf.clone(),
                        }),
                        LayoutNode::Panel(PanelNode {
                            id: "panel-placeholder".into(),
                            views: vec![note_leaf.clone()],
                            selected: note_leaf.clone(),
                        }),
                    ],
                }),
            ],
        })),
        floating: Vec::new(),
        hidden: Vec::new(),
        views,
        navigation: None,
    };

    register_theuth_view_types(&mut s.panes.ws.options);
    s.panes.ws.is_dark = dark;
    s.panes.ws.reduced_motion = true;
    s.panes.ws.settled = true;
    s.panes.ws.set_viewport(1144.0, 778.0);
    s.panes.ws.set_document(doc.clone(), false);
    s.panes.ws.focus("panel-chat-1");

    s.panes.leaves = vec![
        "sess-01".into(),
        "sess-02".into(),
        file_leaf,
        diff_leaf,
        art_leaf,
        note_leaf,
    ];
    s.panes.first = Some("sess-01".into());
    s.panes.focused = Some("sess-01".into());
    s.panes.selected = Some("sess-01".into());
    s.panes.active_space_id = "main".into();
    s.panes.spaces = vec![
        WorkspaceSpaceRecord {
            id: "main".into(),
            name: "Main".into(),
            color: None,
            layout: Some(doc),
            focused: Some("sess-01".into()),
            selected: Some("sess-01".into()),
            last_project: Some("theuth".into()),
        },
        WorkspaceSpaceRecord {
            id: "space-design".into(),
            name: "Design".into(),
            color: Some("violet".into()),
            layout: None,
            focused: None,
            selected: None,
            last_project: Some("design".into()),
        },
    ];
    s.panes.closed_stack = VecDeque::from([ClosedTile {
        leaf: "tile:diff:closed001".into(),
        view_type: TileKind::Diff.trellis_type(),
        params: json_params(json!({ "tileId": "diff:closed001", "kind": "diff" })),
        title: "Diff · composer.rs".into(),
        panel_id: "panel-tabs".into(),
        index: 2,
    }]);
}

/// 2×2 Trellis split in light polarity: chat pane, 3-tab group (`FileTile` active + chat + `DiffTile`),
/// `ArtifactTile`, and unported `Note` placeholder tile inside a real `TileFrame`.
pub fn scene_panes_split_2x2(s: &mut State) {
    seed_split_2x2(s, false);
}

/// Dark-mode counterpart of [`scene_panes_split_2x2`].
pub fn scene_panes_split_2x2_dark(s: &mut State) {
    seed_split_2x2(s, true);
}

/// Active drag from sidebar onto a single chat pane with right-edge `DropTarget` highlight and ghost pill.
pub fn scene_panes_drag_overlay(s: &mut State) {
    crate::sidebar::scenes::scene_sidebar_open(s);
    seed_status_strip(s);
    seed_pane_session_slices(s);

    s.route = Route::Session("sess-01".into());
    s.panes.tiles.clear();
    s.panes.web_views.clear();
    s.panes.floating_dock = FloatingDockState::default();

    let mut views = BTreeMap::new();
    views.insert(
        "sess-01".into(),
        ViewRecord {
            view_type: CHAT_TYPE.into(),
            params: Some(json_params(json!({ "sessionId": "sess-01" }))),
            title: Some("Port Trellis panes & tile adapter".into()),
        },
    );

    let doc = LayoutDocument {
        schema: 1,
        version: None,
        root: Some(LayoutNode::Panel(PanelNode {
            id: "panel-main".into(),
            views: vec!["sess-01".into()],
            selected: "sess-01".into(),
        })),
        floating: Vec::new(),
        hidden: Vec::new(),
        views,
        navigation: None,
    };

    register_theuth_view_types(&mut s.panes.ws.options);
    s.panes.ws.is_dark = false;
    s.panes.ws.reduced_motion = true;
    s.panes.ws.settled = true;
    // Expanded 256 px sidebar leaves 1184 x 878 px for the workspace at 1440x900.
    s.panes.ws.set_viewport(1184.0, 878.0);
    s.panes.ws.set_document(doc, false);
    s.panes.ws.focus("panel-main");

    s.panes.leaves = vec!["sess-01".into()];
    s.panes.first = Some("sess-01".into());
    s.panes.focused = Some("sess-01".into());
    s.panes.selected = Some("sess-01".into());
    s.panes.sidebar_drag = Some(SidebarDragState {
        payload: DragPayload::Session {
            session_id: "sess-02".into(),
            title: "Audit virtualizer jump offsets".into(),
        },
        label: "Audit virtualizer jump offsets".into(),
        pointer_x: 920.0,
        pointer_y: 340.0,
        target: Some(SidebarDragTarget {
            leaf: "sess-01".into(),
            edge: DropEdge::Right,
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 1184.0,
                h: 878.0,
            },
        }),
    });
}

/// Empty Trellis workspace with `EmptyWorkspace` prompt and `FloatingComposerDock` preview open.
pub fn scene_panes_empty(s: &mut State) {
    crate::sidebar::scenes::scene_sidebar_open(s);
    seed_status_strip(s);
    seed_pane_session_slices(s);

    // Route::Session with empty leaves + floating_dock.open == true routes into panes::view(s, cx),
    // rendering EmptyWorkspace alongside FloatingComposerDock.
    s.route = Route::Session("sess-01".into());
    s.panes.tiles.clear();
    s.panes.web_views.clear();
    s.panes.leaves.clear();
    s.panes.first = None;
    s.panes.focused = None;
    s.panes.selected = None;
    s.panes.sidebar_drag = None;
    s.panes.pending_drop = None;

    register_theuth_view_types(&mut s.panes.ws.options);
    s.panes.ws.is_dark = false;
    s.panes.ws.reduced_motion = true;
    s.panes.ws.settled = true;
    s.panes.ws.set_viewport(944.0, 778.0);
    s.panes.ws.set_document(LayoutDocument::default(), false);

    s.panes.floating_dock = FloatingDockState {
        open: true,
        session_id: Some("sess-01".into()),
        draft: "Open the diff tile alongside the session transcript".into(),
        minimized: false,
        reply_preview: Some(
            "Workspace is clear. Drag any chat or file here, or start a new turn below.".into(),
        ),
        active_turn_running: false,
    };
}
