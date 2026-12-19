//! Headless inspection scenes for Part B (kitchen-sink transcript, tools, approvals,
//! surface/diagrams, artifacts/media, cells/peers, header/panels).
//! Lane: `s3-scenes`.
//!
//! Architecture invariant: this file lives under `crate::session` and NEVER imports `trellis`.
//! Every scene populates rich, deterministic in-memory `State` with ZERO network I/O,
//! fixed timestamps, and `s.status.bar_hidden = false`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::app::{Route, State};
use crate::composer_meta::SessionMeta;
use crate::session::cells::CellRunState;
use crate::session::media_gallery::LightboxState;
use crate::session::{
    ActivityItem, AttachmentRef, Entry, EntryKind, OpenSheet, PendingApproval, PendingAsk,
    PendingElementForm, PendingSecret, PromptKind, PromptRef, Row, SessionActivity, SessionSlice,
    TodoItem, ToolStatus, TranscriptScrollState, TurnUsage,
};
use crate::status::{SessionTrayState, SubagentPill, TrayPillItem};
use crate::wire::types::{
    AgentCoverage, ApprovalsState, CompactorProfile, CostBucket, CostScope, EndlessStats,
    GuardTrips, MemoryMode, Money, SessionCost, SessionMemory, TailMode, TokenTotals, ViewLine,
};

/// Deterministic anchor timestamp: 2025-10-15T16:00:00Z.
const SCENE_NOW_MS: u64 = 1_760_544_000_000;

fn prepare_session_base(s: &mut State, session_id: &str, expanded_sidebar: bool) {
    if expanded_sidebar {
        crate::sidebar::scenes::scene_sidebar_open(s);
    } else {
        crate::sidebar::scenes::scene_sidebar_rail(s);
    }

    // Route::Session renders LiveSession directly when panes.leaves is empty and floating_dock is closed.
    s.panes.leaves.clear();
    s.panes.first = None;
    s.panes.focused = None;
    s.panes.selected = None;
    s.panes.floating_dock.open = false;

    s.route = Route::Session(session_id.to_string());
    s.session.open_sheet = None;
    s.session.approvals.clear();
    s.session.asks.clear();
    s.session.secrets.clear();
    s.session.forms.clear();
    s.session.cells.runs.clear();
    s.session.cells.kernels.clear();
    s.session.cells.confirm_line = None;
    s.session.media_lightboxes.clear();

    s.status.bar_hidden = false;
    s.status.pause_all = false;
    s.status.active_popover = None;
    s.status.buckets = vec![
        0, 1, 0, 2, 1, 0, 1, 3, 2, 1, 0, 0, 2, 3, 1, 0, 1, 2, 1, 0, 2, 4, 3, 1, 0, 1, 2, 1, 0, 1,
        2, 3, 2, 1, 0, 2, 1, 1, 0, 1, 3, 2, 2, 1, 4, 5, 3, 2, 1, 0, 1, 2, 3, 2, 1, 2, 3, 2, 1, 1,
    ];
    s.status.spark_snap_dir = 0;
    s.status.spark_snap_age_s = 1.0;
    s.status.last_rx_ms = SCENE_NOW_MS;
    s.status.last_roll_ms = SCENE_NOW_MS;

    s.meta.sessions.insert(
        session_id.to_string(),
        SessionMeta {
            model: Some("anthropic/claude-opus-4-6".into()),
            effort: Some("high".into()),
            memory_mode: Some(MemoryMode::Endless),
            context_used: Some(54_200),
            context_size: Some(200_000),
            prompt_tokens: Some(46_800),
            cached_tokens: Some(38_900),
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

fn entry_rows(entries: &[Entry]) -> Vec<Row> {
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| Row::Entry {
            key: format!("entry:{}", e.id),
            entry_idx: i,
            prompts: Vec::new(),
        })
        .collect()
}

fn fence(lang: &str, body: &str) -> String {
    format!("```{lang}\n{body}\n```")
}

// ---------------------------------------------------------------------------
// 1 & 2. Kitchen Sink (Light & Dark)
// ---------------------------------------------------------------------------

fn seed_kitchen_sink(s: &mut State) {
    let sid = "sess-01";
    prepare_session_base(s, sid, true);

    let assistant_md = concat!(
        "## Transcript Parity Audit\n\n",
        "All eight virtualized row kinds map cleanly onto Rune `vlist` with sticky-bottom ",
        "tracking and per-row disclosure keys. See the frozen spec in ",
        "[Surface 3 Contract](theuth://doc/surface-3-spec) and the row builder in ",
        "[rows.rs](theuth://file/rune-ui/src/session/rows.rs#L12-L48).\n\n",
        "| Row Variant | Component | Disclosure |\n",
        "| --- | --- | --- |\n",
        "| `Row::Entry` | `Message` | per-card |\n",
        "| `Row::Run` | `ToolRunCard` | folded by default |\n",
        "| `Row::Activity` | `ActivityGroupCard` | quiet batch |\n",
        "| `Row::Gap` | `SessionGap` | divider |\n\n",
        "```rust\n",
        "pub fn build_rows(slice: &SessionSlice) -> Vec<Row> {\n",
        "    // Fold consecutive quiet tools into Row::Run and quiet streaks into Row::Activity.\n",
        "    slice.rows.clone()\n",
        "}\n",
        "```"
    );

    let entries = vec![
        // 0: User with attachments & edited marker
        Entry {
            id: "ks-e0".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 420_000,
            removed: false,
            kind: EntryKind::User {
                text: "Audit the Surface 3 transcript rows, folding heuristics, and error recovery states."
                    .into(),
                attachments: vec![
                    AttachmentRef {
                        name: "CONTRACT.md".into(),
                        path: Some("/Users/sky/Develop/skymoore/theuth-rune-s3/rune-ui/CONTRACT.md".into()),
                        mime: Some("text/markdown".into()),
                        size: Some(48_210),
                    },
                    AttachmentRef {
                        name: "transcript-wire.json".into(),
                        path: Some("/tmp/transcript-wire.json".into()),
                        mime: Some("application/json".into()),
                        size: Some(6_420),
                    },
                ],
                channel: None,
                edited: true,
            },
        },
        // 1: Reasoning block
        Entry {
            id: "ks-e1".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 405_000,
            removed: false,
            kind: EntryKind::Reasoning {
                text: "Checking `rows.ts` folding thresholds: consecutive read-only tool calls collapse into a `ToolRunCard`; non-essential info + search bursts fold into `ActivityGroupCard`."
                    .into(),
                streaming: false,
                duration_ms: Some(1_840),
            },
        },
        // 2..=4: Folded Row::Run (3 read-only tool calls)
        Entry {
            id: "ks-e2".into(),
            seq: Some(3),
            ts_ms: SCENE_NOW_MS - 400_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-ks-read".into(),
                name: "read_file".into(),
                input: json!({ "path": "rune-ui/src/session/rows.rs" }),
                output: Some(json!("184 lines read")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 400_000,
                ended_ms: Some(SCENE_NOW_MS - 399_650),
                meta: json!({}),
            },
        },
        Entry {
            id: "ks-e3".into(),
            seq: Some(4),
            ts_ms: SCENE_NOW_MS - 399_500,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-ks-find".into(),
                name: "code_find".into(),
                input: json!({ "query": "ActivityGroupCard" }),
                output: Some(json!("3 matches across 2 files")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 399_500,
                ended_ms: Some(SCENE_NOW_MS - 399_120),
                meta: json!({}),
            },
        },
        Entry {
            id: "ks-e4".into(),
            seq: Some(5),
            ts_ms: SCENE_NOW_MS - 399_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-ks-refs".into(),
                name: "code_refs".into(),
                input: json!({ "symbol": "buildRows" }),
                output: Some(json!("5 call sites")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 399_000,
                ended_ms: Some(SCENE_NOW_MS - 398_700),
                meta: json!({}),
            },
        },
        // 5: Assistant markdown + table + code + citations + usage/stamp
        Entry {
            id: "ks-e5".into(),
            seq: Some(6),
            ts_ms: SCENE_NOW_MS - 360_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: assistant_md.into(),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: Some(TurnUsage {
                    input_tokens: 46_800,
                    output_tokens: 612,
                    cache_read_tokens: 38_900,
                    cost_usd: 0.041,
                }),
                stamp: Some("15:54".into()),
            },
        },
        // 6: Compacted boundary
        Entry {
            id: "ks-e6".into(),
            seq: Some(7),
            ts_ms: SCENE_NOW_MS - 240_000,
            removed: false,
            kind: EntryKind::Compacted {
                before_tokens: 124_800,
                after_tokens: 28_400,
                summary: Some(
                    "Folded 42 earlier exploration turns into endless memory generation 4.".into(),
                ),
            },
        },
        // 7..=9: ActivityGroupCard items (1 Info + 2 Tools)
        Entry {
            id: "ks-e7".into(),
            seq: Some(8),
            ts_ms: SCENE_NOW_MS - 180_000,
            removed: false,
            kind: EntryKind::Info {
                text: "Refreshed crate workspace index in 420 ms".into(),
                subtle: true,
            },
        },
        Entry {
            id: "ks-e8".into(),
            seq: Some(9),
            ts_ms: SCENE_NOW_MS - 175_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-ks-web".into(),
                name: "search_web".into(),
                input: json!({ "query": "rune vlist ScrollAnchor pin_bottom" }),
                output: Some(json!("4 results returned")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 175_000,
                ended_ms: Some(SCENE_NOW_MS - 173_800),
                meta: json!({}),
            },
        },
        Entry {
            id: "ks-e9".into(),
            seq: Some(10),
            ts_ms: SCENE_NOW_MS - 173_500,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-ks-url".into(),
                name: "read_url".into(),
                input: json!({ "url": "https://docs.rune.dev/vlist" }),
                output: Some(json!("1,240 words extracted")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 173_500,
                ended_ms: Some(SCENE_NOW_MS - 172_600),
                meta: json!({}),
            },
        },
        // 10: ErrorCard
        Entry {
            id: "ks-e10".into(),
            seq: Some(11),
            ts_ms: SCENE_NOW_MS - 90_000,
            removed: false,
            kind: EntryKind::Error {
                message: "Upstream provider returned HTTP 429; exponential backoff exhausted after 3 retries."
                    .into(),
                code: Some("rate_limit_exceeded".into()),
                retryable: true,
                message_file: None,
            },
        },
        // 11: Advisory
        Entry {
            id: "ks-e11".into(),
            seq: Some(12),
            ts_ms: SCENE_NOW_MS - 45_000,
            removed: false,
            kind: EntryKind::Advisory {
                text: "Verify `TranscriptScrollState::pinned_bottom` stays latched while streaming rows grow."
                    .into(),
                model: Some("openai/o3".into()),
                kind: "advisor".into(),
            },
        },
        // 12: Active streaming Assistant reply
        Entry {
            id: "ks-e12".into(),
            seq: Some(13),
            ts_ms: SCENE_NOW_MS - 4_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: "Retrying with the warm prompt cache — verifying the last scroll anchor invariant before sealing Surface 3"
                    .into(),
                streaming: true,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: None,
                usage: None,
                stamp: Some("16:00".into()),
            },
        },
    ];

    let rows = vec![
        Row::Entry {
            key: "entry:ks-e0".into(),
            entry_idx: 0,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:ks-e1".into(),
            entry_idx: 1,
            prompts: Vec::new(),
        },
        Row::Run {
            key: "run:ks-e2".into(),
            entry_indices: vec![2, 3, 4],
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:ks-e5".into(),
            entry_idx: 5,
            prompts: Vec::new(),
        },
        Row::Gap {
            key: "gap:ks-1".into(),
            label: "Earlier — 2 hours ago".into(),
        },
        Row::Entry {
            key: "entry:ks-e6".into(),
            entry_idx: 6,
            prompts: Vec::new(),
        },
        Row::Activity {
            key: "activity:ks-e7".into(),
            items: vec![ActivityItem::Single(7), ActivityItem::Run(vec![8, 9])],
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:ks-e10".into(),
            entry_idx: 10,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:ks-e11".into(),
            entry_idx: 11,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:ks-e12".into(),
            entry_idx: 12,
            prompts: Vec::new(),
        },
    ];

    s.session.slices.insert(
        sid.into(),
        SessionSlice {
            id: sid.into(),
            title: "Port Trellis panes & transcript rows".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-opus-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            running: true,
            activity: SessionActivity::Streaming,
            status_text: Some("Streaming reply…".into()),
            entries,
            rows,
            rows_version: 1,
            prefix_version: 1,
            todos: vec![
                TodoItem {
                    id: "td-1".into(),
                    content: "Port all 8 Row variants & disclosure keys".into(),
                    status: "completed".into(),
                    priority: Some("high".into()),
                },
                TodoItem {
                    id: "td-2".into(),
                    content: "Verify sticky-bottom scroll latch during streaming".into(),
                    status: "in_progress".into(),
                    priority: Some("high".into()),
                },
                TodoItem {
                    id: "td-3".into(),
                    content: "Capture 18 deterministic Surface 3 scene snapshots".into(),
                    status: "pending".into(),
                    priority: Some("medium".into()),
                },
            ],
            next_steps: vec![
                "Open the tool cards family".into(),
                "Inspect endless memory view".into(),
            ],
            scroll: TranscriptScrollState {
                pinned_bottom: true,
                active_row: 9,
                ..Default::default()
            },
            ..Default::default()
        },
    );

    // Compact BackgroundArea above the session composer.
    s.status.trays.insert(
        sid.into(),
        SessionTrayState {
            horizon_open: false,
            horizon_anim: 0.0,
            tray_items: vec![
                TrayPillItem {
                    id: "tray-jobs".into(),
                    kind: "job".into(),
                    label: "cargo nextest".into(),
                    badge: Some("1".into()),
                    running: true,
                    tile_kind: None,
                },
                TrayPillItem {
                    id: "tray-files".into(),
                    kind: "file".into(),
                    label: "rows.rs".into(),
                    badge: None,
                    running: false,
                    tile_kind: None,
                },
            ],
            subagents: vec![SubagentPill {
                session_id: "sub-01".into(),
                title: "Audit citation links".into(),
                running: true,
                unread: false,
                status: "running".into(),
            }],
            advisor_enabled: true,
            advisor_model: Some("openai/o3".into()),
            web_enabled: true,
            web_provider: Some("brave".into()),
            ..Default::default()
        },
    );
}

/// Kitchen-sink `LiveSession` scene in light polarity.
pub fn scene_session_kitchen_sink(s: &mut State) {
    seed_kitchen_sink(s);
}

/// Kitchen-sink `LiveSession` scene in dark polarity.
pub fn scene_session_kitchen_sink_dark(s: &mut State) {
    seed_kitchen_sink(s);
}

// ---------------------------------------------------------------------------
// 3. Tools Family
// ---------------------------------------------------------------------------

/// Expanded tool cards family: `ToolRunCard`, `FileViewCard`, `DiffViewCard` (unified + split),
/// `JobCard`, `McpAppCard`, `WebArchiveCard`, `SharePublishCard`, `ViewOpenedCard`,
/// `PtyViewCard`, `ReminderCard`, `ScrapeCard`, and expanded `PlainTool`.
pub fn scene_session_tools_family(s: &mut State) {
    let sid = "sess-tools";
    prepare_session_base(s, sid, false);

    let file_preview = concat!(
        "pub fn classify_tool(name: &str) -> ToolFamily {\n",
        "    match name {\n",
        "        \"show_file\" => ToolFamily::FileView,\n",
        "        \"show_diff\" => ToolFamily::DiffView,\n",
        "        _ => ToolFamily::Plain,\n",
        "    }\n",
        "}\n"
    );

    let unified_patch = concat!(
        "diff --git a/rune-ui/src/session/message_tool.rs b/rune-ui/src/session/message_tool.rs\n",
        "--- a/rune-ui/src/session/message_tool.rs\n",
        "+++ b/rune-ui/src/session/message_tool.rs\n",
        "@@ -18,5 +18,9 @@ pub fn view_tool(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry\n",
        "     match name {\n",
        "-        \"show_file\" => plain_tool(s, cx, ctx, entry),\n",
        "+        \"show_file\" => view_cards::file_view_card(s, cx, ctx, entry),\n",
        "+        \"show_diff\" => view_cards::diff_view_card(s, cx, ctx, entry),\n",
        "+        \"show_pty\" => view_cards::pty_view_card(s, cx, ctx, entry),\n",
        "         _ => plain_tool(s, cx, ctx, entry),\n",
        "     }\n"
    );

    let archive_json = json!({
        "archive": "arc_20251015_01",
        "snapshot": "snap_004",
        "url": "https://rune.dev/blog/zero-alloc-vlist",
        "title": "Zero-Allocation Virtual Lists in Rune",
        "site": "rune.dev",
        "capturedAt": "2025-10-15T15:48:00Z",
        "words": 2410,
        "bytes": 68420,
        "formats": ["md", "html", "pdf"],
        "excerpt": "By separating layout measurement from element tree construction, Rune renders 10,000 transcript rows at a steady 120 Hz."
    })
    .to_string();

    let entries = vec![
        // 0..=2: Expanded ToolRunCard (3 calls, 3rd errored)
        Entry {
            id: "tf-r1".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 300_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-1".into(),
                name: "read_file".into(),
                input: json!({ "path": "rune-ui/src/session/message_tool.rs", "start_line": 1, "end_line": 60 }),
                output: Some(json!("60 lines read (2.1 KB)")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 300_000,
                ended_ms: Some(SCENE_NOW_MS - 299_720),
                meta: json!({}),
            },
        },
        Entry {
            id: "tf-r2".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 299_600,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-2".into(),
                name: "code_find".into(),
                input: json!({ "query": "parseFileViewReceipt" }),
                output: Some(json!("2 matches in view_cards.rs")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 299_600,
                ended_ms: Some(SCENE_NOW_MS - 299_280),
                meta: json!({}),
            },
        },
        Entry {
            id: "tf-r3".into(),
            seq: Some(3),
            ts_ms: SCENE_NOW_MS - 299_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-3".into(),
                name: "run_command".into(),
                input: json!({ "command": "rg TODO rune-ui/src/session/view_cards.rs" }),
                output: Some(json!("exit code 1: no matches found")),
                status: ToolStatus::Error,
                started_ms: SCENE_NOW_MS - 299_000,
                ended_ms: Some(SCENE_NOW_MS - 298_810),
                meta: json!({ "exit_code": 1 }),
            },
        },
        // 3: FileViewCard
        Entry {
            id: "tf-file".into(),
            seq: Some(4),
            ts_ms: SCENE_NOW_MS - 270_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-file".into(),
                name: "show_file".into(),
                input: json!({
                    "path": "rune-ui/src/session/message_tool.rs",
                    "line": 10,
                    "end_line": 18,
                    "title": "message_tool.rs"
                }),
                output: Some(json!(
                    "file view opened · message_tool.rs · tile file:1a2b3c4d5e6f7081\npath: /Users/sky/Develop/skymoore/theuth-rune-s3/rune-ui/src/session/message_tool.rs#L10-L18"
                )),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 270_000,
                ended_ms: Some(SCENE_NOW_MS - 269_840),
                meta: json!({
                    "tileId": "file:1a2b3c4d5e6f7081",
                    "language": "rust",
                    "content": file_preview
                }),
            },
        },
        // 4: DiffViewCard (unified)
        Entry {
            id: "tf-diff-u".into(),
            seq: Some(5),
            ts_ms: SCENE_NOW_MS - 250_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-diff-u".into(),
                name: "show_diff".into(),
                input: json!({
                    "title": "message_tool.rs (unified)",
                    "mode": "unified",
                    "paths": ["rune-ui/src/session/message_tool.rs"]
                }),
                output: Some(json!(
                    "diff view opened · message_tool.rs (unified) · tile diff:2b3c4d5e6f708192\nspec: {\"kind\":\"git\",\"ref\":\"HEAD\",\"paths\":[\"rune-ui/src/session/message_tool.rs\"]}\n1 file changed, +3 −1."
                )),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 250_000,
                ended_ms: Some(SCENE_NOW_MS - 249_700),
                meta: json!({
                    "mode": "unified",
                    "patch": unified_patch,
                    "additions": 3,
                    "deletions": 1
                }),
            },
        },
        // 5: DiffViewCard (split)
        Entry {
            id: "tf-diff-s".into(),
            seq: Some(6),
            ts_ms: SCENE_NOW_MS - 240_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-diff-s".into(),
                name: "show_diff".into(),
                input: json!({
                    "title": "message_tool.rs (split)",
                    "mode": "split",
                    "paths": ["rune-ui/src/session/message_tool.rs"]
                }),
                output: Some(json!(
                    "diff view opened · message_tool.rs (split) · tile diff:3c4d5e6f708192a3\nspec: {\"kind\":\"git\",\"ref\":\"HEAD\",\"mode\":\"split\",\"paths\":[\"rune-ui/src/session/message_tool.rs\"]}\n1 file changed, +3 −1."
                )),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 240_000,
                ended_ms: Some(SCENE_NOW_MS - 239_650),
                meta: json!({
                    "mode": "split",
                    "patch": unified_patch,
                    "additions": 3,
                    "deletions": 1
                }),
            },
        },
        // 6: JobCard (background running process)
        Entry {
            id: "tf-job".into(),
            seq: Some(7),
            ts_ms: SCENE_NOW_MS - 220_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-job".into(),
                name: "bash".into(),
                input: json!({ "command": "cargo nextest run -p trellis --no-fail-fast", "background": true }),
                output: Some(json!("Running 64 tests across 9 suites… 48 passed, 0 failed")),
                status: ToolStatus::Running,
                started_ms: SCENE_NOW_MS - 220_000,
                ended_ms: None,
                meta: json!({
                    "job_id": "job-9a3f",
                    "pid": 48210,
                    "background": true,
                    "elapsed_ms": 14_200,
                    "lines": [
                        "PASS [ 0.012s] trellis::model::serialize_roundtrip",
                        "PASS [ 0.019s] trellis::layout::split_weights_normalize",
                        "PASS [ 0.024s] trellis::dnd::edge_zone_snap"
                    ]
                }),
            },
        },
        // 7: McpAppCard
        Entry {
            id: "tf-mcp".into(),
            seq: Some(8),
            ts_ms: SCENE_NOW_MS - 200_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-mcp".into(),
                name: "app".into(),
                input: json!({ "server": "qartez", "app": "dependency-graph", "root": "rune-ui" }),
                output: Some(json!({
                    "title": "Crate Dependency Inspector",
                    "server": "qartez",
                    "url": "http://127.0.0.1:4190/graph",
                    "status": "ready"
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 200_000,
                ended_ms: Some(SCENE_NOW_MS - 199_100),
                meta: json!({
                    "mcp_app": true,
                    "server": "qartez",
                    "title": "Crate Dependency Inspector",
                    "url": "http://127.0.0.1:4190/graph"
                }),
            },
        },
        // 8: WebArchiveCard
        Entry {
            id: "tf-archive".into(),
            seq: Some(9),
            ts_ms: SCENE_NOW_MS - 180_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-archive".into(),
                name: "archive_page".into(),
                input: json!({ "url": "https://rune.dev/blog/zero-alloc-vlist" }),
                output: Some(json!(archive_json)),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 180_000,
                ended_ms: Some(SCENE_NOW_MS - 177_400),
                meta: json!({}),
            },
        },
        // 9: SharePublishCard
        Entry {
            id: "tf-share".into(),
            seq: Some(10),
            ts_ms: SCENE_NOW_MS - 160_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-share".into(),
                name: "share_publish".into(),
                input: json!({ "title": "Surface 3 Architecture Brief", "visibility": "unlisted" }),
                output: Some(json!("Published https://share.theuth.ai/s/9f2a8c1e (live)")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 160_000,
                ended_ms: Some(SCENE_NOW_MS - 159_300),
                meta: json!({
                    "share_id": "9f2a8c1e",
                    "url": "https://share.theuth.ai/s/9f2a8c1e",
                    "live": true
                }),
            },
        },
        // 10: ViewOpenedCard
        Entry {
            id: "tf-view".into(),
            seq: Some(11),
            ts_ms: SCENE_NOW_MS - 140_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-view".into(),
                name: "show_view".into(),
                input: json!({ "path": "/tasks", "title": "Tasks Board" }),
                output: Some(json!("view opened · Tasks Board · /tasks · tile view:tasks")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 140_000,
                ended_ms: Some(SCENE_NOW_MS - 139_900),
                meta: json!({ "tileId": "view:tasks" }),
            },
        },
        // 11: PtyViewCard
        Entry {
            id: "tf-pty".into(),
            seq: Some(12),
            ts_ms: SCENE_NOW_MS - 120_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-pty".into(),
                name: "show_pty".into(),
                input: json!({ "job": "job-01", "title": "cargo nextest" }),
                output: Some(json!("pty view opened · cargo nextest · tile pty:sess-tools/job-01")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 120_000,
                ended_ms: Some(SCENE_NOW_MS - 119_850),
                meta: json!({
                    "tileId": "pty:sess-tools/job-01",
                    "preview": "$ cargo nextest run -p trellis\n   Compiling trellis v0.3.0\n    Finished `test` profile [unoptimized] in 1.84s"
                }),
            },
        },
        // 12: ReminderCard
        Entry {
            id: "tf-remind".into(),
            seq: Some(13),
            ts_ms: SCENE_NOW_MS - 100_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-remind".into(),
                name: "remind_me_in".into(),
                input: json!({ "seconds": 900, "note": "Check visual regression diff for Surface 3" }),
                output: Some(json!("r42 set · fires at 2025-10-15T16:15:00Z")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 100_000,
                ended_ms: Some(SCENE_NOW_MS - 99_910),
                meta: json!({ "reminder_id": "r42", "fires_at": "2025-10-15T16:15:00Z" }),
            },
        },
        // 13: ScrapeCard
        Entry {
            id: "tf-scrape".into(),
            seq: Some(14),
            ts_ms: SCENE_NOW_MS - 80_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-scrape".into(),
                name: "scrape_url".into(),
                input: json!({ "url": "https://danfessler.com/trellis/spec" }),
                output: Some(json!({
                    "url": "https://danfessler.com/trellis/spec",
                    "title": "Trellis Layout Schema v1",
                    "status": 200,
                    "words": 1840,
                    "excerpt": "A workspace document is a normalized tree of Split, Panel, and Stage nodes with fractional weights summing to 1.0."
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 80_000,
                ended_ms: Some(SCENE_NOW_MS - 78_900),
                meta: json!({}),
            },
        },
        // 14: Expanded PlainTool
        Entry {
            id: "tf-plain".into(),
            seq: Some(15),
            ts_ms: SCENE_NOW_MS - 60_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-tf-plain".into(),
                name: "search_web".into(),
                input: json!({ "query": "wayland fractional scaling logical points", "limit": 3 }),
                output: Some(json!({
                    "results": [
                        { "title": "Fractional Scale Protocol v1", "url": "https://wayland.app/protocols/fractional-scale-v1" },
                        { "title": "DPI-independent coordinates in Rune", "url": "https://rune.dev/docs/dpi" }
                    ]
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 60_000,
                ended_ms: Some(SCENE_NOW_MS - 59_100),
                meta: json!({}),
            },
        },
    ];

    let rows = vec![
        Row::Run {
            key: "run:tf-r1".into(),
            entry_indices: vec![0, 1, 2],
            prompts: Vec::new(),
        },
        Row::Entry { key: "entry:tf-file".into(), entry_idx: 3, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-diff-u".into(), entry_idx: 4, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-diff-s".into(), entry_idx: 5, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-job".into(), entry_idx: 6, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-mcp".into(), entry_idx: 7, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-archive".into(), entry_idx: 8, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-share".into(), entry_idx: 9, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-view".into(), entry_idx: 10, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-pty".into(), entry_idx: 11, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-remind".into(), entry_idx: 12, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-scrape".into(), entry_idx: 13, prompts: Vec::new() },
        Row::Entry { key: "entry:tf-plain".into(), entry_idx: 14, prompts: Vec::new() },
    ];

    let mut expanded_keys = BTreeSet::new();
    for k in [
        "run:tf-r1",
        "entry:tf-file",
        "entry:tf-diff-u",
        "entry:tf-diff-s",
        "entry:tf-job",
        "entry:tf-mcp",
        "entry:tf-archive",
        "entry:tf-share",
        "entry:tf-view",
        "entry:tf-pty",
        "entry:tf-remind",
        "entry:tf-scrape",
        "entry:tf-plain",
        "call-tf-plain",
    ] {
        expanded_keys.insert(k.to_string());
    }

    s.session.slices.insert(
        sid.into(),
        SessionSlice {
            id: sid.into(),
            title: "Tool Cards Family Inspection".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-opus-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            entries,
            rows,
            rows_version: 1,
            prefix_version: 1,
            expanded_keys,
            scroll: TranscriptScrollState {
                pinned_bottom: false,
                active_row: 0,
                ..Default::default()
            },
            ..Default::default()
        },
    );
}

// ---------------------------------------------------------------------------
// 4. Approvals, Groups, Batches, Asks, Forms, Secrets, Todos
// ---------------------------------------------------------------------------

/// Pending `ApprovalCard`, `ApprovalGroupCard` (4 items), `BatchApprovalCard` (3 secrets),
/// pending + answered `AskCard`, `ElementFormCard`, `SecretRequestCard` (secret + unlock),
/// `SecretShowCard`, and `TodoCard` covering all 5 statuses.
pub fn scene_session_approvals_asks(s: &mut State) {
    let sid = "sess-approvals";
    prepare_session_base(s, sid, false);

    // 1. Standalone inline ApprovalCard
    s.session.approvals.insert(
        "appr-single-1".into(),
        PendingApproval {
            id: "appr-single-1".into(),
            session_id: sid.into(),
            call_id: Some("call-rm-cache".into()),
            tool: "run_command".into(),
            summary: "Clear stale build artifacts under target/scenes-cache".into(),
            detail: json!({
                "command": "rm -rf target/scenes-cache",
                "cwd": "/Users/sky/Develop/skymoore/theuth-rune-s3"
            }),
            risk: "high".into(),
            expires_ms: Some(SCENE_NOW_MS + 90_000),
            group_id: None,
        },
    );

    // 2. ApprovalGroupCard (4 grouped approvals sharing group_id)
    for (idx, (id, tool, summary, risk)) in [
        ("appr-grp-1", "write_file", "Write rune-ui/src/panes/scenes.rs", "low"),
        ("appr-grp-2", "write_file", "Write rune-ui/src/session/scenes.rs", "low"),
        ("appr-grp-3", "edit_file", "Update golden manifest baseline hashes", "medium"),
        ("appr-grp-4", "http_request", "POST https://ci.theuth.local/api/snapshots", "high"),
    ]
    .into_iter()
    .enumerate()
    {
        s.session.approvals.insert(
            id.into(),
            PendingApproval {
                id: id.into(),
                session_id: sid.into(),
                call_id: Some(format!("call-grp-{}", idx + 1)),
                tool: tool.into(),
                summary: summary.into(),
                detail: json!({ "step": idx + 1, "tool": tool }),
                risk: risk.into(),
                expires_ms: Some(SCENE_NOW_MS + 120_000),
                group_id: Some("grp-fs-writes".into()),
            },
        );
    }

    // 3. BatchApprovalCard (3 secrets sharing batch_id)
    for (id, name, reason) in [
        ("sec-bat-1", "ANTHROPIC_API_KEY", "Run live eval smoke check"),
        ("sec-bat-2", "OPENAI_API_KEY", "Consult advisor fallback model"),
        ("sec-bat-3", "GITHUB_TOKEN", "Fetch open PR check statuses"),
    ] {
        s.session.secrets.insert(
            id.into(),
            PendingSecret {
                id: id.into(),
                session_id: sid.into(),
                call_id: None,
                name: name.into(),
                reason: reason.into(),
                is_unlock: false,
                batch_id: Some("bat-secrets-1".into()),
                expires_ms: Some(SCENE_NOW_MS + 180_000),
            },
        );
    }

    // 4. Standalone SecretRequestCard + Vault Unlock request
    s.session.secrets.insert(
        "sec-single-1".into(),
        PendingSecret {
            id: "sec-single-1".into(),
            session_id: sid.into(),
            call_id: Some("call-sec-req".into()),
            name: "STRIPE_WEBHOOK_SECRET".into(),
            reason: "Verify local webhook signature fixture in test harness".into(),
            is_unlock: false,
            batch_id: None,
            expires_ms: Some(SCENE_NOW_MS + 150_000),
        },
    );
    s.session.secrets.insert(
        "sec-unlock-1".into(),
        PendingSecret {
            id: "sec-unlock-1".into(),
            session_id: sid.into(),
            call_id: None,
            name: "Local Secrets Vault".into(),
            reason: "Unlock macOS Keychain store for this session".into(),
            is_unlock: true,
            batch_id: None,
            expires_ms: Some(SCENE_NOW_MS + 150_000),
        },
    );

    // 5. Pending AskCard
    let mut draft_answers = BTreeMap::new();
    draft_answers.insert("q1".into(), json!("Split beside focused pane"));
    draft_answers.insert("q2".into(), json!(["Light", "Dark"]));
    s.session.asks.insert(
        "ask-pending-1".into(),
        PendingAsk {
            id: "ask-pending-1".into(),
            session_id: sid.into(),
            call_id: Some("call-ask-live".into()),
            questions: vec![
                json!({
                    "id": "q1",
                    "header": "Placement",
                    "question": "Where should newly opened diff tiles appear by default?",
                    "multiSelect": false,
                    "options": [
                        { "label": "Split beside focused pane", "description": "Keep the active chat visible on the left." },
                        { "label": "Group in right-hand tab strip", "description": "Stack diffs in the MRU tile panel." },
                        { "label": "Float as overlay", "description": "Open in a draggable Trellis float." }
                    ]
                }),
                json!({
                    "id": "q2",
                    "header": "Polarities",
                    "question": "Which themes should be verified in CI?",
                    "multiSelect": true,
                    "options": [
                        { "label": "Light", "description": "Default macOS light tokens" },
                        { "label": "Dark", "description": "Obsidian dark tokens" },
                        { "label": "High Contrast", "description": "Forced-colors outline mode" }
                    ]
                }),
            ],
            draft_answers,
        },
    );

    // 6. Pending ElementFormCard
    let mut form_values = BTreeMap::new();
    form_values.insert("environment".into(), json!("staging"));
    form_values.insert("concurrency".into(), json!(4));
    form_values.insert("capture_goldens".into(), json!(true));
    form_values.insert("notes".into(), json!("Surface 3 baseline capture"));
    s.session.forms.insert(
        "form-deploy-1".into(),
        PendingElementForm {
            id: "form-deploy-1".into(),
            session_id: sid.into(),
            title: "Configure Snapshot Capture Run".into(),
            schema: json!({
                "type": "object",
                "required": ["environment", "concurrency"],
                "properties": {
                    "environment": {
                        "type": "string",
                        "title": "Target Environment",
                        "enum": ["local", "staging", "ci"]
                    },
                    "concurrency": {
                        "type": "integer",
                        "title": "Parallel Workers",
                        "minimum": 1,
                        "maximum": 16
                    },
                    "capture_goldens": {
                        "type": "boolean",
                        "title": "Update golden baselines"
                    },
                    "notes": {
                        "type": "string",
                        "title": "Run Note"
                    }
                }
            }),
            values: form_values,
        },
    );

    let entries = vec![
        // 0: Running tool with inline ApprovalCard attached
        Entry {
            id: "ap-e0".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 120_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-rm-cache".into(),
                name: "run_command".into(),
                input: json!({ "command": "rm -rf target/scenes-cache" }),
                output: None,
                status: ToolStatus::Running,
                started_ms: SCENE_NOW_MS - 120_000,
                ended_ms: None,
                meta: json!({}),
            },
        },
        // 1: Answered AskCard
        Entry {
            id: "ap-e1".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 90_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-ask-done".into(),
                name: "ask_user".into(),
                input: json!({
                    "questions": [{
                        "id": "retention",
                        "header": "Retention",
                        "question": "Keep deterministic scene artifacts after verification?",
                        "options": [
                            { "label": "Yes — archive under target/goldens" },
                            { "label": "No — discard after diff" }
                        ]
                    }]
                }),
                output: Some(json!({
                    "answers": {
                        "retention": "Yes — archive under target/goldens"
                    }
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 90_000,
                ended_ms: Some(SCENE_NOW_MS - 84_000),
                meta: json!({}),
            },
        },
        // 2: SecretShowCard
        Entry {
            id: "ap-e2".into(),
            seq: Some(3),
            ts_ms: SCENE_NOW_MS - 60_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-secret-show".into(),
                name: "secret_show".into(),
                input: json!({ "name": "THEUTH_SIGNING_KEY" }),
                output: Some(json!({
                    "name": "THEUTH_SIGNING_KEY",
                    "masked": "th_live_••••••••••••9c4f",
                    "value": "th_live_demo_fixture_only_9c4f",
                    "expires_in_secs": 300
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 60_000,
                ended_ms: Some(SCENE_NOW_MS - 59_750),
                meta: json!({ "masked": true }),
            },
        },
        // 3: TodoCard tool entry (mirrors slice.todos for both render paths)
        Entry {
            id: "ap-e3".into(),
            seq: Some(4),
            ts_ms: SCENE_NOW_MS - 30_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-todo-write".into(),
                name: "todo_write".into(),
                input: json!({
                    "todos": [
                        { "id": "t1", "content": "Verify ApprovalGroupCard risk badges", "status": "completed", "priority": "high" },
                        { "id": "t2", "content": "Wire BatchApprovalCard allow-all action", "status": "in_progress", "priority": "high" },
                        { "id": "t3", "content": "Confirm ElementFormCard validation errors", "status": "pending", "priority": "medium" },
                        { "id": "t4", "content": "Await keychain biometric unlock response", "status": "blocked", "priority": "high" },
                        { "id": "t5", "content": "Drop legacy v1 confirmation modal", "status": "cancelled", "priority": "low" }
                    ]
                }),
                output: Some(json!("Updated 5 todos")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 30_000,
                ended_ms: Some(SCENE_NOW_MS - 29_900),
                meta: json!({}),
            },
        },
    ];

    let rows = vec![
        Row::Entry {
            key: "entry:ap-e0".into(),
            entry_idx: 0,
            prompts: vec![PromptRef {
                kind: PromptKind::Approval,
                id: "appr-single-1".into(),
                call_id: Some("call-rm-cache".into()),
            }],
        },
        Row::Group {
            key: "group:grp-fs-writes".into(),
            group_id: "grp-fs-writes".into(),
        },
        Row::Batch {
            key: "batch:bat-secrets-1".into(),
            batch_id: "bat-secrets-1".into(),
        },
        Row::Prompt {
            key: "prompt:ask-pending-1".into(),
            prompt: PromptRef {
                kind: PromptKind::Ask,
                id: "ask-pending-1".into(),
                call_id: Some("call-ask-live".into()),
            },
            from: None,
        },
        Row::Entry {
            key: "entry:ap-e1".into(),
            entry_idx: 1,
            prompts: Vec::new(),
        },
        Row::Form {
            key: "form:form-deploy-1".into(),
            form_id: "form-deploy-1".into(),
            from: Some("Release Bot".into()),
        },
        Row::Prompt {
            key: "prompt:sec-single-1".into(),
            prompt: PromptRef {
                kind: PromptKind::Secret,
                id: "sec-single-1".into(),
                call_id: Some("call-sec-req".into()),
            },
            from: None,
        },
        Row::Prompt {
            key: "prompt:sec-unlock-1".into(),
            prompt: PromptRef {
                kind: PromptKind::Unlock,
                id: "sec-unlock-1".into(),
                call_id: None,
            },
            from: None,
        },
        Row::Entry {
            key: "entry:ap-e2".into(),
            entry_idx: 2,
            prompts: Vec::new(),
        },
        Row::Entry {
            key: "entry:ap-e3".into(),
            entry_idx: 3,
            prompts: Vec::new(),
        },
    ];

    s.session.slices.insert(
        sid.into(),
        SessionSlice {
            id: sid.into(),
            title: "Approvals, Asks, Forms & Secrets".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-opus-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            running: true,
            activity: SessionActivity::WaitingApproval,
            status_text: Some("Waiting for approval…".into()),
            entries,
            rows,
            rows_version: 1,
            prefix_version: 1,
            todos: vec![
                TodoItem {
                    id: "t1".into(),
                    content: "Verify ApprovalGroupCard risk badges".into(),
                    status: "completed".into(),
                    priority: Some("high".into()),
                },
                TodoItem {
                    id: "t2".into(),
                    content: "Wire BatchApprovalCard allow-all action".into(),
                    status: "in_progress".into(),
                    priority: Some("high".into()),
                },
                TodoItem {
                    id: "t3".into(),
                    content: "Confirm ElementFormCard validation errors".into(),
                    status: "pending".into(),
                    priority: Some("medium".into()),
                },
                TodoItem {
                    id: "t4".into(),
                    content: "Await keychain biometric unlock response".into(),
                    status: "blocked".into(),
                    priority: Some("high".into()),
                },
                TodoItem {
                    id: "t5".into(),
                    content: "Drop legacy v1 confirmation modal".into(),
                    status: "cancelled".into(),
                    priority: Some("low".into()),
                },
            ],
            scroll: TranscriptScrollState {
                pinned_bottom: false,
                active_row: 0,
                ..Default::default()
            },
            ..Default::default()
        },
    );
}

// ---------------------------------------------------------------------------
// 5. Surface Core (`json-render` catalog + OpenUI + WidgetRenderer)
// ---------------------------------------------------------------------------

/// `json-render` core catalog kitchen sink + `OpenUIFence` + `WidgetRenderer`.
pub fn scene_session_surface_core(s: &mut State) {
    let sid = "sess-surface-core";
    prepare_session_base(s, sid, false);

    // Spec 1: Layout, Typography, Data, Status, Progress, Bars, Gauge, Sparkline, Deck controls
    let spec_core_1 = json!({
        "root": "root",
        "elements": {
            "root": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "md" },
                "children": ["hero", "metrics", "statusGrid", "dataCard", "deckCard"]
            },
            "hero": {
                "type": "Card",
                "props": {
                    "title": "Surface 3 Core Catalog",
                    "description": "Strict catalog v0 schema covering layout, typography, status, and metrics."
                },
                "children": ["heroStack"]
            },
            "heroStack": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "sm" },
                "children": ["h1", "lead", "badgeRow", "sep", "alert", "callout"]
            },
            "h1": { "type": "Heading", "props": { "text": "Release Readiness", "level": 2 } },
            "lead": {
                "type": "Text",
                "props": {
                    "text": "Every component validates against strict catalog props with zero unknown fields.",
                    "variant": "lead"
                }
            },
            "badgeRow": {
                "type": "Stack",
                "props": { "direction": "horizontal", "gap": "sm" },
                "children": ["b1", "b2", "b3", "b4", "tags"]
            },
            "b1": { "type": "Badge", "props": { "text": "Surface 3", "variant": "default" } },
            "b2": { "type": "Badge", "props": { "text": "62 Components", "variant": "success" } },
            "b3": { "type": "Badge", "props": { "text": "Zero Overflow", "variant": "secondary" } },
            "b4": { "type": "Badge", "props": { "text": "Strict Schema", "variant": "warning" } },
            "tags": {
                "type": "Tags",
                "props": {
                    "items": [
                        { "text": "trellis", "variant": "secondary" },
                        { "text": "vlist", "variant": "default" },
                        { "text": "status", "variant": "success" }
                    ]
                }
            },
            "sep": { "type": "Separator", "props": {} },
            "alert": {
                "type": "Alert",
                "props": {
                    "title": "Deterministic Fixture",
                    "message": "Timestamps and counters are pinned so visual snapshots stay stable across runs.",
                    "type": "info"
                }
            },
            "callout": {
                "type": "Callout",
                "props": {
                    "title": "Schema Note",
                    "text": "Only the five slot containers (Card, Stack, Grid, Tabs, Accordion) accept children.",
                    "variant": "tip"
                }
            },
            "metrics": {
                "type": "MetricGrid",
                "props": {
                    "items": [
                        { "label": "Frame Time", "value": "4.2 ms", "trend": "down", "delta": "-18%", "spark": [7.1, 6.4, 5.8, 5.1, 4.6, 4.2] },
                        { "label": "Catalog Coverage", "value": "62 / 62", "trend": "up", "delta": "100%" },
                        { "label": "Overflow Violations", "value": "0", "trend": "flat", "delta": "0 px" }
                    ]
                }
            },
            "statusGrid": {
                "type": "Grid",
                "props": { "columns": 3 },
                "children": ["metricSingle", "progressCard", "gaugeCard"]
            },
            "metricSingle": {
                "type": "Metric",
                "props": { "label": "Cache Hit Rate", "value": "83.1%", "trend": "up", "delta": "+4.2%" }
            },
            "progressCard": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "sm" },
                "children": ["prog", "spark"]
            },
            "prog": { "type": "Progress", "props": { "value": 84, "max": 100, "label": "Port Completion" } },
            "spark": { "type": "Sparkline", "props": { "values": [12, 19, 15, 28, 34, 31, 44, 49], "label": "Events / min" } },
            "gaugeCard": {
                "type": "Gauge",
                "props": { "value": 78, "min": 0, "max": 100, "label": "Memory Headroom" }
            },
            "dataCard": {
                "type": "Card",
                "props": { "title": "Structured Data" },
                "children": ["dataStack"]
            },
            "dataStack": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "md" },
                "children": ["bars", "kv", "tbl"]
            },
            "bars": {
                "type": "Bars",
                "props": {
                    "max": 100,
                    "items": [
                        { "label": "Trellis Core", "value": 96 },
                        { "label": "Session Cards", "value": 92 },
                        { "label": "Status & Streams", "value": 88 }
                    ]
                }
            },
            "kv": {
                "type": "KeyValueList",
                "props": {
                    "items": [
                        { "key": "Viewport", "value": "1200 × 800 logical pt" },
                        { "key": "Renderer", "value": "Rune native canvas + SVG" },
                        { "key": "Timestamp", "value": "2025-10-15T16:00:00Z" }
                    ]
                }
            },
            "tbl": {
                "type": "Table",
                "props": {
                    "columns": ["Surface", "Lanes", "Scenes", "Status"],
                    "rows": [
                        ["Surface 1", "7", "5", "Done"],
                        ["Surface 2", "10", "8", "Done"],
                        ["Surface 3", "24", "18", "Porting"]
                    ]
                }
            },
            "deckCard": {
                "type": "Card",
                "props": { "title": "Deck Interactive Controls" },
                "children": ["deckStack"]
            },
            "deckStack": {
                "type": "Stack",
                "props": { "direction": "horizontal", "gap": "sm" },
                "children": ["actPrimary", "actDanger", "streamCtl", "resBanner"]
            },
            "actPrimary": {
                "type": "ActionButton",
                "props": { "label": "Run Verification", "action": "verify_all", "tone": "primary" }
            },
            "actDanger": {
                "type": "ActionButton",
                "props": { "label": "Reset Cache", "action": "reset_cache", "tone": "danger", "confirm": "Clear local cache?" }
            },
            "streamCtl": {
                "type": "StreamControls",
                "props": { "title": "Live Poll", "show_run_once": true }
            },
            "resBanner": {
                "type": "ResultBanner",
                "props": { "title": "Last Run", "empty_text": "No pending action results" }
            }
        }
    });

    // Spec 2: Tabs, Accordion, Steps, Checklist, Timeline, Code, Diff, Excerpt, Tree, Glossary, Quote, LinkList, Person, FileList, Calendar
    let spec_core_2 = json!({
        "root": "root2",
        "elements": {
            "root2": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "md" },
                "children": ["tabs", "acc", "twoCol", "codeDiff", "metaRow"]
            },
            "tabs": {
                "type": "Tabs",
                "props": { "labels": ["Steps & Checklist", "Timeline & Tree"] },
                "children": ["tab1", "tab2"]
            },
            "tab1": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "sm" },
                "children": ["steps", "check"]
            },
            "steps": {
                "type": "Steps",
                "props": {
                    "items": [
                        { "title": "Parse fence", "detail": "Decode strict catalog JSON into element map" },
                        { "title": "Validate tree", "detail": "Check container slots and ref grammar" },
                        { "title": "Paint Rune tree", "detail": "Emit themed El nodes with keyed identity" }
                    ]
                }
            },
            "check": {
                "type": "Checklist",
                "props": {
                    "items": [
                        { "text": "Zero panics on malformed payloads", "done": true },
                        { "text": "Keyboard focus rings on Tabs & Accordion", "done": true },
                        { "text": "Export diagram SVG from frame toolbar", "done": false }
                    ]
                }
            },
            "tab2": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "sm" },
                "children": ["tl", "tree"]
            },
            "tl": {
                "type": "Timeline",
                "props": {
                    "title": "Milestones",
                    "scale": "list",
                    "items": [
                        { "when": "15:10", "title": "Trellis model frozen", "state": "done" },
                        { "when": "15:35", "title": "Session cards wired", "state": "active", "detail": "28 entry kinds" },
                        { "when": "16:00", "title": "Scene snapshots captured", "state": "pending" }
                    ]
                }
            },
            "tree": {
                "type": "Tree",
                "props": {
                    "title": "Module Tree",
                    "layout": "list",
                    "items": [
                        { "label": "rune-ui/src", "depth": 0, "state": "default" },
                        { "label": "panes/", "depth": 1, "detail": "Trellis adapter", "state": "done" },
                        { "label": "session/", "depth": 1, "detail": "Transcript & cards", "state": "active" },
                        { "label": "status/", "depth": 1, "detail": "Bar, tray & streams", "state": "done" }
                    ]
                }
            },
            "acc": {
                "type": "Accordion",
                "props": { "titles": ["Glossary", "Design Quote"] },
                "children": ["gloss", "quote"]
            },
            "gloss": {
                "type": "Glossary",
                "props": {
                    "items": [
                        { "term": "Folded Horizon", "text": "Expandable composer tray hosting active tools, subagents, docs, and links." },
                        { "term": "Plucked Cord", "text": "60-bucket status bar sparkline that snaps on activity transitions." }
                    ]
                }
            },
            "quote": {
                "type": "Quote",
                "props": {
                    "text": "The port should look indistinguishable from the desktop Tauri client down to single-pixel gutters.",
                    "source": "Surface 3 Contract"
                }
            },
            "twoCol": {
                "type": "Grid",
                "props": { "columns": 2 },
                "children": ["excerpt", "cal"]
            },
            "excerpt": {
                "type": "Excerpt",
                "props": {
                    "path": "rune-ui/src/session/rows.rs",
                    "start": 12,
                    "lang": "rust",
                    "symbol": "Row",
                    "caption": "Frozen virtualized row enum",
                    "mark": [[12, 14]],
                    "text": "pub enum Row {\n    Entry { key: String, entry_idx: usize, prompts: Vec<PromptRef> },\n    Run { key: String, entry_indices: Vec<usize>, prompts: Vec<PromptRef> },\n}"
                }
            },
            "cal": {
                "type": "Calendar",
                "props": {
                    "title": "October 2025",
                    "days": [
                        { "day": "13", "label": "S1", "state": "done" },
                        { "day": "14", "label": "S2", "state": "done" },
                        { "day": "15", "label": "S3", "state": "active" },
                        { "day": "16", "label": "QA", "state": "pending" }
                    ]
                }
            },
            "codeDiff": {
                "type": "Grid",
                "props": { "columns": 2 },
                "children": ["codeBlock", "diffBlock"]
            },
            "codeBlock": {
                "type": "Code",
                "props": {
                    "title": "scene.rs",
                    "lang": "rust",
                    "text": "s.status.bar_hidden = false;\ns.route = Route::Session(\"sess-01\".into());"
                }
            },
            "diffBlock": {
                "type": "Diff",
                "props": {
                    "from": "before.rs",
                    "to": "after.rs",
                    "before": "let bar_hidden = true;",
                    "after": "let bar_hidden = false;"
                }
            },
            "metaRow": {
                "type": "Grid",
                "props": { "columns": 3 },
                "children": ["person", "files", "links"]
            },
            "person": {
                "type": "Person",
                "props": { "name": "Avery Chen", "role": "UI Systems Lead", "contact": "avery@theuth.dev" }
            },
            "files": {
                "type": "FileList",
                "props": {
                    "items": [
                        { "path": "rune-ui/src/panes/scenes.rs", "kind": "rust", "size": "14 KB" },
                        { "path": "rune-ui/src/session/scenes.rs", "kind": "rust", "size": "42 KB" },
                        { "path": "rune-ui/src/status/scenes.rs", "kind": "rust", "size": "12 KB" }
                    ]
                }
            },
            "links": {
                "type": "LinkList",
                "props": {
                    "items": [
                        { "title": "Trellis Architecture", "url": "https://danfessler.com/trellis", "note": "v0.3.0 spec" },
                        { "title": "Rune Framework", "url": "https://rune.dev/docs", "note": "Native UI primitives" }
                    ]
                }
            }
        }
    });

    let openui_body = concat!(
        "root = Card([\n",
        "  CardHeader(\"OpenUI Live Summary\", \"In-process native Rune renderer\"),\n",
        "  TextContent(\"Declarative OpenUI block rendered in-process without a webview.\"),\n",
        "  TagBlock([Tag(\"Streaming Ready\", \"success\"), Tag(\"Zero WebView\", \"info\")])\n",
        "])"
    );

    let widget_body = serde_json::to_string_pretty(&json!({
        "name": "Engine RPC Latency",
        "family": "medium",
        "layout": {
            "type": "Stack",
            "dir": "v",
            "align": "leading",
            "gap": 8,
            "children": [
                {
                    "type": "Stack",
                    "dir": "h",
                    "align": "center",
                    "gap": 8,
                    "children": [
                        { "type": "Text", "text": "Engine RPC Latency", "style": "headline" },
                        { "type": "Spacer" },
                        { "type": "Text", "text": "healthy", "style": "caption", "tone": "success" }
                    ]
                },
                {
                    "type": "Stack",
                    "dir": "h",
                    "gap": 18,
                    "children": [
                        { "type": "Metric", "label": "p50", "value": "3.1 ms", "delta": "-0.4 ms", "trend": "down" },
                        { "type": "Metric", "label": "p99", "value": "11.4 ms", "delta": "-1.2 ms", "trend": "down" }
                    ]
                },
                {
                    "type": "Sparkline",
                    "values": [4.2, 3.8, 3.5, 3.9, 3.2, 3.1, 2.9, 3.1]
                }
            ]
        },
        "data": {}
    }))
    .unwrap_or_default();

    let entries = vec![
        Entry {
            id: "sc-e1".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 120_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: fence("json-render", &serde_json::to_string_pretty(&spec_core_1).unwrap_or_default()),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: None,
                stamp: Some("15:58".into()),
            },
        },
        Entry {
            id: "sc-e2".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 60_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: fence("json-render", &serde_json::to_string_pretty(&spec_core_2).unwrap_or_default()),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: None,
                stamp: Some("15:59".into()),
            },
        },
        Entry {
            id: "sc-e3".into(),
            seq: Some(3),
            ts_ms: SCENE_NOW_MS - 20_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: format!(
                    "{}\n\n{}",
                    fence("openui", openui_body),
                    fence("widget", &widget_body)
                ),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: None,
                stamp: Some("16:00".into()),
            },
        },
    ];

    let rows = entry_rows(&entries);
    s.session.slices.insert(
        sid.into(),
        SessionSlice {
            id: sid.into(),
            title: "Surface Core Catalog & Widgets".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-opus-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            entries,
            rows,
            rows_version: 1,
            prefix_version: 1,
            scroll: TranscriptScrollState {
                pinned_bottom: false,
                active_row: 0,
                ..Default::default()
            },
            ..Default::default()
        },
    );
}

// ---------------------------------------------------------------------------
// 6. Surface Diagrams (all 11 charts/flow/matrix + all 14 graph/sequence/process/schedule)
// ---------------------------------------------------------------------------

/// Every `json-render` chart and diagram component (25 kinds total) in catalog-strict specs.
pub fn scene_session_surface_diagrams(s: &mut State) {
    let sid = "sess-surface-diagrams";
    prepare_session_base(s, sid, false);

    // Group A (6 charts): BarChart, LineChart, ScatterChart, RadarChart, Waterfall, Funnel
    let spec_charts = json!({
        "root": "charts",
        "elements": {
            "charts": {
                "type": "Grid",
                "props": { "columns": 2 },
                "children": ["bar", "line", "scatter", "radar", "waterfall", "funnel"]
            },
            "bar": {
                "type": "BarChart",
                "props": {
                    "title": "Tokens by Surface",
                    "variant": "grouped",
                    "unit": "k",
                    "labels": ["S1", "S2", "S3"],
                    "series": [
                        { "name": "Input", "values": [24, 38, 62], "state": "active" },
                        { "name": "Cached", "values": [18, 31, 51], "state": "done" }
                    ]
                }
            },
            "line": {
                "type": "LineChart",
                "props": {
                    "title": "Render Frame Time",
                    "variant": "area",
                    "unit": "ms",
                    "labels": ["100", "500", "1k", "5k", "10k"],
                    "series": [
                        { "name": "Rune", "values": [1.8, 2.4, 3.1, 4.0, 4.4], "state": "active" },
                        { "name": "WebView", "values": [4.2, 6.8, 9.5, 16.2, 24.8], "state": "muted" }
                    ]
                }
            },
            "scatter": {
                "type": "ScatterChart",
                "props": {
                    "title": "Card Cost vs Height",
                    "variant": "bubble",
                    "xLabel": "Height (px)",
                    "yLabel": "Draw (ms)",
                    "groups": [
                        { "id": "text", "label": "Text" },
                        { "id": "svg", "label": "SVG" }
                    ],
                    "points": [
                        { "x": 80, "y": 0.3, "size": 6, "label": "User", "group": "text" },
                        { "x": 220, "y": 0.9, "size": 9, "label": "Tool", "group": "text" },
                        { "x": 340, "y": 1.6, "size": 12, "label": "Graph", "group": "svg", "state": "active" },
                        { "x": 420, "y": 2.1, "size": 14, "label": "Model3D", "group": "svg" }
                    ]
                }
            },
            "radar": {
                "type": "RadarChart",
                "props": {
                    "title": "Subsystem Parity",
                    "variant": "radar",
                    "max": 100,
                    "axes": ["Layout", "DND", "Cards", "Charts", "Streams", "A11y"],
                    "series": [
                        { "name": "Rune S3", "values": [98, 95, 96, 94, 97, 92], "state": "active" },
                        { "name": "Baseline", "values": [100, 100, 100, 100, 100, 95], "state": "muted" }
                    ]
                }
            },
            "waterfall": {
                "type": "Waterfall",
                "props": {
                    "title": "Prompt Token Budget",
                    "unit": "k",
                    "steps": [
                        { "label": "System", "value": 14, "kind": "delta" },
                        { "label": "History", "value": 48, "kind": "delta" },
                        { "label": "Compaction", "value": -32, "kind": "delta", "state": "done" },
                        { "label": "Tools", "value": 12, "kind": "delta" },
                        { "label": "Active", "value": 42, "kind": "total", "state": "active" }
                    ]
                }
            },
            "funnel": {
                "type": "Funnel",
                "props": {
                    "title": "Snapshot Pipeline",
                    "variant": "funnel",
                    "stages": [
                        { "label": "Registered Scenes", "value": 31, "state": "default" },
                        { "label": "Rendered 1200×800", "value": 31, "state": "active" },
                        { "label": "Zero Overflow", "value": 31, "state": "done" },
                        { "label": "Golden Approved", "value": 29, "note": "2 dark updates" }
                    ]
                }
            }
        }
    });

    // Group B (5 flow & matrix): Heatmap, Sankey, Treemap, Venn, Quadrant
    let spec_flow = json!({
        "root": "flow",
        "elements": {
            "flow": {
                "type": "Grid",
                "props": { "columns": 2 },
                "children": ["heatmap", "sankey", "treemap", "venn", "quadrant"]
            },
            "heatmap": {
                "type": "Heatmap",
                "props": {
                    "title": "Activity by Hour",
                    "palette": "sequential",
                    "max": 10,
                    "rows": ["Mon", "Tue", "Wed"],
                    "cols": ["09h", "12h", "15h", "18h"],
                    "cells": [
                        [2, 7, 9, 4],
                        [3, 8, 6, 5],
                        [1, 6, 10, 7]
                    ]
                }
            },
            "sankey": {
                "type": "Sankey",
                "props": {
                    "title": "Event Fan-Out",
                    "unit": "ev",
                    "nodes": [
                        { "id": "rpc", "label": "RPC Stream", "stage": 0 },
                        { "id": "sess", "label": "Session", "stage": 1, "state": "active" },
                        { "id": "stat", "label": "Status", "stage": 1 },
                        { "id": "pane", "label": "Panes", "stage": 1 },
                        { "id": "ui", "label": "Rune Frame", "stage": 2, "state": "done" }
                    ],
                    "flows": [
                        { "from": "rpc", "to": "sess", "value": 64 },
                        { "from": "rpc", "to": "stat", "value": 22 },
                        { "from": "rpc", "to": "pane", "value": 14 },
                        { "from": "sess", "to": "ui", "value": 64 },
                        { "from": "stat", "to": "ui", "value": 22 },
                        { "from": "pane", "to": "ui", "value": 14 }
                    ]
                }
            },
            "treemap": {
                "type": "Treemap",
                "props": {
                    "title": "LOC by Subsystem",
                    "items": [
                        { "label": "trellis", "value": 4200, "group": "panes", "state": "active" },
                        { "label": "panes adapter", "value": 3100, "group": "panes" },
                        { "label": "surface charts", "value": 3800, "group": "session", "state": "done" },
                        { "label": "tool cards", "value": 2900, "group": "session" },
                        { "label": "status & streams", "value": 2100, "group": "status" }
                    ]
                }
            },
            "venn": {
                "type": "Venn",
                "props": {
                    "title": "Surface Shared Seams",
                    "sets": [
                        { "id": "a", "label": "Panes", "size": 30 },
                        { "id": "b", "label": "Session", "size": 45 },
                        { "id": "c", "label": "Status", "size": 25 }
                    ],
                    "overlaps": [
                        { "sets": ["a", "b"], "label": "pane_leaf" },
                        { "sets": ["b", "c"], "label": "streams" },
                        { "sets": ["a", "b", "c"], "label": "State" }
                    ]
                }
            },
            "quadrant": {
                "type": "Quadrant",
                "props": {
                    "title": "Component Effort vs Impact",
                    "xLabel": "Implementation Effort",
                    "yLabel": "Visual Impact",
                    "quadrants": ["Quick Wins", "Core Pillars", "Low Priority", "Deep Work"],
                    "items": [
                        { "label": "StatusBar", "x": 0.25, "y": 0.85, "state": "done" },
                        { "label": "Trellis DND", "x": 0.82, "y": 0.92, "state": "active" },
                        { "label": "Diagrams", "x": 0.74, "y": 0.78 },
                        { "label": "Badge", "x": 0.15, "y": 0.35 }
                    ]
                }
            }
        }
    });

    // Group C (7 graphs & architecture): Graph, Sequence, StateMachine, Entities, GraphDelta, Loop, Layers
    let spec_graphs = json!({
        "root": "graphs",
        "elements": {
            "graphs": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "md" },
                "children": ["row1", "row2", "row3"]
            },
            "row1": {
                "type": "Grid",
                "props": { "columns": 2 },
                "children": ["graph", "seq"]
            },
            "graph": {
                "type": "Graph",
                "props": {
                    "title": "Decoupled Crate Graph",
                    "direction": "LR",
                    "groups": [{ "id": "app", "label": "theuth-rune", "kind": "boundary" }],
                    "nodes": [
                        { "id": "tr", "label": "trellis", "kind": "rounded", "icon": "package", "state": "done" },
                        { "id": "pn", "label": "panes", "kind": "box", "group": "app", "state": "active" },
                        { "id": "ss", "label": "session", "kind": "box", "group": "app" },
                        { "id": "st", "label": "status", "kind": "box", "group": "app" }
                    ],
                    "edges": [
                        { "from": "pn", "to": "tr", "label": "uses" },
                        { "from": "pn", "to": "ss", "label": "renders" },
                        { "from": "ss", "to": "st", "label": "tray" }
                    ]
                }
            },
            "seq": {
                "type": "Sequence",
                "props": {
                    "title": "Approval Round-Trip",
                    "actors": [
                        { "id": "eng", "label": "Engine" },
                        { "id": "ui", "label": "Rune UI" },
                        { "id": "usr", "label": "User" }
                    ],
                    "steps": [
                        { "from": "eng", "to": "ui", "label": "approval_requested", "style": "async" },
                        { "from": "ui", "to": "usr", "label": "Render ApprovalCard", "style": "call", "state": "active" },
                        { "from": "usr", "to": "ui", "label": "Click Allow", "style": "return" },
                        { "from": "ui", "to": "eng", "label": "approve_tool(id)", "style": "call", "state": "done" }
                    ]
                }
            },
            "row2": {
                "type": "Grid",
                "props": { "columns": 2 },
                "children": ["sm", "ent"]
            },
            "sm": {
                "type": "StateMachine",
                "props": {
                    "title": "Turn Lifecycle",
                    "direction": "LR",
                    "states": [
                        { "id": "idle", "label": "Idle", "kind": "initial" },
                        { "id": "stream", "label": "Streaming", "kind": "state", "state": "active" },
                        { "id": "wait", "label": "Waiting", "kind": "choice" },
                        { "id": "done", "label": "Done", "kind": "final", "state": "done" }
                    ],
                    "transitions": [
                        { "from": "idle", "to": "stream", "label": "send" },
                        { "from": "stream", "to": "wait", "label": "approval" },
                        { "from": "wait", "to": "stream", "label": "allow" },
                        { "from": "stream", "to": "done", "label": "finish" }
                    ]
                }
            },
            "ent": {
                "type": "Entities",
                "props": {
                    "title": "Transcript Entities",
                    "detail": "schema",
                    "entities": [
                        {
                            "id": "slice",
                            "label": "SessionSlice",
                            "kind": "table",
                            "fields": [
                                { "name": "id", "type": "String", "key": "pk" },
                                { "name": "rows_version", "type": "u64" }
                            ]
                        },
                        {
                            "id": "entry",
                            "label": "Entry",
                            "kind": "table",
                            "fields": [
                                { "name": "id", "type": "String", "key": "pk" },
                                { "name": "slice_id", "type": "String", "key": "fk" },
                                { "name": "seq", "type": "i64", "nullable": true }
                            ]
                        }
                    ],
                    "relations": [
                        { "from": "slice", "to": "entry", "kind": "one-many", "label": "entries" }
                    ]
                }
            },
            "row3": {
                "type": "Grid",
                "props": { "columns": 3 },
                "children": ["delta", "loop", "layers"]
            },
            "delta": {
                "type": "GraphDelta",
                "props": {
                    "title": "Pane Split Delta",
                    "direction": "LR",
                    "before": {
                        "nodes": [{ "id": "p1", "label": "Chat 1" }],
                        "edges": []
                    },
                    "after": {
                        "nodes": [
                            { "id": "p1", "label": "Chat 1" },
                            { "id": "p2", "label": "File Tile", "state": "active" }
                        ],
                        "edges": [{ "from": "p1", "to": "p2", "label": "split" }]
                    }
                }
            },
            "loop": {
                "type": "Loop",
                "props": {
                    "title": "Feedback Loop",
                    "hub": "Rune",
                    "steps": [
                        { "label": "Event", "state": "default" },
                        { "label": "Reduce", "state": "active" },
                        { "label": "View", "state": "done" },
                        { "label": "Paint", "state": "default" }
                    ]
                }
            },
            "layers": {
                "type": "Layers",
                "props": {
                    "title": "UI Stack",
                    "direction": "top-down",
                    "layers": [
                        { "label": "Chrome & StatusBar", "items": ["Titlebar", "22px Bar"] },
                        { "label": "Trellis Panes", "items": ["Split", "Tabs", "Float"], "state": "active" },
                        { "label": "Session & Cards", "items": ["vlist", "Catalog", "Cells"] }
                    ]
                }
            }
        }
    });

    // Group D (7 schedules & process): Gantt, Kanban, Swimlane, Journey, Fishbone, Tree(nodes), Timeline(time)
    let spec_process = json!({
        "root": "proc",
        "elements": {
            "proc": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "md" },
                "children": ["gantt", "kanban", "rowProc", "rowTime"]
            },
            "gantt": {
                "type": "Gantt",
                "props": {
                    "title": "Surface 3 Schedule",
                    "today": "2025-10-15",
                    "tasks": [
                        { "id": "t1", "label": "Trellis Core", "start": "2025-10-10", "end": "2025-10-13", "group": "Part A", "progress": 1.0, "state": "done" },
                        { "id": "t2", "label": "Session Cards", "start": "2025-10-12", "end": "2025-10-16", "group": "Part B", "progress": 0.85, "depends": ["t1"], "state": "active" },
                        { "id": "t3", "label": "Status & Scenes", "start": "2025-10-14", "end": "2025-10-17", "group": "Part C", "progress": 0.65, "depends": ["t2"] }
                    ]
                }
            },
            "kanban": {
                "type": "Kanban",
                "props": {
                    "title": "Lane Board",
                    "columns": [
                        {
                            "title": "Done",
                            "cards": [
                                { "title": "trellis-model", "tag": "Part A", "state": "done" },
                                { "title": "status-bar", "tag": "Part C", "state": "done" }
                            ]
                        },
                        {
                            "title": "In Review",
                            "limit": 3,
                            "cards": [
                                { "title": "s3-scenes", "detail": "18 fixtures", "tag": "QA", "state": "default" }
                            ]
                        },
                        {
                            "title": "Blocked",
                            "cards": [
                                { "title": "Golden diff", "detail": "Awaiting merge", "tag": "CI", "state": "blocked" }
                            ]
                        }
                    ]
                }
            },
            "rowProc": {
                "type": "Grid",
                "props": { "columns": 2 },
                "children": ["swim", "fish"]
            },
            "swim": {
                "type": "Swimlane",
                "props": {
                    "title": "Tile Open Flow",
                    "direction": "LR",
                    "lanes": [
                        { "id": "ag", "label": "Agent" },
                        { "id": "ad", "label": "Adapter" }
                    ],
                    "steps": [
                        { "id": "s1", "lane": "ag", "label": "show_file", "kind": "start" },
                        { "id": "s2", "lane": "ad", "label": "open_tile", "kind": "step", "state": "active" },
                        { "id": "s3", "lane": "ad", "label": "focus", "kind": "end", "state": "done" }
                    ],
                    "edges": [
                        { "from": "s1", "to": "s2" },
                        { "from": "s2", "to": "s3" }
                    ]
                }
            },
            "fish": {
                "type": "Fishbone",
                "props": {
                    "title": "Overflow Root Causes",
                    "effect": "Horizontal Overflow",
                    "causes": [
                        { "category": "Text", "items": ["Unwrapped URLs", "Fixed-width code"] },
                        { "category": "Layout", "items": ["Missing min_w(0)", "Rigid column count"] }
                    ]
                }
            },
            "rowTime": {
                "type": "Grid",
                "props": { "columns": 3 },
                "children": ["journey", "nodeTree", "timeLine"]
            },
            "journey": {
                "type": "Journey",
                "props": {
                    "title": "Review Flow",
                    "stages": ["Open", "Inspect", "Approve"],
                    "rows": [
                        { "label": "Action", "cells": ["Click diff", "Scan hunks", "Press Enter"] }
                    ],
                    "mood": [3, 4, 5],
                    "pains": [{ "stage": 1, "text": "Wide lines clip if not wrapped" }]
                }
            },
            "nodeTree": {
                "type": "Tree",
                "props": {
                    "title": "Layout Tree",
                    "layout": "nodes",
                    "items": [
                        { "id": "r", "label": "Split X", "depth": 0, "state": "active" },
                        { "id": "l", "label": "Chat", "depth": 1, "state": "done" },
                        { "id": "rt", "label": "Tabs", "depth": 1, "state": "default" }
                    ]
                }
            },
            "timeLine": {
                "type": "Timeline",
                "props": {
                    "title": "Build Windows",
                    "scale": "time",
                    "items": [
                        { "when": "2025-10-15T15:00Z", "until": "2025-10-15T15:25Z", "title": "Core Lanes", "state": "done" },
                        { "when": "2025-10-15T15:25Z", "until": "2025-10-15T16:00Z", "title": "Scenes", "state": "active" }
                    ]
                }
            }
        }
    });

    let entries = vec![
        Entry {
            id: "sd-e1".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 180_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: fence("json-render", &serde_json::to_string_pretty(&spec_charts).unwrap_or_default()),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: None,
                stamp: Some("15:57".into()),
            },
        },
        Entry {
            id: "sd-e2".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 120_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: fence("json-render", &serde_json::to_string_pretty(&spec_flow).unwrap_or_default()),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: None,
                stamp: Some("15:58".into()),
            },
        },
        Entry {
            id: "sd-e3".into(),
            seq: Some(3),
            ts_ms: SCENE_NOW_MS - 60_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: fence("json-render", &serde_json::to_string_pretty(&spec_graphs).unwrap_or_default()),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: None,
                stamp: Some("15:59".into()),
            },
        },
        Entry {
            id: "sd-e4".into(),
            seq: Some(4),
            ts_ms: SCENE_NOW_MS - 10_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: fence("json-render", &serde_json::to_string_pretty(&spec_process).unwrap_or_default()),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: None,
                stamp: Some("16:00".into()),
            },
        },
    ];

    let rows = entry_rows(&entries);
    s.session.slices.insert(
        sid.into(),
        SessionSlice {
            id: sid.into(),
            title: "Surface Charts & Diagrams Gallery".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-opus-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            entries,
            rows,
            rows_version: 1,
            prefix_version: 1,
            scroll: TranscriptScrollState {
                pinned_bottom: false,
                active_row: 0,
                ..Default::default()
            },
            ..Default::default()
        },
    );
}

// ---------------------------------------------------------------------------
// 7. Artifacts, Mermaid, Typst, Model3D, Image / Compare / Gallery / Player / Vision
// ---------------------------------------------------------------------------

/// `ArtifactCard`, `MermaidCard`, `TypstCard`, `Model3dCard` (`.scene3d` v1),
/// `ImageMediaCard`, `ImageCompareCard`, `ImageGalleryLightbox`, `MediaPlayerCard`, and `Vision`.
pub fn scene_session_artifacts_media(s: &mut State) {
    let sid = "sess-artifacts-media";
    prepare_session_base(s, sid, false);

    let mermaid_src = concat!(
        "flowchart LR\n",
        "    A[User Input] --> B{Tool Router}\n",
        "    B -->|Artifact| C[ArtifactCard]\n",
        "    B -->|3D Scene| D[Model3dCard]\n",
        "    B -->|Media| E[MediaGallery]"
    );

    let typst_src = concat!(
        "#set text(size: 11pt)\n",
        "= Surface 3 Layout Energy\n",
        "Given pane weights $w_i > 0$ with $sum_(i=1)^n w_i = 1$,\n",
        "each split gutter occupies exactly $g = 1\"px\"$."
    );

    // Valid `.scene3d` v1 spec matching Model3dFence / Scene3D validator.
    let scene3d_spec = json!({
        "v": 1,
        "title": "Embedding Cluster Topology",
        "camera": {
            "mode": "perspective",
            "target": [0.0, 0.0, 0.0],
            "distance": 6.0,
            "yaw": 35.0,
            "pitch": 24.0,
            "fov": 45.0
        },
        "axes": {
            "x": { "label": "PC1" },
            "y": { "label": "PC2" },
            "z": { "label": "PC3" },
            "grid": true,
            "ticks": 5
        },
        "layers": [
            {
                "kind": "points",
                "label": "Session Cards",
                "color": "#3b82f6",
                "size": 7,
                "points": [
                    [-1.2, 0.8, 0.4],
                    [-0.9, 1.1, 0.2],
                    [-0.6, 0.7, 0.9],
                    [-1.4, 0.5, -0.1]
                ]
            },
            {
                "kind": "points",
                "label": "Trellis Layout",
                "color": "#10b981",
                "size": 7,
                "points": [
                    [1.1, -0.5, 0.6],
                    [1.4, -0.2, 0.9],
                    [0.8, -0.8, 0.3],
                    [1.2, -0.4, -0.2]
                ]
            },
            {
                "kind": "lines",
                "label": "Bridge",
                "color": "#f59e0b",
                "width": 2,
                "segments": [
                    [[-0.9, 1.1, 0.2], [1.1, -0.5, 0.6]],
                    [[-0.6, 0.7, 0.9], [1.4, -0.2, 0.9]]
                ]
            }
        ],
        "legend": {
            "items": [
                { "label": "Session Cards", "color": "#3b82f6" },
                { "label": "Trellis Layout", "color": "#10b981" },
                { "label": "Bridge", "color": "#f59e0b" }
            ]
        }
    });

    // Deterministic audio waveform peaks (32 samples, 0.0..=1.0).
    let waveform_peaks = vec![
        0.18, 0.34, 0.52, 0.44, 0.71, 0.86, 0.63, 0.49, 0.31, 0.58, 0.79, 0.92, 0.84, 0.61, 0.42,
        0.37, 0.66, 0.88, 0.74, 0.53, 0.39, 0.62, 0.81, 0.69, 0.47, 0.29, 0.54, 0.73, 0.58, 0.41,
        0.26, 0.19,
    ];

    let entries = vec![
        // 0: ArtifactCard (artifact tool)
        Entry {
            id: "am-art".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 240_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-art-report".into(),
                name: "artifact".into(),
                input: json!({
                    "title": "Surface 3 Visual Parity Report",
                    "mime": "text/markdown",
                    "content": "# Visual Parity Report\n\nAll 18 Surface 3 scenes render cleanly at `1200×800` with zero clipping."
                }),
                output: Some(json!({
                    "id": "art-s3-01",
                    "title": "Surface 3 Visual Parity Report",
                    "mime": "text/markdown",
                    "bytes": 1842
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 240_000,
                ended_ms: Some(SCENE_NOW_MS - 239_600),
                meta: json!({
                    "artifact_id": "art-s3-01",
                    "title": "Surface 3 Visual Parity Report",
                    "mime": "text/markdown"
                }),
            },
        },
        // 1: Mermaid + Typst + Model3D fences
        Entry {
            id: "am-fences".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 180_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: format!(
                    "{}\n\n{}\n\n{}",
                    fence("mermaid", mermaid_src),
                    fence("typst", typst_src),
                    fence(
                        "model3d",
                        &serde_json::to_string_pretty(&scene3d_spec).unwrap_or_default()
                    )
                ),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: None,
                stamp: Some("15:57".into()),
            },
        },
        // 2: ImageMediaCard (with annotation pins)
        Entry {
            id: "am-img".into(),
            seq: Some(3),
            ts_ms: SCENE_NOW_MS - 140_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-img-single".into(),
                name: "show".into(),
                input: json!({
                    "kind": "image",
                    "title": "Trellis Gutter Detail (2×)",
                    "path": "assets/trellis-gutter.png"
                }),
                output: Some(json!({
                    "kind": "image",
                    "title": "Trellis Gutter Detail (2×)",
                    "width": 1200,
                    "height": 800,
                    "mime": "image/png"
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 140_000,
                ended_ms: Some(SCENE_NOW_MS - 139_700),
                meta: json!({
                    "media_kind": "image",
                    "title": "Trellis Gutter Detail (2×)",
                    "width": 1200,
                    "height": 800,
                    "annotations": [
                        { "id": "ann-1", "x": 0.32, "y": 0.45, "label": "1 px gutter" },
                        { "id": "ann-2", "x": 0.68, "y": 0.22, "label": "Active tab indicator" }
                    ]
                }),
            },
        },
        // 3: ImageCompareCard (before/after wipe)
        Entry {
            id: "am-compare".into(),
            seq: Some(4),
            ts_ms: SCENE_NOW_MS - 110_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-img-compare".into(),
                name: "show".into(),
                input: json!({
                    "kind": "image_compare",
                    "title": "Tauri vs Rune Light Parity",
                    "before_label": "Tauri",
                    "after_label": "Rune"
                }),
                output: Some(json!({
                    "kind": "image_compare",
                    "before": { "label": "Tauri", "path": "assets/tauri-light.png" },
                    "after": { "label": "Rune", "path": "assets/rune-light.png" },
                    "split": 0.5
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 110_000,
                ended_ms: Some(SCENE_NOW_MS - 109_800),
                meta: json!({
                    "media_kind": "compare",
                    "before_label": "Tauri",
                    "after_label": "Rune",
                    "split": 0.5
                }),
            },
        },
        // 4: ImageGalleryLightbox (3-item filmstrip gallery)
        Entry {
            id: "am-gallery".into(),
            seq: Some(5),
            ts_ms: SCENE_NOW_MS - 80_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-img-gallery".into(),
                name: "show".into(),
                input: json!({
                    "kind": "image_gallery",
                    "title": "Surface 3 Keyframes"
                }),
                output: Some(json!({
                    "kind": "image_gallery",
                    "items": [
                        { "id": "gal-1", "title": "2×2 Split", "path": "assets/panes-2x2.png" },
                        { "id": "gal-2", "title": "Kitchen Sink", "path": "assets/session-ks.png" },
                        { "id": "gal-3", "title": "Folded Horizon", "path": "assets/status-tray.png" }
                    ]
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 80_000,
                ended_ms: Some(SCENE_NOW_MS - 79_800),
                meta: json!({ "media_kind": "gallery", "count": 3 }),
            },
        },
        // 5: MediaPlayerCard (audio + waveform + video metadata)
        Entry {
            id: "am-player".into(),
            seq: Some(6),
            ts_ms: SCENE_NOW_MS - 50_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-media-audio".into(),
                name: "show".into(),
                input: json!({
                    "kind": "audio",
                    "title": "Design Review Voice Note",
                    "duration_s": 42.5
                }),
                output: Some(json!({
                    "kind": "audio",
                    "title": "Design Review Voice Note",
                    "duration_s": 42.5,
                    "position_s": 14.2,
                    "mime": "audio/wav",
                    "peaks": &waveform_peaks
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 50_000,
                ended_ms: Some(SCENE_NOW_MS - 49_800),
                meta: json!({
                    "media_kind": "audio",
                    "duration_s": 42.5,
                    "position_s": 14.2,
                    "peaks": &waveform_peaks
                }),
            },
        },
        // 6: Vision consultation row
        Entry {
            id: "am-vision".into(),
            seq: Some(7),
            ts_ms: SCENE_NOW_MS - 20_000,
            removed: false,
            kind: EntryKind::Vision {
                caption: "Verified 22 px bottom StatusBar alignment and 1 px Trellis divider contrast on retina capture."
                    .into(),
                image_path: Some("assets/retina-capture.png".into()),
                mime: Some("image/png".into()),
            },
        },
    ];

    s.session.media_lightboxes.insert(
        "am-gallery".into(),
        LightboxState {
            open: false,
            active_index: 1,
            items: vec![
                "assets/panes-2x2.png".into(),
                "assets/session-ks.png".into(),
                "assets/status-tray.png".into(),
            ],
        },
    );

    let rows = entry_rows(&entries);
    s.session.slices.insert(
        sid.into(),
        SessionSlice {
            id: sid.into(),
            title: "Artifacts, Diagrams & Media Cards".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-opus-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            entries,
            rows,
            rows_version: 1,
            prefix_version: 1,
            scroll: TranscriptScrollState {
                pinned_bottom: false,
                active_row: 0,
                ..Default::default()
            },
            ..Default::default()
        },
    );
}

// ---------------------------------------------------------------------------
// 8. Runnable Cells, Peers & Every Harness Card
// ---------------------------------------------------------------------------

/// `CellFence` / `Outputs` / `KernelStrip`, `SendCard`, `MessagePeer`, `GuestMessage`,
/// and every harness card variant (`Desk`, `Wake`, `Autoresearch`, `Child`, `Lost`,
/// `ContactInbox`, `ContactMessage`, `Moved`, `EngineRestart`, `File`, `StreamStart`,
/// `SiblingNote`, `StreamDone`, `ParentView`, `Resume`, `Interrupted`, `Engine`).
pub fn scene_session_cells_peers(s: &mut State) {
    let sid = "sess-cells-peers";
    prepare_session_base(s, sid, false);

    // Seed active kernels and cell runs for KernelStrip + CellFence outputs.
    s.session.cells.kernels.insert("python".into(), "ready".into());
    s.session.cells.kernels.insert("bash".into(), "ready".into());

    s.session.cells.runs.insert(
        "run-py-01".into(),
        CellRunState {
            run_id: "run-py-01".into(),
            lang: "python".into(),
            status: "ok".into(),
            ansi_output: "\u{1b}[32m✓\u{1b}[0m checked 18 scenes · \u{1b}[1m0 overflows\u{1b}[0m\n"
                .into(),
            outputs: vec![
                json!({ "kind": "stream", "name": "stdout", "text": "checked 18 scenes · 0 overflows\n" }),
                json!({ "kind": "json", "data": { "scenes": 18, "overflows": 0, "max_ms": 4.2 } }),
            ],
            duration_ms: Some(148),
        },
    );
    s.session.cells.runs.insert(
        "run-py-err".into(),
        CellRunState {
            run_id: "run-py-err".into(),
            lang: "python".into(),
            status: "error".into(),
            ansi_output: "\u{1b}[31mAssertionError:\u{1b}[0m expected width <= 1200, got 1214\n"
                .into(),
            outputs: vec![json!({
                "kind": "error",
                "ename": "AssertionError",
                "evalue": "expected width <= 1200, got 1214",
                "traceback": [
                    "Traceback (most recent call last):",
                    "  File \"<cell:verify>\", line 4, in <module>",
                    "AssertionError: expected width <= 1200, got 1214"
                ]
            })],
            duration_ms: Some(42),
        },
    );

    let py_cell = concat!(
        "#| id: run-py-01\n",
        "#| title: Verify Scene Budgets\n",
        "scores = {\"panes\": 4, \"session\": 9, \"status\": 5}\n",
        "print(f\"total={sum(scores.values())} scenes\")"
    );
    let bash_cell = concat!(
        "#| id: run-sh-01\n",
        "#| title: Count Surface 3 Files\n",
        "wc -l rune-ui/src/panes/scenes.rs rune-ui/src/session/scenes.rs rune-ui/src/status/scenes.rs"
    );

    let entries = vec![
        // 0: Assistant message with runnable Python & Bash CellFences
        Entry {
            id: "cp-cells".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 300_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: format!(
                    "Run these two cells to validate scene registration and output budgets:\n\n{}\n\n{}",
                    fence("python", py_cell),
                    fence("bash", bash_cell)
                ),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: None,
                stamp: Some("15:55".into()),
            },
        },
        // 1: CellResult (ANSI + JSON)
        Entry {
            id: "cp-cell-ok".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 285_000,
            removed: false,
            kind: EntryKind::CellResult {
                run_id: "run-py-01".into(),
                lang: "python".into(),
                status: "ok".into(),
                outputs: vec![
                    json!({ "kind": "stream", "name": "stdout", "text": "\u{1b}[32m✓\u{1b}[0m total=18 scenes · 0 overflows\n" }),
                    json!({ "kind": "json", "data": { "panes": 4, "session": 9, "status": 5, "overflows": 0 } }),
                ],
                duration_ms: Some(148),
            },
        },
        // 2: CellResult (Traceback error)
        Entry {
            id: "cp-cell-err".into(),
            seq: Some(3),
            ts_ms: SCENE_NOW_MS - 270_000,
            removed: false,
            kind: EntryKind::CellResult {
                run_id: "run-py-err".into(),
                lang: "python".into(),
                status: "error".into(),
                outputs: vec![json!({
                    "kind": "error",
                    "ename": "AssertionError",
                    "evalue": "expected width <= 1200, got 1214",
                    "traceback": [
                        "Traceback (most recent call last):",
                        "  File \"<cell:verify>\", line 4, in <module>",
                        "AssertionError: expected width <= 1200, got 1214"
                    ]
                })],
                duration_ms: Some(42),
            },
        },
        // 3: SendCard (`peer_message` tool)
        Entry {
            id: "cp-send".into(),
            seq: Some(4),
            ts_ms: SCENE_NOW_MS - 240_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-peer-send".into(),
                name: "peer_message".into(),
                input: json!({
                    "to": "trellis-reviewer",
                    "text": "Confirmed zero imports of trellis under rune-ui/src/session/.",
                    "wait": false
                }),
                output: Some(json!("Delivered to trellis-reviewer (msg_88a1)")),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 240_000,
                ended_ms: Some(SCENE_NOW_MS - 239_600),
                meta: json!({ "recipient": "trellis-reviewer" }),
            },
        },
        // 4: MessagePeer (agent peer)
        Entry {
            id: "cp-peer".into(),
            seq: Some(5),
            ts_ms: SCENE_NOW_MS - 220_000,
            removed: false,
            kind: EntryKind::Peer {
                origin_id: "peer-trellis-reviewer".into(),
                sender: "Trellis Reviewer".into(),
                sender_kind: "agent".into(),
                text: "Verified boundary resize gutters and floating z-order stacking; ready to merge."
                    .into(),
                guest: false,
                files: vec!["trellis-audit.md".into()],
            },
        },
        // 5: GuestMessage (shared chat guest)
        Entry {
            id: "cp-guest".into(),
            seq: Some(6),
            ts_ms: SCENE_NOW_MS - 200_000,
            removed: false,
            kind: EntryKind::Peer {
                origin_id: "guest-morgan".into(),
                sender: "Morgan (Guest)".into(),
                sender_kind: "guest".into(),
                text: "Looks crisp in both light and dark modes — can we also verify the 56 px rail?"
                    .into(),
                guest: true,
                files: Vec::new(),
            },
        },
        // 6..=22: All harness cards
        Entry {
            id: "cp-desk".into(),
            seq: Some(7),
            ts_ms: SCENE_NOW_MS - 190_000,
            removed: false,
            kind: EntryKind::Desk {
                title: "Morning Release Check".into(),
                summary: "Desk routine queued 3 regression checks across Surface 3.".into(),
                meta: json!({ "desk_id": "desk-01", "items": 3 }),
            },
        },
        Entry {
            id: "cp-wake".into(),
            seq: Some(8),
            ts_ms: SCENE_NOW_MS - 180_000,
            removed: false,
            kind: EntryKind::Wake {
                reason: "Scheduled nightly snapshot sweep".into(),
                schedule: Some("0 9 * * 1-5".into()),
            },
        },
        Entry {
            id: "cp-auto".into(),
            seq: Some(9),
            ts_ms: SCENE_NOW_MS - 170_000,
            removed: false,
            kind: EntryKind::Autoresearch {
                status: "improved".into(),
                iteration: 7,
                metric: Some("overflow_count = 0 (down from 4)".into()),
                detail: "Tightened table min-width constraints in narrow panes.".into(),
            },
        },
        Entry {
            id: "cp-child".into(),
            seq: Some(10),
            ts_ms: SCENE_NOW_MS - 160_000,
            removed: false,
            kind: EntryKind::Child {
                child_id: "sub-01".into(),
                title: "Audit citation links".into(),
                status: "done".into(),
                summary: Some("All 14 theuth:// URIs resolve cleanly.".into()),
            },
        },
        Entry {
            id: "cp-lost".into(),
            seq: Some(11),
            ts_ms: SCENE_NOW_MS - 150_000,
            removed: false,
            kind: EntryKind::Lost {
                child_id: "sub-09".into(),
                title: "Remote Linux snapshot worker".into(),
                reason: "Peer disconnected before reporting final digest.".into(),
            },
        },
        Entry {
            id: "cp-cinbox".into(),
            seq: Some(12),
            ts_ms: SCENE_NOW_MS - 140_000,
            removed: false,
            kind: EntryKind::ContactInbox {
                from: "design-ops@theuth.dev".into(),
                subject: "Updated 22px StatusBar icon specs".into(),
                preview: "Attached the revised stroke widths for the dark palette…".into(),
                mail_id: "mail-4421".into(),
            },
        },
        Entry {
            id: "cp-cmsg".into(),
            seq: Some(13),
            ts_ms: SCENE_NOW_MS - 130_000,
            removed: false,
            kind: EntryKind::ContactMessage {
                from: "Signal · Alex".into(),
                text: "Shipped the Trellis drag ghost contrast tweak!".into(),
                direction: "inbound".into(),
                files: vec!["ghost-preview.png".into()],
            },
        },
        Entry {
            id: "cp-moved".into(),
            seq: Some(14),
            ts_ms: SCENE_NOW_MS - 120_000,
            removed: false,
            kind: EntryKind::Moved {
                from_host: "studio-m4".into(),
                to_host: "macbook-pro".into(),
            },
        },
        Entry {
            id: "cp-restart".into(),
            seq: Some(15),
            ts_ms: SCENE_NOW_MS - 110_000,
            removed: false,
            kind: EntryKind::EngineRestart {
                version: Some("0.9.14".into()),
                reason: Some("Applied local engine hot-reload".into()),
            },
        },
        Entry {
            id: "cp-file".into(),
            seq: Some(16),
            ts_ms: SCENE_NOW_MS - 100_000,
            removed: false,
            kind: EntryKind::File {
                transfer_id: "xfer-71b".into(),
                name: "surface3-goldens.tar.zst".into(),
                size: 4_812_900,
                mime: Some("application/zstd".into()),
                status: "complete".into(),
            },
        },
        Entry {
            id: "cp-sstart".into(),
            seq: Some(17),
            ts_ms: SCENE_NOW_MS - 90_000,
            removed: false,
            kind: EntryKind::StreamStart {
                stream_id: "stream-01".into(),
                label: "Parallel dark-mode audit".into(),
                model: Some("anthropic/claude-sonnet-4-6".into()),
            },
        },
        Entry {
            id: "cp-sib".into(),
            seq: Some(18),
            ts_ms: SCENE_NOW_MS - 80_000,
            removed: false,
            kind: EntryKind::SiblingNote {
                from_stream: "stream-01".into(),
                text: "Dark-mode gutter border `#2b2d31` matches Tauri within ΔE < 0.5.".into(),
            },
        },
        Entry {
            id: "cp-sdone".into(),
            seq: Some(19),
            ts_ms: SCENE_NOW_MS - 70_000,
            removed: false,
            kind: EntryKind::StreamDone {
                stream_id: "stream-01".into(),
                summary: Some("Dark-mode audit passed all 5 dark scenes.".into()),
            },
        },
        Entry {
            id: "cp-pview".into(),
            seq: Some(20),
            ts_ms: SCENE_NOW_MS - 60_000,
            removed: false,
            kind: EntryKind::ParentView {
                parent_session: "sess-01".into(),
                title: "Port Trellis panes & transcript rows".into(),
                note: "Forked at seq 12 to inspect cells & peers independently.".into(),
            },
        },
        Entry {
            id: "cp-resume".into(),
            seq: Some(21),
            ts_ms: SCENE_NOW_MS - 50_000,
            removed: false,
            kind: EntryKind::Resume {
                reason: "Resumed interrupted turn after workspace switch".into(),
                turn_id: Some("turn-84".into()),
            },
        },
        Entry {
            id: "cp-int".into(),
            seq: Some(22),
            ts_ms: SCENE_NOW_MS - 40_000,
            removed: false,
            kind: EntryKind::Interrupted {
                reason: Some("Stopped by user via Esc hold".into()),
            },
        },
        Entry {
            id: "cp-eng".into(),
            seq: Some(23),
            ts_ms: SCENE_NOW_MS - 30_000,
            removed: false,
            kind: EntryKind::Engine {
                text: "MCP server `qartez` reconnected (42 tools available).".into(),
                level: "info".into(),
            },
        },
    ];

    let rows = entry_rows(&entries);
    s.session.slices.insert(
        sid.into(),
        SessionSlice {
            id: sid.into(),
            title: "Cells, Peers & Harness Cards".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-opus-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            entries,
            rows,
            rows_version: 1,
            prefix_version: 1,
            scroll: TranscriptScrollState {
                pinned_bottom: false,
                active_row: 0,
                ..Default::default()
            },
            ..Default::default()
        },
    );
}

// ---------------------------------------------------------------------------
// 9. Header, SearchSession, Banners & Open Context/Memory/Loadout Sheet
// ---------------------------------------------------------------------------

/// `Header`, open `SearchSession`, all session `Banners` (resume, orphans, pause-all,
/// owner-offline, shared-guests), and open `ContextView` sheet backed by hydrated
/// `SessionMemory` and `SessionCost` metadata.
pub fn scene_session_header_panels(s: &mut State) {
    let sid = "sess-header-panels";
    prepare_session_base(s, sid, false);

    // Trigger PauseBanner alongside the per-session banners.
    s.status.pause_all = true;

    let cost_bucket = CostBucket {
        calls: 14,
        dispatched: 14,
        estimated_for_unavailable: Vec::new(),
        returned: vec![Money {
            currency: "USD".into(),
            nanos: "482000000".into(), // $0.482
        }],
        tokens: TokenTotals {
            cache_read: 194_200,
            cache_write: 28_400,
            input: 242_600,
            output: 9_840,
            unknown_calls: 0,
        },
        unavailable: 0,
        unresolved: 0,
    };

    let session_memory = SessionMemory {
        backfill: None,
        backlog: None,
        drafts: 1,
        effort: Some("medium".into()),
        effort_override: None,
        generation: 4,
        ledger: None,
        mode: MemoryMode::Endless,
        model: "anthropic/claude-haiku-4-5".into(),
        model_override: None,
        model_source: "agent".into(),
        profile: CompactorProfile::Standard,
        profile_reason: "cloud compactor with 200k window".into(),
        settling: false,
        spend_today_usd: 0.034,
        stalled: None,
        stats: EndlessStats {
            cache_read_tokens: 64_000,
            cache_write_tokens: 12_400,
            calls: 6,
            guard_trips: GuardTrips::default(),
            input_tokens: 82_100,
            output_tokens: 3_420,
            usd_estimate: 0.034,
        },
        tail_bytes: 18_420,
        tail_high: 64_000,
        tail_low: 16_000,
        tail_mode: TailMode::Scaled,
        tail_override: None,
        tools_pending: false,
        unbuilt: 0,
        units: 64,
        view: vec![
            ViewLine {
                at: None,
                built: true,
                id: 1,
                level: 4,
                mechanical: false,
                n: 16,
                text: "Ported standalone trellis crate (model, layout, resize, dnd, gestures, overlays)."
                    .into(),
            },
            ViewLine {
                at: None,
                built: true,
                id: 17,
                level: 4,
                mechanical: false,
                n: 16,
                text: "Wired LiveSession virtualized transcript, 28 EntryKinds, and strict surface catalog."
                    .into(),
            },
            ViewLine {
                at: Some("2025-10-15T15:52:00Z".into()),
                built: true,
                id: 33,
                level: 0,
                mechanical: false,
                n: 1,
                text: "Verified Header banners, SearchSession match cycling, and ContextView sheet."
                    .into(),
            },
        ],
        view_bytes: 24_000,
        zooms: 2,
    };

    s.meta.sessions.insert(
        sid.into(),
        SessionMeta {
            model: Some("anthropic/claude-opus-4-6".into()),
            effort: Some("high".into()),
            memory_mode: Some(MemoryMode::Endless),
            context_used: Some(72_400),
            context_size: Some(200_000),
            prompt_tokens: Some(64_100),
            cached_tokens: Some(52_800),
            approvals: Some(ApprovalsState {
                global: true,
                pin: None,
                session: true,
            }),
            owner_label: Some("studio-m4".into()),
            owner_offline: true,
            here: false,
            cost: Some(SessionCost {
                children: Vec::new(),
                delta_suspected: false,
                descendants: CostBucket::default(),
                direct: cost_bucket.clone(),
                history_coverage: AgentCoverage::Complete,
                remote_meter_gaps: 0,
                remote_tokens: Vec::new(),
                revision: 14,
                scope: CostScope::Native,
                session: sid.into(),
                total: cost_bucket,
            }),
            memory: Some(session_memory),
            ..Default::default()
        },
    );

    let entries = vec![
        Entry {
            id: "hp-e1".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 180_000,
            removed: false,
            kind: EntryKind::User {
                text: "Search the transcript for banner states and inspect the assembled context snapshot."
                    .into(),
                attachments: Vec::new(),
                channel: None,
                edited: false,
            },
        },
        Entry {
            id: "hp-e2".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 120_000,
            removed: false,
            kind: EntryKind::Assistant {
                text: "All five header banners (resume available, 3 orphaned subagents, global pause-all, remote owner offline, and 2 shared guests) stack cleanly above the transcript while `SearchSession` highlights active matches."
                    .into(),
                streaming: false,
                model: Some("anthropic/claude-opus-4-6".into()),
                stop_reason: Some("end_turn".into()),
                usage: Some(TurnUsage {
                    input_tokens: 64_100,
                    output_tokens: 210,
                    cache_read_tokens: 52_800,
                    cost_usd: 0.038,
                }),
                stamp: Some("15:58".into()),
            },
        },
    ];

    let rows = entry_rows(&entries);
    s.session.slices.insert(
        sid.into(),
        SessionSlice {
            id: sid.into(),
            title: "Header Chrome, Banners & Context Sheet".into(),
            project: Some("theuth".into()),
            model: Some("anthropic/claude-opus-4-6".into()),
            mode: Some("endless".into()),
            loaded: true,
            entries,
            rows,
            rows_version: 1,
            prefix_version: 1,
            resume_available: true,
            orphans_count: 3,
            owner_offline: Some("studio-m4".into()),
            shared_guests: 2,
            search_open: true,
            search_query: "banner".into(),
            search_match_idx: 1,
            scroll: TranscriptScrollState {
                pinned_bottom: true,
                active_row: 1,
                ..Default::default()
            },
            ..Default::default()
        },
    );

    // Open the ContextView sheet (single active sheet slot on SessionState::open_sheet).
    s.session.open_sheet = Some((sid.into(), OpenSheet::ContextView));
}
