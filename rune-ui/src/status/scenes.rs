//! Headless inspection scenes for Part C (global status bar, menus, expanded background tray,
//! stream drawer, and dark polarity).
//! Lane: `s3-scenes`.
//!
//! Every scene populates rich, deterministic in-memory `State` with ZERO network I/O,
//! settled animations, fixed timestamps, and `s.status.bar_hidden = false`.

#![allow(dead_code, unused_variables)]

use std::collections::BTreeMap;

use serde_json::json;

use crate::app::{Route, State};
use crate::composer::drafts::{Draft, QueuedInputItem};
use crate::composer_meta::SessionMeta;
use crate::panes::{TileKind, WorkspaceSpaceRecord};
use crate::session::{
    Entry, EntryKind, PendingApproval, Row, SessionActivity, SessionSlice, TodoItem, ToolStatus,
    TranscriptScrollState, TurnUsage,
};
use crate::status::{
    DesktopViewingInfo, HeldMessage, NoticeItem, NoticeKind, SessionStreamsState, SessionTrayState,
    StatusPopover, StreamSummary, SubagentPill, TrayPillItem,
};
use crate::wire::types::{ApprovalsState, MemoryMode};

/// Deterministic anchor timestamp: 2025-10-15T16:00:00Z.
const SCENE_NOW_MS: u64 = 1_760_544_000_000;

/// Deterministic 60-bucket Plucked-Cord sparkline wave.
fn active_spark_buckets() -> Vec<u32> {
    vec![
        0, 1, 2, 1, 0, 2, 4, 3, 1, 2, 5, 7, 4, 2, 1, 0, 2, 3, 6, 8, 5, 3, 2, 1, 3, 5, 4, 2, 1, 2,
        4, 7, 9, 6, 3, 2, 1, 3, 5, 4, 2, 1, 2, 4, 6, 8, 7, 4, 2, 3, 5, 6, 8, 9, 6, 4, 5, 7, 6, 4,
    ]
}

fn seed_status_session(s: &mut State, sid: &str, expanded_sidebar: bool) {
    if expanded_sidebar {
        crate::sidebar::scenes::scene_sidebar_open(s);
    } else {
        crate::sidebar::scenes::scene_sidebar_rail(s);
    }

    // Route::Session renders LiveSession + StatusBar directly (no Trellis pane split).
    s.panes.leaves.clear();
    s.panes.first = None;
    s.panes.focused = None;
    s.panes.selected = None;
    s.panes.floating_dock.open = false;
    s.panes.active_space_id = "main".into();
    s.panes.spaces = vec![
        WorkspaceSpaceRecord {
            id: "main".into(),
            name: "Main".into(),
            color: None,
            layout: None,
            focused: None,
            selected: None,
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
        WorkspaceSpaceRecord {
            id: "space-ops".into(),
            name: "Release Ops".into(),
            color: Some("emerald".into()),
            layout: None,
            focused: None,
            selected: None,
            last_project: Some("ops".into()),
        },
    ];

    s.route = Route::Session(sid.to_string());
    s.session.open_sheet = None;
    s.session.approvals.clear();
    s.session.asks.clear();
    s.session.secrets.clear();
    s.session.forms.clear();

    s.status.bar_hidden = false;
    s.status.active_popover = None;
    s.status.pause_all = false;
    s.status.notices.clear();
    s.status.current_notice = None;
    s.status.held_notice = None;
    s.status.held_notice_until_ms = 0;
    s.status.desktop_viewing = None;
    s.status.active_public_shares = 0;
    s.status.events_blip_until_ms = 0;
    s.status.buckets = active_spark_buckets();
    s.status.spark_snap_dir = 0;
    s.status.spark_snap_age_s = 1.0;
    s.status.last_rx_ms = SCENE_NOW_MS;
    s.status.last_roll_ms = SCENE_NOW_MS;
    s.status.trays.clear();
    s.status.streams.clear();

    s.composer.queued.clear();

    let entries = vec![
        Entry {
            id: "st-e1".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 240_000,
            removed: false,
            kind: EntryKind::User {
                text: "Verify the 22 px global status bar, Folded Horizon composer tray, and parallel stream drawer."
                    .into(),
                attachments: Vec::new(),
                channel: None,
                edited: false,
            },
        },
        Entry {
            id: "st-e2".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 180_000,
            removed: false,
            kind: EntryKind::StreamStart {
                stream_id: "stream-01".into(),
                label: "Audit dark-mode contrast".into(),
                model: Some("anthropic/claude-sonnet-4-6".into()),
            },
        },
        Entry {
            id: "st-e3".into(),
            seq: Some(3),
            ts_ms: SCENE_NOW_MS - 120_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: "Global status chrome sits pinned at the bottom (`22 px` height, tabular counters, 60-bucket Plucked-Cord sparkline) while session-scoped trays and composer pills anchor directly above the input box."
                    .into(),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: Some(TurnUsage {
                    input_tokens: 34_200,
                    output_tokens: 214,
                    cache_read_tokens: 28_600,
                    cost_usd: 0.024,
                }),
                stamp: Some("15:58".into()),
            },
        },
    ];

    let rows = vec![
        Row::Entry {
            key: "entry:st-e1".into(),
            entry_idx: 0,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:st-e2".into(),
            entry_idx: 1,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:st-e3".into(),
            entry_idx: 2,
            prompts: Vec::new(),
        },
    ];

    s.session.slices.insert(
        sid.into(),
        SessionSlice {
            id: sid.into(),
            title: "Status Bar, Tray & Streams Parity".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-opus-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            running: true,
            activity: SessionActivity::Thinking,
            status_text: Some("Coordinating parallel stream…".into()),
            entries,
            rows,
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

    s.meta.sessions.insert(
        sid.into(),
        SessionMeta {
            model: Some("anthropic/claude-opus-4-6".into()),
            effort: Some("high".into()),
            memory_mode: Some(MemoryMode::Endless),
            context_used: Some(48_600),
            context_size: Some(200_000),
            prompt_tokens: Some(41_200),
            cached_tokens: Some(33_900),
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

fn seed_full_bar_chips(s: &mut State, sid: &str) {
    s.status.pause_all = true;
    s.status.desktop_viewing = Some(DesktopViewingInfo {
        session_id: sid.into(),
        label: "studio-m4".into(),
        interactive: true,
    });
    s.status.active_public_shares = 2;
    s.status.events_blip_until_ms = SCENE_NOW_MS + 4_000;
    s.status.spark_snap_dir = 1;
    s.status.spark_snap_age_s = 0.0;

    let live_notice = NoticeItem {
        id: "not-live-1".into(),
        kind: NoticeKind::Progress,
        text: "Indexing 18 Surface 3 scene baselines…".into(),
        detail: Some("14 of 18 snapshots verified at 1200×800".into()),
        created_ms: SCENE_NOW_MS - 12_000,
        expires_ms: None,
        action_label: Some("Inspect".into()),
        cancel_label: Some("Cancel".into()),
    };
    s.status.current_notice = Some(live_notice.clone());
    s.status.notices = vec![
        live_notice,
        NoticeItem {
            id: "not-done-1".into(),
            kind: NoticeKind::Done,
            text: "Trellis layout snapshot saved".into(),
            detail: Some("Main workspace · 4 panes".into()),
            created_ms: SCENE_NOW_MS - 95_000,
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
        NoticeItem {
            id: "not-warn-1".into(),
            kind: NoticeKind::Warn,
            text: "Remote node studio-m4 latency 240 ms".into(),
            detail: Some("Mesh heartbeat jitter elevated".into()),
            created_ms: SCENE_NOW_MS - 210_000,
            expires_ms: None,
            action_label: Some("Retry".into()),
            cancel_label: None,
        },
    ];

    s.composer.queued = vec![
        QueuedInputItem {
            id: "q-1".into(),
            text: "Run overflow check across narrow panes".into(),
            defer: false,
            held: false,
            files: Vec::new(),
        },
        QueuedInputItem {
            id: "q-2".into(),
            text: "Hold until dark-mode audit finishes".into(),
            defer: true,
            held: true,
            files: Vec::new(),
        },
    ];

    // Pending approval also guarantees NeedsYou badge is populated alongside sidebar attention items.
    s.session.approvals.insert(
        "appr-status-1".into(),
        PendingApproval {
            id: "appr-status-1".into(),
            session_id: sid.into(),
            call_id: None,
            tool: "run_command".into(),
            summary: "Capture headless PNG baselines".into(),
            detail: json!({ "command": "theuth-rune --scene status-bar-full" }),
            risk: "low".into(),
            expires_ms: Some(SCENE_NOW_MS + 120_000),
            group_id: None,
        },
    );
}

fn seed_expanded_tray(s: &mut State, sid: &str) {
    s.status.trays.insert(
        sid.into(),
        SessionTrayState {
            horizon_open: true,
            horizon_anim: 1.0,
            tray_items: vec![
                TrayPillItem {
                    id: "tp-job".into(),
                    kind: "job".into(),
                    label: "cargo nextest".into(),
                    badge: Some("48/64".into()),
                    running: true,
                    tile_kind: Some(TileKind::Jobs),
                },
                TrayPillItem {
                    id: "tp-file".into(),
                    kind: "file".into(),
                    label: "bar.rs".into(),
                    badge: None,
                    running: false,
                    tile_kind: Some(TileKind::File),
                },
                TrayPillItem {
                    id: "tp-diff".into(),
                    kind: "diff".into(),
                    label: "+142 −18".into(),
                    badge: Some("3".into()),
                    running: false,
                    tile_kind: Some(TileKind::Diff),
                },
                TrayPillItem {
                    id: "tp-art".into(),
                    kind: "artifact".into(),
                    label: "Parity Report".into(),
                    badge: None,
                    running: false,
                    tile_kind: Some(TileKind::Artifact),
                },
                TrayPillItem {
                    id: "tp-term".into(),
                    kind: "terminal".into(),
                    label: "zsh · rune-ui".into(),
                    badge: None,
                    running: true,
                    tile_kind: Some(TileKind::Terminals),
                },
                TrayPillItem {
                    id: "tp-ctx".into(),
                    kind: "context".into(),
                    label: "Endless Memory".into(),
                    badge: Some("G4".into()),
                    running: false,
                    tile_kind: Some(TileKind::Context),
                },
            ],
            subagents: vec![
                SubagentPill {
                    session_id: "sub-01".into(),
                    title: "Audit dark-mode contrast".into(),
                    running: true,
                    unread: false,
                    status: "running".into(),
                },
                SubagentPill {
                    session_id: "sub-02".into(),
                    title: "Verify citation links".into(),
                    running: false,
                    unread: true,
                    status: "done".into(),
                },
                SubagentPill {
                    session_id: "sub-03".into(),
                    title: "Check Trellis keymap".into(),
                    running: false,
                    unread: false,
                    status: "done".into(),
                },
            ],
            docs: vec![
                ("doc-s3".into(), "Surface 3 Contract".into()),
                ("doc-trellis".into(), "Trellis Parity Notes".into()),
            ],
            links: vec![
                ("https://rune.dev/docs".into(), "Rune Docs".into()),
                ("https://danfessler.com/trellis".into(), "Trellis Spec".into()),
            ],
            held: vec![
                HeldMessage {
                    input_id: "held-1".into(),
                    preview: "Wait until nextest finishes before rebasing".into(),
                    deadline_ms: SCENE_NOW_MS + 18_000,
                },
                HeldMessage {
                    input_id: "held-2".into(),
                    preview: "Attach updated dark-mode screenshot to PR".into(),
                    deadline_ms: SCENE_NOW_MS + 45_000,
                },
            ],
            advisor_enabled: true,
            advisor_model: Some("openai/o3".into()),
            web_enabled: true,
            web_provider: Some("brave".into()),
            double_active: true,
            tool_envs: vec![
                ("mac-dev".into(), "active".into()),
                ("docker-ci".into(), "available".into()),
            ],
            contact_allow_pending: Some(("contact-alex".into(), "Alex via Signal".into())),
        },
    );

    if let Some(slice) = s.session.slices.get_mut(sid) {
        slice.todos = vec![
            TodoItem {
                id: "st-td-1".into(),
                content: "Verify Folded Horizon drawer open geometry".into(),
                status: "completed".into(),
                priority: Some("high".into()),
            },
            TodoItem {
                id: "st-td-2".into(),
                content: "Check HeldStrip countdown pill width".into(),
                status: "in_progress".into(),
                priority: Some("high".into()),
            },
            TodoItem {
                id: "st-td-3".into(),
                content: "Verify Advisor, Web, Double & ToolEnv pills".into(),
                status: "pending".into(),
                priority: Some("medium".into()),
            },
            TodoItem {
                id: "st-td-4".into(),
                content: "Confirm ContactAllowBanner button alignment".into(),
                status: "pending".into(),
                priority: Some("low".into()),
            },
        ];
    }

    let draft_text = "Compare the Folded Horizon tray height against Tauri desktop.";
    s.composer.editor.replace_text(draft_text);
    s.composer.drafts.by.insert(
        sid.into(),
        Draft {
            text: draft_text.into(),
            ..Default::default()
        },
    );
}

fn seed_streams_state(s: &mut State, sid: &str, open_drawer: bool) {
    // Seed the child parallel stream's own SessionSlice so StreamDrawer renders real transcript rows.
    let stream_entries = vec![
        Entry {
            id: "str1-e1".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 175_000,
            removed: false,
            kind: EntryKind::User {
                text: "Check dark-mode border contrast across StatusBar, Tray, and StreamDrawer."
                    .into(),
                attachments: Vec::new(),
                channel: None,
                edited: false,
            },
        },
        Entry {
            id: "str1-e2".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 160_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-str1-read".into(),
                name: "read_file".into(),
                input: json!({ "path": "rune-ui/src/status/bar.rs" }),
                output: Some(json!("Checked 22 px bar tokens")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 160_000,
                ended_ms: Some(SCENE_NOW_MS - 159_700),
                meta: json!({}),
            },
        },
        Entry {
            id: "str1-e3".into(),
            seq: Some(3),
            ts_ms: SCENE_NOW_MS - 140_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: "All dark hairline dividers (`1 px` `border-subtle`) and sparkline strokes meet AA contrast with zero clipping at 960 px dock threshold."
                    .into(),
                streaming: false,
                model: Some("anthropic/claude-sonnet-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: Some(TurnUsage {
                    input_tokens: 14_100,
                    output_tokens: 112,
                    cache_read_tokens: 11_400,
                    cost_usd: 0.009,
                }),
                stamp: Some("15:57".into()),
            },
        },
    ];
    let stream_rows = vec![
        Row::Entry {
            key: "entry:str1-e1".into(),
            entry_idx: 0,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:str1-e2".into(),
            entry_idx: 1,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:str1-e3".into(),
            entry_idx: 2,
            prompts: Vec::new(),
        },
    ];
    s.session.slices.insert(
        "stream-01".into(),
        SessionSlice {
            id: "stream-01".into(),
            title: "Audit dark-mode contrast".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-sonnet-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            running: true,
            activity: SessionActivity::Streaming,
            status_text: Some("Auditing contrast tokens…".into()),
            entries: stream_entries,
            rows: stream_rows,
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

    let mut row_y_offsets = BTreeMap::new();
    row_y_offsets.insert("st-e2".into(), 124.0);
    row_y_offsets.insert("st-e3".into(), 268.0);

    s.status.streams.insert(
        sid.into(),
        SessionStreamsState {
            streams: vec![
                StreamSummary {
                    stream_id: "stream-01".into(),
                    label: "Audit dark-mode contrast".into(),
                    status: "running".into(),
                    anchor_entry_id: Some("st-e2".into()),
                    unread: 0,
                },
                StreamSummary {
                    stream_id: "stream-02".into(),
                    label: "Verify sparkline buckets".into(),
                    status: "done".into(),
                    anchor_entry_id: Some("st-e2".into()),
                    unread: 2,
                },
                StreamSummary {
                    stream_id: "stream-03".into(),
                    label: "Check overflow script".into(),
                    status: "done".into(),
                    anchor_entry_id: Some("st-e3".into()),
                    unread: 0,
                },
            ],
            open_stream_id: if open_drawer {
                Some("stream-01".into())
            } else {
                None
            },
            docked: open_drawer,
            row_y_offsets,
        },
    );
}

// ---------------------------------------------------------------------------
// Exported Part C scenes
// ---------------------------------------------------------------------------

/// Global 22 px `StatusBar` with every chip populated (workspace, engine, pause-all,
/// queued, needs-you, live notice, desktop viewing, public shares, events blip, sparkline).
pub fn scene_status_bar_full(s: &mut State) {
    let sid = "sess-01";
    seed_status_session(s, sid, true);
    seed_full_bar_chips(s, sid);
}

/// Global `StatusBar` with `NoticeHistory` popover open across all 5 `NoticeKind`s
/// (and 3 workspaces configured on `WorkspaceChip`).
pub fn scene_status_bar_menus(s: &mut State) {
    let sid = "sess-01";
    seed_status_session(s, sid, true);

    let notices = vec![
        NoticeItem {
            id: "nh-1".into(),
            kind: NoticeKind::Progress,
            text: "Running Surface 3 snapshot suite (14/18)".into(),
            detail: Some("Zero overflows detected so far".into()),
            created_ms: SCENE_NOW_MS - 8_000,
            expires_ms: None,
            action_label: Some("View".into()),
            cancel_label: Some("Stop".into()),
        },
        NoticeItem {
            id: "nh-2".into(),
            kind: NoticeKind::Done,
            text: "Published share link https://share.theuth.ai/s/9f2a8c1e".into(),
            detail: Some("Copied URL to clipboard".into()),
            created_ms: SCENE_NOW_MS - 65_000,
            expires_ms: None,
            action_label: Some("Open".into()),
            cancel_label: None,
        },
        NoticeItem {
            id: "nh-3".into(),
            kind: NoticeKind::Info,
            text: "Switched workspace layout to Main (4 panes)".into(),
            detail: None,
            created_ms: SCENE_NOW_MS - 140_000,
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
        NoticeItem {
            id: "nh-4".into(),
            kind: NoticeKind::Warn,
            text: "Compactor spend approaching daily soft cap ($0.92 / $1.00)".into(),
            detail: Some("Memory compaction continues normally".into()),
            created_ms: SCENE_NOW_MS - 320_000,
            expires_ms: None,
            action_label: Some("Memory".into()),
            cancel_label: None,
        },
        NoticeItem {
            id: "nh-5".into(),
            kind: NoticeKind::Error,
            text: "MCP server `browser` timed out after 30 s".into(),
            detail: Some("Click Retry to reconnect local bridge".into()),
            created_ms: SCENE_NOW_MS - 540_000,
            expires_ms: None,
            action_label: Some("Retry".into()),
            cancel_label: None,
        },
    ];

    s.status.current_notice = notices.first().cloned();
    s.status.notices = notices;
    s.status.active_popover = Some(StatusPopover::NoticeHistory);
}

/// Session composer with Folded Horizon tray fully expanded (`horizon_open = true`,
/// `horizon_anim = 1.0`), `TrayItems`, `SubagentStrip`, docs/links, `HeldStrip`,
/// `ContactAllowBanner`, and every composer pill active.
pub fn scene_status_tray_expanded(s: &mut State) {
    let sid = "sess-01";
    seed_status_session(s, sid, false);
    seed_expanded_tray(s, sid);
    s.composer.queued = vec![QueuedInputItem {
        id: "q-tray-1".into(),
        text: "Run visual diff once all scenes settle".into(),
        defer: false,
        held: false,
        files: Vec::new(),
    }];
}

/// Session with `StreamRail`, `StreamHeaderPills`, and docked `StreamDrawer` open
/// (56 px collapsed sidebar rail gives 1144 px pane width >= 960 px dock threshold).
pub fn scene_status_stream_drawer(s: &mut State) {
    let sid = "sess-01";
    seed_status_session(s, sid, false);
    seed_streams_state(s, sid, true);
}

/// Dark-mode `StatusBar` with every chip populated, expanded Folded Horizon tray,
/// and active `StreamRail` / `StreamHeaderPills`.
pub fn scene_status_bar_dark(s: &mut State) {
    let sid = "sess-01";
    seed_status_session(s, sid, false);
    seed_full_bar_chips(s, sid);
    seed_expanded_tray(s, sid);
    seed_streams_state(s, sid, false);
}
