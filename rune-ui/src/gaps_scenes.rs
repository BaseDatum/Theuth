//! Headless and live verification scenes + diagram snapshot runner for the 5 GAPS pass items:
//! - Gap 1 (`gaps-web`): inline HTML artifact (`show{html}`) + live SEP-1865 MCP App card
//! - Gap 2 (`gaps-term`): live full-screen cell terminal (`libghostty-vt`, alt screen, colours, cursor)
//! - Gap 3 (`--snap-diagrams`): snapshot verification of EVERY diagram kind rendered by React
//! - Gap 4 (`gaps-3d-glb`, `gaps-3d-stl`, `gaps-3d-scene3d`): interactive 3D viewer (GLB, STL, all-7-layers `.scene3d`)
//! - Gap 5 (`gaps-typst-edit`, `gaps-typst-error`, `gaps-typst-present`): live Typst editor + paged preview, error state, fullscreen present mode

#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use trellis::{LayoutDocument, LayoutNode, PanelNode, Params, ViewRecord};

use crate::app::{Route, State};
use crate::composer_meta::SessionMeta;
use crate::panes::lib_panes::tile_leaf;
use crate::panes::pane_leaf::register_theuth_view_types;
use crate::panes::{TileKind, TileRecord};
use crate::session::cells::{live_terminal, store};
use crate::session::{
    Entry, EntryKind, Row, SessionActivity, SessionSlice, ToolStatus, TranscriptScrollState,
    mcp_app_card, model3d_card,
};
use crate::three_d::ModelFormat;
use crate::typst_doc::preview::{DocPaneState, PaneMode, ZoomMode, seed_fixture_doc};
use crate::typst_doc::session::{
    DiagSeverity, DocTarget, TypstDiag, TypstDoc, TypstNote, TypstPage,
};
use crate::wire::types::{
    ApprovalsState, CellRun, CellState, CellsKernelId, CellsRunMode, CellsRunState, FenceLang,
    KernelSpec, McpAppCsp, McpAppView, MemoryMode, ShellKind,
};

const SCENE_NOW_MS: u64 = 1_760_544_000_000;

fn prepare_session_base(s: &mut State, session_id: &str) {
    crate::sidebar::scenes::scene_sidebar_rail(s);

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
    s.session.cells.scopes.clear();
    s.session.cells.live_terms.clear();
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
            context_used: Some(38_400),
            context_size: Some(200_000),
            prompt_tokens: Some(31_200),
            cached_tokens: Some(24_800),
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

fn push_session_entries(s: &mut State, sid: &str, entries: Vec<Entry>) {
    let rows: Vec<Row> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| Row::Entry {
            key: format!("entry:{}", e.id),
            entry_idx: i,
            prompts: Vec::new(),
        })
        .collect();
    s.session.slices.insert(
        sid.to_string(),
        SessionSlice {
            id: sid.to_string(),
            title: sid.to_string(),
            entries,
            rows,
            rows_version: 1,
            prefix_version: 1,
            loaded: true,
            activity: SessionActivity::Idle,
            scroll: TranscriptScrollState::default(),
            ..Default::default()
        },
    );
}

// ============================================================================
// Gap 1: Inline Web View (`gaps-web`) — HTML artifact + live SEP-1865 MCP App
// ============================================================================

const FIXTURE_ARTIFACT_HTML: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  body {
    font-family: -apple-system, BlinkMacSystemFont, "Inter", sans-serif;
    background: var(--background, #f7f4ee);
    color: var(--foreground, #1c1917);
    padding: 16px;
  }
  .shell {
    border: 1px solid var(--border, rgba(28,25,23,0.12));
    border-radius: 10px;
    padding: 14px 16px;
    background: var(--card, #ffffff);
  }
  .top { display: flex; justify-content: space-between; align-items: center; margin-bottom: 12px; }
  .title { font-size: 14px; font-weight: 600; letter-spacing: -0.01em; }
  .pill {
    font-size: 11px; font-weight: 600; padding: 3px 8px; border-radius: 999px;
    background: rgba(16, 185, 129, 0.14); color: #059669;
  }
  .kpis { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px; margin-bottom: 12px; }
  .kpi {
    border: 1px solid var(--border, rgba(28,25,23,0.09));
    border-radius: 8px; padding: 10px;
  }
  .kpi .lbl { font-size: 11px; opacity: 0.65; margin-bottom: 3px; }
  .kpi .val { font-size: 18px; font-weight: 700; font-variant-numeric: tabular-nums; }
  .bars { display: flex; align-items: flex-end; gap: 6px; height: 56px; padding-top: 6px; }
  .bar { flex: 1; border-radius: 4px 4px 0 0; background: #c25e3e; opacity: 0.88; }
</style>
</head>
<body>
  <div class="shell">
    <div class="top">
      <div class="title">Inline HTML Artifact · Latency Distribution</div>
      <div class="pill" id="js-badge">Booting…</div>
    </div>
    <div class="kpis">
      <div class="kpi"><div class="lbl">p50 Frame</div><div class="val">3.8 ms</div></div>
      <div class="kpi"><div class="lbl">p99 Frame</div><div class="val">8.1 ms</div></div>
      <div class="kpi"><div class="lbl">Overflows</div><div class="val">0</div></div>
    </div>
    <div class="bars">
      <div class="bar" style="height:32%"></div>
      <div class="bar" style="height:48%"></div>
      <div class="bar" style="height:76%"></div>
      <div class="bar" style="height:95%"></div>
      <div class="bar" style="height:68%"></div>
      <div class="bar" style="height:44%"></div>
      <div class="bar" style="height:28%"></div>
      <div class="bar" style="height:22%"></div>
    </div>
  </div>
  <script>
    document.getElementById('js-badge').textContent = 'WKWebView JS Active';
  </script>
</body>
</html>"#;

const FIXTURE_MCP_APP_HTML: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  body {
    font-family: -apple-system, BlinkMacSystemFont, "Inter", sans-serif;
    background: var(--color-background-primary, #f7f4ee);
    color: var(--color-text-primary, #1c1917);
    padding: 14px 16px;
  }
  .hdr { display: flex; justify-content: space-between; align-items: center; margin-bottom: 10px; }
  .hdr h2 { font-size: 14px; font-weight: 600; }
  .status {
    font-size: 11px; font-weight: 600; padding: 3px 9px; border-radius: 999px;
    background: rgba(59, 130, 246, 0.14); color: #2563eb;
  }
  .status.ok { background: rgba(16, 185, 129, 0.16); color: #059669; }
  .grid { display: grid; grid-template-columns: 1fr 1fr; gap: 10px; }
  .card {
    border: 1px solid rgba(28, 25, 23, 0.12);
    border-radius: 8px; padding: 10px 12px;
    background: var(--color-background-secondary, #ffffff);
  }
  .k { font-size: 11px; opacity: 0.65; }
  .v { font-size: 15px; font-weight: 600; margin-top: 2px; font-family: ui-monospace, monospace; }
</style>
</head>
<body>
  <div class="hdr">
    <h2>MCP App · Cluster Telemetry (SEP-1865)</h2>
    <span class="status" id="state">Initializing…</span>
  </div>
  <div class="grid">
    <div class="card"><div class="k">Host Bridge</div><div class="v" id="host-info">waiting</div></div>
    <div class="card"><div class="k">Tool Input Region</div><div class="v" id="region-val">us-west-2</div></div>
  </div>
  <script>
    window.addEventListener('message', (ev) => {
      const msg = ev.data;
      if (!msg || typeof msg !== 'object') return;
      if (msg.id === 1 && msg.result) {
        const st = document.getElementById('state');
        st.textContent = 'SEP-1865 Ready';
        st.classList.add('ok');
        const theme = msg.result.hostContext && msg.result.hostContext.theme || 'light';
        document.getElementById('host-info').textContent = 'theuth-rune · ' + theme;
        window.parent.postMessage({ jsonrpc: '2.0', method: 'ui/notifications/initialized', params: {} }, '*');
        window.parent.postMessage({
          jsonrpc: '2.0',
          method: 'ui/notifications/size-changed',
          params: { width: document.documentElement.scrollWidth, height: Math.max(132, document.body.scrollHeight) }
        }, '*');
      }
      if (msg.method === 'ui/notifications/tool-input' && msg.params && msg.params.arguments) {
        if (msg.params.arguments.region) {
          document.getElementById('region-val').textContent = String(msg.params.arguments.region);
        }
      }
    });
    window.parent.postMessage({
      jsonrpc: '2.0',
      id: 1,
      method: 'ui/initialize',
      params: {
        appInfo: { name: 'metrics-studio', version: '1.0.0' },
        appCapabilities: {},
        protocolVersion: '2026-01-26'
      }
    }, '*');
  </script>
</body>
</html>"#;

pub fn scene_gaps_web(s: &mut State) {
    let sid = "sess-gaps-web";
    prepare_session_base(s, sid);

    let call_id = "call-mcp-metrics-01";
    mcp_app_card::seed_fixture_view(
        call_id,
        McpAppView {
            content: json!([{"type": "text", "text": "Cluster healthy: 12/12 nodes ready"}]),
            csp: McpAppCsp::default(),
            declared_domains: Vec::new(),
            html: FIXTURE_MCP_APP_HTML.to_owned(),
            html_sha256: "e3b0c44298fc1c149afbf4c8996fb924".to_owned(),
            is_error: false,
            meta: None,
            prefers_border: Some(true),
            remote_tool: "metrics_dashboard".to_owned(),
            resource_uri: "ui://metrics/dashboard".to_owned(),
            server: "metrics-studio".to_owned(),
            strict_offline: true,
            structured_content: Some(json!({"region": "us-west-2", "nodes_ready": 12})),
        },
    );

    let entries = vec![
        Entry {
            id: "gw-html-art".into(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS - 120_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-show-html-01".into(),
                name: "show".into(),
                input: json!({
                    "kind": "html",
                    "title": "Latency Distribution (HTML Artifact)",
                    "content": FIXTURE_ARTIFACT_HTML
                }),
                output: Some(json!({
                    "id": "art-html-latency",
                    "name": "latency-dashboard.html",
                    "title": "Latency Distribution (HTML Artifact)",
                    "kind": "html",
                    "mime": "text/html",
                    "content": FIXTURE_ARTIFACT_HTML
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 120_000,
                ended_ms: Some(SCENE_NOW_MS - 119_800),
                meta: json!({
                    "artifact": {
                        "id": "art-html-latency",
                        "name": "latency-dashboard.html",
                        "title": "Latency Distribution (HTML Artifact)",
                        "kind": "html",
                        "mime": "text/html",
                        "content": FIXTURE_ARTIFACT_HTML
                    }
                }),
            },
        },
        Entry {
            id: "gw-mcp-app".into(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS - 60_000,
            removed: false,
            kind: EntryKind::Tool {
                call_id: call_id.into(),
                name: "metrics-studio__metrics_dashboard".into(),
                input: json!({
                    "region": "us-west-2",
                    "window": "15m"
                }),
                output: Some(json!({
                    "status": "ok",
                    "nodes_ready": 12
                })),
                status: ToolStatus::Done,
                started_ms: SCENE_NOW_MS - 60_000,
                ended_ms: Some(SCENE_NOW_MS - 59_500),
                meta: json!({
                    "mcp_app": {
                        "server": "metrics-studio",
                        "instance_id": "inst-metrics-01",
                        "resource_uri": "ui://metrics/dashboard",
                        "html_sha256": "e3b0c44298fc1c149afbf4c8996fb924",
                        "prefers_border": true,
                        "strict_offline": true
                    }
                }),
            },
        },
    ];

    push_session_entries(s, sid, entries);
}

// ============================================================================
// Gap 2: Live Full-Screen Cell Terminal (`gaps-term`) via libghostty-vt
// ============================================================================

/// Recorded ANSI/VT byte stream exercising full-screen alt screen (`?1049h`),
/// DECCKM app cursor (`?1h`), OSC 2 window title, 256-color + truecolor SGR,
/// box drawing, progress bars, inverted header/selection bar, and visible cursor.
pub fn fixture_htop_pty_bytes() -> Vec<u8> {
    let mut b = String::new();
    // Enter alternate screen + enable application cursor keys + set OSC 2 title + clear
    b.push_str("\x1b[?1049h\x1b[?1h\x1b]2;htop — theuth-rune-gaps (12 cores)\x07\x1b[2J\x1b[H");
    // CPU & Memory meters (24-bit truecolor + 256-color)
    b.push_str("  \x1b[1;36m1\x1b[0m [\x1b[38;2;52;211;153m||||||||||||||||||||\x1b[38;2;245;158;11m||||||\x1b[0m                  \x1b[1m54.2%\x1b[0m]   \x1b[36mTasks:\x1b[0m \x1b[1m142\x1b[0m, 418 thr; \x1b[1;32m3 running\x1b[0m\r\n");
    b.push_str("  \x1b[1;36m2\x1b[0m [\x1b[38;2;52;211;153m||||||||||||||\x1b[0m                              \x1b[1m31.8%\x1b[0m]   \x1b[36mLoad average:\x1b[0m \x1b[1m2.14\x1b[0m 1.88 1.62\r\n");
    b.push_str("  \x1b[1;36m3\x1b[0m [\x1b[38;2;52;211;153m||||||||||||||||||||||||||\x1b[38;2;239;68;68m||||\x1b[0m              \x1b[1m68.5%\x1b[0m]   \x1b[36mUptime:\x1b[0m \x1b[1m14 days, 06:42:19\x1b[0m\r\n");
    b.push_str("  \x1b[1;36mMem\x1b[0m[\x1b[38;2;52;211;153m|||||||||||||||||||||||||\x1b[38;2;59;130;246m||||||\x1b[38;2;245;158;11m|||\x1b[0m     \x1b[1m21.4G/36.0G\x1b[0m]\r\n");
    b.push_str("  \x1b[1;36mSwp\x1b[0m[\x1b[38;2;239;68;68m||\x1b[0m                                    \x1b[1m0.4G/8.0G\x1b[0m]\r\n");
    b.push_str("\r\n");
    // Column header (green background, dark text)
    b.push_str("\x1b[48;2;34;197;94m\x1b[38;2;15;23;42m\x1b[1m    PID USER      PRI  NI  VIRT   RES   SHR S  CPU% MEM%   TIME+  Command                          \x1b[0m\r\n");
    // Process rows (row 9 selected in cyan highlight)
    b.push_str("  \x1b[38;5;250m41820 sky        20   0 14.2G  612M  148M R  38.4  1.7  4:12.88 \x1b[1;38;2;249;115;22mtheuth-rune\x1b[0m --scene gaps-term\r\n");
    b.push_str("\x1b[48;2;14;116;144m\x1b[38;2;248;250;252m  41902 sky        20   0  8.4G  418M   92M R  24.1  1.1  1:08.44 theuth-engine --listen 127.0.0.1   \x1b[0m\r\n");
    b.push_str("  \x1b[38;5;250m41955 sky        20   0  2.1G  184M   64M S  11.6  0.5  0:32.15 \x1b[38;2;96;165;250mlibghostty-vt\x1b[0m pty-bridge (alt)\r\n");
    b.push_str("  \x1b[38;5;250m42010 sky        20   0  1.8G  126M   44M S   6.2  0.3  0:19.02 wgpu-metal-render (3d-worker)\r\n");
    b.push_str("  \x1b[38;5;250m42088 sky        20   0  940M   88M   31M S   2.4  0.2  0:09.71 typst-svg-raster (paged-doc)\r\n");
    b.push_str("  \x1b[38;5;244m42112 sky        20   0  612M   42M   19M S   0.8  0.1  0:03.40 wkwebview-snapshot-helper\r\n");
    // Box-drawn detail panel
    b.push_str("\r\n");
    b.push_str("  \x1b[38;2;148;163;184m┌─ Cell PTY Status ──────────────────────────────────────────────────────────┐\x1b[0m\r\n");
    b.push_str("  \x1b[38;2;148;163;184m│\x1b[0m Engine: \x1b[1;38;2;52;211;153mlibghostty-vt v1.4.0\x1b[0m  │  Screen: \x1b[1;38;2;251;191;36mALT (?1049h)\x1b[0m  │  Keys: \x1b[1;38;2;56;189;248mDECCKM\x1b[0m       \x1b[38;2;148;163;184m│\x1b[0m\r\n");
    b.push_str("  \x1b[38;2;148;163;184m└────────────────────────────────────────────────────────────────────────────┘\x1b[0m\r\n");
    // Bottom function key strip on row 18
    b.push_str("\x1b[18;1H\x1b[30;46mF1\x1b[0mHelp  \x1b[30;46mF2\x1b[0mSetup \x1b[30;46mF3\x1b[0mSearch\x1b[30;46mF4\x1b[0mFilter\x1b[30;46mF5\x1b[0mTree  \x1b[30;46mF6\x1b[0mSortBy\x1b[30;46mF9\x1b[0mKill  \x1b[30;46mF10\x1b[0mQuit ");
    // Place visible block cursor on the selected process row (row 9, col 3)
    b.push_str("\x1b[9;3H\x1b[?25h");
    b.into_bytes()
}

pub fn scene_gaps_term(s: &mut State) {
    let sid = "sess-gaps-term";
    prepare_session_base(s, sid);

    let entry_id = "gt-cell-msg";
    let bash_code = concat!(
        "#| name: live-htop\n",
        "#| title: Monitor Renderer & Engine Processes\n",
        "htop -d 10 --sort-key PERCENT_CPU"
    );

    let entries = vec![Entry {
        id: entry_id.into(),
        seq: Some(1),
        ts_ms: SCENE_NOW_MS - 30_000,
        removed: false,
        kind: EntryKind::Assistant {
            text: format!(
                "Running an interactive full-screen `htop` session inside a runnable shell cell (`libghostty-vt` alternate screen):\n\n```bash run\n{bash_code}\n```"
            ),
            streaming: false,
            model: Some("anthropic/claude-opus-4-6".into()),
            stop_reason: Some("end_turn".into()),
            usage: None,
            stamp: Some("16:00".into()),
        },
    }];
    push_session_entries(s, sid, entries);

    // Segment 0 is Prose, Segment 1 is the bash CustomFence -> fence_key matches message_assistant.rs.
    let fence_key = format!("session/{sid}/asst-fence/{entry_id}/1");
    let scope = store::session_scope(sid);
    let sk = store::scope_key(&scope);
    let cell_ref = store::chat_cell_ref(sid, &fence_key);
    let rk = store::ref_key(&cell_ref);
    let run_id = "run-live-htop-01".to_owned();

    let cell_run = CellRun {
        cell: cell_ref.clone(),
        code_sha: "sha256-fixture-htop".into(),
        cwd: "/Users/sky/Develop/skymoore/theuth-rune-gaps".into(),
        edited: false,
        ended_ms: None,
        env_names: vec!["TERM".into(), "COLORTERM".into()],
        exit: None,
        expect: Vec::new(),
        id: run_id.clone(),
        input: None,
        interpreter: "zsh 5.9 /bin/zsh".into(),
        kernel: CellsKernelId {
            instance: 0,
            scope: scope.clone(),
            spec: KernelSpec::Shell {
                kind: ShellKind::Zsh,
                path: "/bin/zsh".into(),
            },
        },
        masked: 0,
        mode: CellsRunMode::Cell,
        name: Some("live-htop".into()),
        output_bytes: None,
        pass: None,
        presented_sha: "sha256-fixture-htop".into(),
        pressed_by: "local:desktop".into(),
        private: false,
        queued_ms: (SCENE_NOW_MS - 5_000) as i64,
        ran_past: None,
        secs: Some(4.8),
        started_ms: Some((SCENE_NOW_MS - 4_800) as i64),
        state: CellsRunState::Running,
        summary: None,
    };

    let cell_state = CellState {
        armed: None,
        cell: cell_ref,
        chips: Vec::new(),
        digest: "sha256-fixture-htop".into(),
        disarmed: None,
        host: None,
        interpreter: None,
        latest: Some(cell_run),
        member_edit: None,
        problems: Vec::new(),
        stale: false,
        superseded_by: None,
    };

    let mut scope_slice = store::ScopeSlice::default();
    scope_slice.loaded = true;
    scope_slice.states.insert(rk, cell_state);
    s.session.cells.scopes.insert(sk, scope_slice);

    let pty_bytes = fixture_htop_pty_bytes();
    live_terminal::seed_fixture_live(
        s,
        fence_key,
        run_id,
        scope,
        18,
        96,
        &pty_bytes,
        false,
        true,
    );
}

// ============================================================================
// Gap 4: Interactive 3D Viewer (`gaps-3d-glb`, `gaps-3d-stl`, `gaps-3d-scene3d`)
// ============================================================================

/// Build a valid self-contained binary glTF 2.0 (`.glb`) faceted crystal octahedron + bevel plinth.
pub fn build_fixture_glb() -> Vec<u8> {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();

    let mut push_tri = |a: [f32; 3], b: [f32; 3], c: [f32; 3]| {
        let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let nx = ab[1] * ac[2] - ab[2] * ac[1];
        let ny = ab[2] * ac[0] - ab[0] * ac[2];
        let nz = ab[0] * ac[1] - ab[1] * ac[0];
        let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
        let n = [nx / len, ny / len, nz / len];
        positions.push(a);
        positions.push(b);
        positions.push(c);
        normals.push(n);
        normals.push(n);
        normals.push(n);
    };

    // Faceted 12-sided bipyramid crystal hovering over y=0..2.2
    let sides = 10;
    let r = 1.05_f32;
    let y_mid = 1.15_f32;
    let top = [0.0, 2.35, 0.0];
    let bot = [0.0, 0.15, 0.0];
    for i in 0..sides {
        let a0 = (i as f32) * std::f32::consts::TAU / (sides as f32);
        let a1 = ((i + 1) as f32) * std::f32::consts::TAU / (sides as f32);
        let p0 = [r * a0.cos(), y_mid, r * a0.sin()];
        let p1 = [r * a1.cos(), y_mid, r * a1.sin()];
        push_tri(p0, p1, top);
        push_tri(p1, p0, bot);
    }

    // Octagonal plinth base y = -0.30..0.05
    let pr = 1.35_f32;
    let y0 = -0.30_f32;
    let y1 = 0.05_f32;
    let c_top = [0.0, y1, 0.0];
    let c_bot = [0.0, y0, 0.0];
    for i in 0..8 {
        let a0 = (i as f32) * std::f32::consts::TAU / 8.0;
        let a1 = ((i + 1) as f32) * std::f32::consts::TAU / 8.0;
        let b0 = [pr * a0.cos(), y0, pr * a0.sin()];
        let b1 = [pr * a1.cos(), y0, pr * a1.sin()];
        let t0 = [pr * 0.92 * a0.cos(), y1, pr * 0.92 * a0.sin()];
        let t1 = [pr * 0.92 * a1.cos(), y1, pr * 0.92 * a1.sin()];
        push_tri(t0, t1, c_top);
        push_tri(b1, b0, c_bot);
        push_tri(b0, b1, t1);
        push_tri(b0, t1, t0);
    }

    let mut min_p = [f32::INFINITY; 3];
    let mut max_p = [f32::NEG_INFINITY; 3];
    for p in &positions {
        for k in 0..3 {
            min_p[k] = min_p[k].min(p[k]);
            max_p[k] = max_p[k].max(p[k]);
        }
    }

    let mut bin: Vec<u8> = Vec::with_capacity(positions.len() * 24);
    for p in &positions {
        for f in p {
            bin.extend_from_slice(&f.to_le_bytes());
        }
    }
    let norm_offset = bin.len();
    for n in &normals {
        for f in n {
            bin.extend_from_slice(&f.to_le_bytes());
        }
    }
    let pos_bytes = norm_offset;
    let norm_bytes = bin.len() - norm_offset;
    while bin.len() % 4 != 0 {
        bin.push(0);
    }

    let gltf_json = json!({
        "asset": { "version": "2.0", "generator": "theuth-rune-gaps" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0, "name": "FacetedCrystal" }],
        "materials": [{
            "name": "CopperCeramic",
            "pbrMetallicRoughness": {
                "baseColorFactor": [0.84, 0.44, 0.27, 1.0],
                "metallicFactor": 0.25,
                "roughnessFactor": 0.35
            }
        }],
        "meshes": [{
            "name": "CrystalMesh",
            "primitives": [{
                "attributes": { "POSITION": 0, "NORMAL": 1 },
                "material": 0
            }]
        }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": pos_bytes, "target": 34962 },
            { "buffer": 0, "byteOffset": norm_offset, "byteLength": norm_bytes, "target": 34962 }
        ],
        "accessors": [
            {
                "bufferView": 0, "componentType": 5126, "count": positions.len(), "type": "VEC3",
                "min": [min_p[0], min_p[1], min_p[2]],
                "max": [max_p[0], max_p[1], max_p[2]]
            },
            {
                "bufferView": 1, "componentType": 5126, "count": normals.len(), "type": "VEC3"
            }
        ]
    });

    let mut json_bytes = serde_json::to_vec(&gltf_json).expect("valid gltf json");
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }

    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&0x4654_6C67_u32.to_le_bytes()); // "glTF"
    out.extend_from_slice(&2_u32.to_le_bytes());
    out.extend_from_slice(&(total_len as u32).to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes()); // "JSON"
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x004E_4942_u32.to_le_bytes()); // "BIN\0"
    out.extend_from_slice(&bin);
    out
}

/// Build a valid binary STL 3D machined torus ring (28 × 18 segments = 1008 triangles).
pub fn build_fixture_stl() -> Vec<u8> {
    let major_segs = 28usize;
    let minor_segs = 18usize;
    let big_r = 1.45_f32;
    let small_r = 0.48_f32;

    let pt = |i: usize, j: usize| -> [f32; 3] {
        let u = (i % major_segs) as f32 * std::f32::consts::TAU / (major_segs as f32);
        let v = (j % minor_segs) as f32 * std::f32::consts::TAU / (minor_segs as f32);
        let ring = big_r + small_r * v.cos();
        [ring * u.cos(), small_r * v.sin(), ring * u.sin()]
    };

    let mut tris: Vec<([f32; 3], [f32; 3], [f32; 3])> =
        Vec::with_capacity(major_segs * minor_segs * 2);
    for i in 0..major_segs {
        for j in 0..minor_segs {
            let p00 = pt(i, j);
            let p10 = pt(i + 1, j);
            let p11 = pt(i + 1, j + 1);
            let p01 = pt(i, j + 1);
            tris.push((p00, p10, p11));
            tris.push((p00, p11, p01));
        }
    }

    let mut out = Vec::with_capacity(84 + tris.len() * 50);
    let mut header = [0u8; 80];
    let title = b"theuth-rune gaps binary STL machined torus fixture";
    header[..title.len()].copy_from_slice(title);
    out.extend_from_slice(&header);
    out.extend_from_slice(&(tris.len() as u32).to_le_bytes());

    for (a, b, c) in tris {
        let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let nx = ab[1] * ac[2] - ab[2] * ac[1];
        let ny = ab[2] * ac[0] - ab[0] * ac[2];
        let nz = ab[0] * ac[1] - ab[1] * ac[0];
        let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
        for v in [[nx / len, ny / len, nz / len], a, b, c] {
            for f in v {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out
}

/// Build a `.scene3d` v1 JSON spec exercising ALL 7 layer kinds:
/// `surface`, `bars`, `points`, `lines`, `mesh`, `graph`, and `labels`.
pub fn build_all_layers_scene3d() -> serde_json::Value {
    let mut heights = Vec::new();
    for ix in 0..9 {
        let mut row = Vec::new();
        for iz in 0..9 {
            let x = (ix as f32 - 4.0) * 0.45;
            let z = (iz as f32 - 4.0) * 0.45;
            let y = 0.65 * (x * 1.1).sin() * (z * 1.1).cos() - 0.15;
            row.push((y * 1000.0).round() / 1000.0);
        }
        heights.push(row);
    }

    let mut scatter_pts = Vec::new();
    for i in 0..18 {
        let t = i as f32 * 0.42;
        scatter_pts.push([
            ((t.cos() * 1.8) * 100.0).round() / 100.0,
            ((1.1 + 0.55 * (t * 1.5).sin()) * 100.0).round() / 100.0,
            ((t.sin() * 1.8) * 100.0).round() / 100.0,
        ]);
    }

    json!({
        "v": 1,
        "title": "All 7 Scene3D Layer Kinds",
        "camera": {
            "mode": "perspective",
            "target": [0.0, 0.7, 0.0],
            "distance": 8.4,
            "yaw": 38.0,
            "pitch": 27.0,
            "fov": 45.0
        },
        "axes": {
            "x": { "label": "X (mm)" },
            "y": { "label": "Y (Gain)" },
            "z": { "label": "Z (mm)" },
            "grid": true,
            "ticks": 5
        },
        "layers": [
            {
                "kind": "surface",
                "label": "Response Surface",
                "grid": { "nx": 9, "ny": 9 },
                "heights": heights,
                "ramp": "viridis",
                "opacity": 0.85
            },
            {
                "kind": "bars",
                "label": "Throughput Bars",
                "width": 0.34,
                "items": [
                    { "x": -1.6, "z": -1.6, "height": 1.4, "color": "#f97316", "label": "W1" },
                    { "x": -0.9, "z": -1.6, "height": 2.1, "color": "#fb923c", "label": "W2" },
                    { "x": -1.6, "z": -0.9, "height": 1.7, "color": "#f59e0b", "label": "W3" },
                    { "x": -0.9, "z": -0.9, "height": 2.4, "color": "#ea580c", "label": "W4" }
                ]
            },
            {
                "kind": "points",
                "label": "Orbit Samples",
                "size": 8.0,
                "color": { "by": "y", "ramp": "viridis" },
                "points": scatter_pts
            },
            {
                "kind": "lines",
                "label": "Vector Paths",
                "color": "#f59e0b",
                "width": 2.0,
                "segments": [
                    [[-1.6, 1.4, -1.6], [0.0, 2.2, 0.0]],
                    [[0.0, 2.2, 0.0], [1.6, 1.7, 1.2]],
                    [[1.6, 1.7, 1.2], [1.2, 1.2, -1.4]]
                ]
            },
            {
                "kind": "mesh",
                "label": "Beacon Prism",
                "color": "#ec4899",
                "opacity": 0.92,
                "vertices": [
                    [1.2, 0.3, 1.2],
                    [2.0, 0.3, 1.2],
                    [2.0, 0.3, 2.0],
                    [1.2, 0.3, 2.0],
                    [1.6, 1.65, 1.6]
                ],
                "indices": [
                    0, 1, 4,
                    1, 2, 4,
                    2, 3, 4,
                    3, 0, 4,
                    0, 2, 1,
                    0, 3, 2
                ]
            },
            {
                "kind": "graph",
                "label": "Service Mesh",
                "directed": true,
                "nodes": [
                    { "id": "gw", "label": "Gateway", "pos": [0.0, 2.1, 0.0], "size": 0.22, "color": "#38bdf8" },
                    { "id": "eng", "label": "Engine", "pos": [1.3, 1.6, -1.1], "size": 0.20, "color": "#818cf8" },
                    { "id": "gpu", "label": "wgpu", "pos": [-1.2, 1.8, 1.2], "size": 0.20, "color": "#34d399" }
                ],
                "edges": [
                    { "from": "gw", "to": "eng", "color": "#38bdf8", "arrow": true },
                    { "from": "gw", "to": "gpu", "color": "#34d399", "arrow": true },
                    { "from": "eng", "to": "gpu", "color": "#818cf8", "arrow": true }
                ]
            },
            {
                "kind": "labels",
                "label": "Annotations",
                "items": [
                    { "at": [0.0, 2.45, 0.0], "text": "Gateway Hub", "color": "#38bdf8" },
                    { "at": [1.6, 1.9, 1.6], "text": "Prism Peak", "color": "#ec4899" },
                    { "at": [-0.9, 2.6, -0.9], "text": "Max Bar (2.4)", "color": "#f97316" }
                ]
            }
        ],
        "legend": {
            "items": [
                { "label": "Surface (viridis)", "color": "#21918c" },
                { "label": "Bars", "color": "#f97316" },
                { "label": "Mesh Prism", "color": "#ec4899" },
                { "label": "Graph Nodes", "color": "#38bdf8" },
                { "label": "Lines", "color": "#f59e0b" }
            ]
        },
        "caption": "Interactive wgpu 3D scene combining surface, bars, points, lines, mesh, directed graph, and world labels."
    })
}

pub fn scene_gaps_3d_glb(s: &mut State) {
    let sid = "sess-gaps-3d-glb";
    prepare_session_base(s, sid);

    let art_path = "models/faceted-crystal.glb";
    model3d_card::seed_fixture_bytes(
        sid,
        art_path,
        ModelFormat::Glb,
        "faceted-crystal.glb",
        build_fixture_glb(),
    );

    let json_render_spec = json!({
        "root": "root",
        "elements": {
            "root": {
                "type": "Model3D",
                "props": {
                    "artifact": art_path,
                    "title": "Faceted Crystal Plinth (GLB · PBR)",
                    "caption": "Self-contained glTF 2.0 binary rendered with wgpu 31 Blinn-Phong + orbit camera.",
                    "view": "iso",
                    "height": 460
                }
            }
        }
    });

    let entries = vec![Entry {
        id: "g3d-glb".into(),
        seq: Some(1),
        ts_ms: SCENE_NOW_MS - 45_000,
        removed: false,
        kind: EntryKind::Assistant {
            text: format!(
                "Rendered binary **glTF 2.0 (`.glb`)** artifact via `crate::three_d::viewer`:\n\n```json-render\n{}\n```",
                serde_json::to_string_pretty(&json_render_spec).unwrap_or_default()
            ),
            streaming: false,
            model: Some("anthropic/claude-opus-4-6".into()),
            stop_reason: Some("end_turn".into()),
            usage: None,
            stamp: Some("16:00".into()),
        },
    }];
    push_session_entries(s, sid, entries);
}

pub fn scene_gaps_3d_stl(s: &mut State) {
    let sid = "sess-gaps-3d-stl";
    prepare_session_base(s, sid);

    let art_path = "models/machined-torus.stl";
    model3d_card::seed_fixture_bytes(
        sid,
        art_path,
        ModelFormat::Stl,
        "machined-torus.stl",
        build_fixture_stl(),
    );

    let json_render_spec = json!({
        "root": "root",
        "elements": {
            "root": {
                "type": "Model3D",
                "props": {
                    "artifact": art_path,
                    "title": "Machined Torus Ring (Binary STL · 1,008 tris)",
                    "caption": "Binary STL parsed via stl_io and shaded interactively with wgpu 31.",
                    "view": "iso",
                    "height": 460
                }
            }
        }
    });

    let entries = vec![Entry {
        id: "g3d-stl".into(),
        seq: Some(1),
        ts_ms: SCENE_NOW_MS - 40_000,
        removed: false,
        kind: EntryKind::Assistant {
            text: format!(
                "Rendered binary **STL** CAD geometry via `crate::three_d::viewer`:\n\n```json-render\n{}\n```",
                serde_json::to_string_pretty(&json_render_spec).unwrap_or_default()
            ),
            streaming: false,
            model: Some("anthropic/claude-opus-4-6".into()),
            stop_reason: Some("end_turn".into()),
            usage: None,
            stamp: Some("16:00".into()),
        },
    }];
    push_session_entries(s, sid, entries);
}

pub fn scene_gaps_3d_scene3d(s: &mut State) {
    let sid = "sess-gaps-3d-scene3d";
    prepare_session_base(s, sid);

    let spec = build_all_layers_scene3d();
    let entries = vec![Entry {
        id: "g3d-scene3d".into(),
        seq: Some(1),
        ts_ms: SCENE_NOW_MS - 35_000,
        removed: false,
        kind: EntryKind::Assistant {
            text: format!(
                "Interactive **`.scene3d`** visualization exercising all 7 layer kinds (`surface`, `bars`, `points`, `lines`, `mesh`, `graph`, `labels`):\n\n```model3d\n{}\n```",
                serde_json::to_string_pretty(&spec).unwrap_or_default()
            ),
            streaming: false,
            model: Some("anthropic/claude-opus-4-6".into()),
            stop_reason: Some("end_turn".into()),
            usage: None,
            stamp: Some("16:00".into()),
        },
    }];
    push_session_entries(s, sid, entries);
}

// ============================================================================
// Gap 5: Typst Live Editing (`gaps-typst-edit`, `gaps-typst-error`, `gaps-typst-present`)
// ============================================================================

const TYPST_PAGE_1_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 595 842" width="595" height="842">
  <rect width="595" height="842" fill="#ffffff"/>
  <rect x="0" y="0" width="595" height="6" fill="#c25e3e"/>
  <text x="56" y="72" font-family="Inter, sans-serif" font-size="10" fill="#78716c" letter-spacing="1.4">THEUTH TECHNICAL REPORT · Q4 2026</text>
  <text x="56" y="108" font-family="Inter, sans-serif" font-size="26" font-weight="700" fill="#1c1917">Rune Desktop Fidelity Audit</text>
  <text x="56" y="132" font-family="Inter, sans-serif" font-size="12" fill="#57534e">Live Typst Paged Preview · Bidirectional Sync · Export Pipeline</text>
  <line x1="56" y1="150" x2="539" y2="150" stroke="#e7e5e4" stroke-width="1"/>
  <text x="56" y="182" font-family="Inter, sans-serif" font-size="15" font-weight="600" fill="#1c1917">1. Layout Energy Formulation</text>
  <text x="56" y="206" font-family="Inter, sans-serif" font-size="11.5" fill="#292524">Every split container partitions viewport width W across n child panels using</text>
  <text x="56" y="224" font-family="Inter, sans-serif" font-size="11.5" fill="#292524">normalized weights w_i &gt; 0 with exact 1 px resize gutters between panes:</text>
  <rect x="76" y="244" width="443" height="58" rx="6" fill="#fafaf9" stroke="#e7e5e4"/>
  <text x="140" y="279" font-family="Inter, sans-serif" font-size="16" font-style="italic" fill="#1c1917">E(w) = sum_i (w_i · W - t_i)² + lam · |grad(w)|²</text>
  <text x="56" y="338" font-family="Inter, sans-serif" font-size="15" font-weight="600" fill="#1c1917">2. Gap Closure Summary</text>
  <rect x="56" y="354" width="483" height="28" fill="#f5f5f4"/>
  <text x="68" y="372" font-family="Inter, sans-serif" font-size="11" font-weight="600" fill="#44403c">Subsystem</text>
  <text x="256" y="372" font-family="Inter, sans-serif" font-size="11" font-weight="600" fill="#44403c">Backend</text>
  <text x="444" y="372" font-family="Inter, sans-serif" font-size="11" font-weight="600" fill="#44403c">Frame Cost</text>
  <line x1="56" y1="382" x2="539" y2="382" stroke="#d6d3d1"/>
  <text x="68" y="404" font-family="Inter, sans-serif" font-size="11" fill="#1c1917">Inline Web / MCP Apps</text>
  <text x="256" y="404" font-family="Inter, sans-serif" font-size="11" fill="#57534e">wry 0.58 · WKWebView</text>
  <text x="444" y="404" font-family="Inter, sans-serif" font-size="11" fill="#059669">0.4 ms</text>
  <line x1="56" y1="416" x2="539" y2="416" stroke="#f5f5f4"/>
  <text x="68" y="438" font-family="Inter, sans-serif" font-size="11" fill="#1c1917">Cell Full-Screen PTY</text>
  <text x="256" y="438" font-family="Inter, sans-serif" font-size="11" fill="#57534e">libghostty-vt v1.4.0</text>
  <text x="444" y="438" font-family="Inter, sans-serif" font-size="11" fill="#059669">0.6 ms</text>
  <line x1="56" y1="450" x2="539" y2="450" stroke="#f5f5f4"/>
  <text x="68" y="472" font-family="Inter, sans-serif" font-size="11" fill="#1c1917">Interactive 3D Viewer</text>
  <text x="256" y="472" font-family="Inter, sans-serif" font-size="11" fill="#57534e">wgpu 31 · Metal</text>
  <text x="444" y="472" font-family="Inter, sans-serif" font-size="11" fill="#059669">2.1 ms</text>
  <line x1="56" y1="484" x2="539" y2="484" stroke="#f5f5f4"/>
  <text x="68" y="506" font-family="Inter, sans-serif" font-size="11" fill="#1c1917">Typst Live Document</text>
  <text x="256" y="506" font-family="Inter, sans-serif" font-size="11" fill="#57534e">typst_doc · SVG Worker</text>
  <text x="444" y="506" font-family="Inter, sans-serif" font-size="11" fill="#059669">1.2 ms</text>
  <rect x="56" y="544" width="483" height="148" rx="8" fill="#fef7f4" stroke="#f5d0c5"/>
  <text x="76" y="572" font-family="Inter, sans-serif" font-size="12" font-weight="600" fill="#9a3412">Throughput by Subsystem (ops/sec)</text>
  <rect x="76" y="594" width="320" height="16" rx="3" fill="#c25e3e"/>
  <rect x="76" y="620" width="410" height="16" rx="3" fill="#2563eb"/>
  <rect x="76" y="646" width="268" height="16" rx="3" fill="#059669"/>
  <text x="288" y="806" font-family="Inter, sans-serif" font-size="10" fill="#78716c">1</text>
</svg>"##;

const TYPST_PAGE_2_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 595 842" width="595" height="842">
  <rect width="595" height="842" fill="#ffffff"/>
  <rect x="0" y="0" width="595" height="6" fill="#2563eb"/>
  <text x="56" y="76" font-family="Inter, sans-serif" font-size="15" font-weight="600" fill="#1c1917">3. Incremental Page Hashing &amp; Raster Cache</text>
  <text x="56" y="104" font-family="Inter, sans-serif" font-size="11.5" fill="#292524">Unchanged pages arrive from the engine with empty SVG strings and reuse</text>
  <text x="56" y="122" font-family="Inter, sans-serif" font-size="11.5" fill="#292524">their existing Arc&lt;str&gt; buffer and LRU GPU texture handles with zero churn.</text>
  <rect x="56" y="152" width="483" height="180" rx="8" fill="#f8fafc" stroke="#cbd5e1"/>
  <circle cx="140" cy="242" r="38" fill="#dbeafe" stroke="#2563eb" stroke-width="2"/>
  <text x="116" y="246" font-family="Inter, sans-serif" font-size="11" font-weight="600" fill="#1e40af">Editor</text>
  <line x1="178" y1="242" x2="252" y2="242" stroke="#64748b" stroke-width="2"/>
  <circle cx="296" cy="242" r="42" fill="#ffedd5" stroke="#ea580c" stroke-width="2"/>
  <text x="268" y="246" font-family="Inter, sans-serif" font-size="11" font-weight="600" fill="#9a3412">Compile</text>
  <line x1="338" y1="242" x2="412" y2="242" stroke="#64748b" stroke-width="2"/>
  <circle cx="454" cy="242" r="38" fill="#dcfce7" stroke="#16a34a" stroke-width="2"/>
  <text x="430" y="246" font-family="Inter, sans-serif" font-size="11" font-weight="600" fill="#166534">Pixels</text>
  <text x="288" y="806" font-family="Inter, sans-serif" font-size="10" fill="#78716c">2</text>
</svg>"##;

const TYPST_SLIDE_1_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 720 405" width="720" height="405">
  <rect width="720" height="405" fill="#18181b"/>
  <rect x="0" y="0" width="720" height="6" fill="#c25e3e"/>
  <text x="56" y="156" font-family="Inter, sans-serif" font-size="13" fill="#f97316" letter-spacing="2">THEUTH DESKTOP · RUNE PORT</text>
  <text x="56" y="208" font-family="Inter, sans-serif" font-size="36" font-weight="700" fill="#fafaf9">Closing the 5 Fidelity Gaps</text>
  <text x="56" y="248" font-family="Inter, sans-serif" font-size="16" fill="#a1a1aa">WebView · Ghostty PTY · Diagram Snapshots · wgpu 3D · Live Typst</text>
</svg>"##;

const TYPST_SLIDE_2_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 720 405" width="720" height="405">
  <rect width="720" height="405" fill="#faf8f5"/>
  <rect x="0" y="0" width="720" height="6" fill="#c25e3e"/>
  <text x="48" y="54" font-family="Inter, sans-serif" font-size="11" font-weight="600" fill="#c25e3e" letter-spacing="1.5">ARCHITECTURE · SLIDE 2 OF 3</text>
  <text x="48" y="92" font-family="Inter, sans-serif" font-size="28" font-weight="700" fill="#1c1917">Zero UI-Thread Blocking Across All 5 Seams</text>
  <rect x="48" y="128" width="194" height="198" rx="10" fill="#ffffff" stroke="#e7e5e4"/>
  <text x="66" y="160" font-family="Inter, sans-serif" font-size="14" font-weight="700" fill="#1c1917">Seam W + T</text>
  <text x="66" y="188" font-family="Inter, sans-serif" font-size="12" fill="#57534e">Native WKWebView</text>
  <text x="66" y="208" font-family="Inter, sans-serif" font-size="12" fill="#57534e">SEP-1865 Bridge</text>
  <text x="66" y="228" font-family="Inter, sans-serif" font-size="12" fill="#57534e">libghostty-vt 1.4.0</text>
  <rect x="262" y="128" width="194" height="198" rx="10" fill="#ffffff" stroke="#e7e5e4"/>
  <text x="280" y="160" font-family="Inter, sans-serif" font-size="14" font-weight="700" fill="#1c1917">Seam D (3D)</text>
  <text x="280" y="188" font-family="Inter, sans-serif" font-size="12" fill="#57534e">wgpu 31 Metal</text>
  <text x="280" y="208" font-family="Inter, sans-serif" font-size="12" fill="#57534e">GLB / STL / OBJ / PLY</text>
  <text x="280" y="228" font-family="Inter, sans-serif" font-size="12" fill="#57534e">All 7 .scene3d layers</text>
  <rect x="476" y="128" width="196" height="198" rx="10" fill="#ffffff" stroke="#e7e5e4"/>
  <text x="494" y="160" font-family="Inter, sans-serif" font-size="14" font-weight="700" fill="#1c1917">Seam Y (Typst)</text>
  <text x="494" y="188" font-family="Inter, sans-serif" font-size="12" fill="#57534e">150ms coalesced edit</text>
  <text x="494" y="208" font-family="Inter, sans-serif" font-size="12" fill="#57534e">Off-thread SVG raster</text>
  <text x="494" y="228" font-family="Inter, sans-serif" font-size="12" fill="#57534e">Slide Present + Notes</text>
</svg>"##;

const TYPST_SLIDE_3_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 720 405" width="720" height="405">
  <rect width="720" height="405" fill="#18181b"/>
  <text x="56" y="196" font-family="Inter, sans-serif" font-size="32" font-weight="700" fill="#fafaf9">Ready for Integration Review</text>
  <text x="56" y="236" font-family="Inter, sans-serif" font-size="15" fill="#a1a1aa">0 compiler warnings · 80 unit tests · 0 layout overflows</text>
</svg>"##;

const TYPST_SOURCE_OK: &str = concat!(
    "#set page(paper: \"a4\", margin: 2cm)\n",
    "#set text(font: \"Inter\", size: 11pt)\n",
    "\n",
    "// Q4 2026 Rune Desktop Fidelity Audit\n",
    "= Rune Desktop Fidelity Audit\n",
    "\n",
    "#let energy(w, t, lam) = {\n",
    "  $ E(w) = sum_(i=1)^n (w_i dot W - t_i)^2 + lam dot norm(nabla w)_2^2 $\n",
    "}\n",
    "\n",
    "== 1. Layout Energy Formulation\n",
    "Every split container partitions viewport width $W$ across $n$ child panels\n",
    "using normalized weights $w_i > 0$ with exact `1px` resize gutters:\n",
    "\n",
    "#energy(\"w\", \"t\", \"lambda\")\n",
    "\n",
    "== 2. Gap Closure Summary\n",
    "#table(\n",
    "  columns: (auto, 1fr, auto),\n",
    "  [*Subsystem*], [*Backend*], [*Frame Cost*],\n",
    "  [Inline Web / MCP], [wry 0.58 · WKWebView], [0.4 ms],\n",
    "  [Cell PTY], [libghostty-vt v1.4.0], [0.6 ms],\n",
    "  [Interactive 3D], [wgpu 31 · Metal], [2.1 ms],\n",
    "  [Typst Live Doc], [typst_doc · SVG Worker], [1.2 ms],\n",
    ")\n",
);

const TYPST_SOURCE_ERR: &str = concat!(
    "#set page(paper: \"a4\", margin: 2cm)\n",
    "#set text(font: \"Inter\", size: 11pt)\n",
    "\n",
    "= Rune Desktop Fidelity Audit\n",
    "\n",
    "// Intentional syntax + undefined symbol error for ErrorBar & squiggles:\n",
    "#let total = unknown_metric(42) + 10\n",
    "\n",
    "== Summary Table\n",
    "#table(columns: (1fr, 1fr), [Metric], [Value], [Latency], [3.8 ms\n",
);

fn mount_single_typst_file_pane(s: &mut State, path: &str, title: &str, dark: bool) {
    crate::sidebar::scenes::scene_sidebar_rail(s);
    s.route = Route::Session("sess-typst".into());
    s.status.bar_hidden = false;

    s.panes.tiles.clear();
    s.panes.web_views.clear();
    s.panes.sidebar_drag = None;
    s.panes.pending_drop = None;
    s.panes.floating_dock.open = false;

    let tile_id = format!("file:typst-{}", title.replace('.', "-"));
    let leaf_id = tile_leaf(&tile_id);

    let tile_rec = TileRecord {
        id: tile_id.clone(),
        kind: TileKind::File,
        host_session: String::new(),
        key: path.to_owned(),
        title: title.to_owned(),
        subtitle: Some(path.to_owned()),
        props: json!({
            "path": path,
            "title": title,
        }),
        arrived_at_ms: SCENE_NOW_MS as f64,
    };
    s.panes.tiles.insert(tile_id.clone(), tile_rec);

    let mut params = Params::new();
    params.insert("tileId".into(), json!(tile_id));
    params.insert("kind".into(), json!("file"));
    params.insert("hostSession".into(), json!(""));

    let mut views = BTreeMap::new();
    views.insert(
        leaf_id.clone(),
        ViewRecord {
            view_type: TileKind::File.trellis_type(),
            title: Some(title.to_owned()),
            params: Some(params),
        },
    );

    let doc = LayoutDocument {
        schema: 1,
        version: None,
        root: Some(LayoutNode::Panel(PanelNode {
            id: "panel-typst".into(),
            views: vec![leaf_id.clone()],
            selected: leaf_id.clone(),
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
    s.panes.ws.set_viewport(1384.0, 860.0);
    s.panes.ws.set_document(doc, false);
    s.panes.ws.focus("panel-typst");

    s.panes.leaves = vec![leaf_id.clone()];
    s.panes.first = Some(leaf_id.clone());
    s.panes.focused = Some(leaf_id.clone());
    s.panes.selected = Some(leaf_id);
    s.panes.closed_stack = VecDeque::new();
}

pub fn scene_gaps_typst_edit(s: &mut State) {
    let path = "docs/fidelity-audit.typ";
    let key = format!("typfile:{path}");
    let target = DocTarget::Path(PathBuf::from(path));
    let doc = TypstDoc::from_fixture(
        target.clone(),
        "fidelity-audit.typ".into(),
        3,
        TYPST_SOURCE_OK.to_owned(),
        TYPST_SOURCE_OK.to_owned(),
        vec![
            TypstPage {
                index: 0,
                width_pt: 595.0,
                height_pt: 842.0,
                svg: Arc::from(TYPST_PAGE_1_SVG),
            },
            TypstPage {
                index: 1,
                width_pt: 595.0,
                height_pt: 842.0,
                svg: Arc::from(TYPST_PAGE_2_SVG),
            },
        ],
        Vec::new(),
        true,
        18,
        false,
        Vec::new(),
    );
    let mut pane = DocPaneState::default();
    pane.mode = PaneMode::Edit;
    pane.show_editor_wide = true;
    pane.split_ratio = 0.48;
    pane.zoom = ZoomMode::FitWidth;
    pane.show_strip = true;
    pane.last_compile_ms = Some(18);

    seed_fixture_doc(&key, target, doc, pane);
    mount_single_typst_file_pane(s, path, "fidelity-audit.typ", false);
}

pub fn scene_gaps_typst_error(s: &mut State) {
    let path = "docs/fidelity-error.typ";
    let key = format!("typfile:{path}");
    let target = DocTarget::Path(PathBuf::from(path));

    let err1_start = TYPST_SOURCE_ERR.find("unknown_metric").unwrap_or(0);
    let err1_end = err1_start + "unknown_metric".len();
    let err2_start = TYPST_SOURCE_ERR.find("[3.8 ms").unwrap_or(0);
    let err2_end = TYPST_SOURCE_ERR.len().saturating_sub(1);

    let diags = vec![
        TypstDiag {
            severity: DiagSeverity::Error,
            message: "unknown variable: unknown_metric".into(),
            file: String::new(),
            range: err1_start..err1_end,
            hints: vec!["did you mean `#let metric = ...`?".into()],
        },
        TypstDiag {
            severity: DiagSeverity::Error,
            message: "unclosed delimiter: expected `]` and `)`".into(),
            file: String::new(),
            range: err2_start..err2_end,
            hints: vec!["close the content block before ending `#table(...)`".into()],
        },
    ];

    let doc = TypstDoc::from_fixture(
        target.clone(),
        "fidelity-error.typ".into(),
        4,
        TYPST_SOURCE_ERR.to_owned(),
        TYPST_SOURCE_OK.to_owned(),
        // Retain last-good compiled page while compiler errors are displayed!
        vec![TypstPage {
            index: 0,
            width_pt: 595.0,
            height_pt: 842.0,
            svg: Arc::from(TYPST_PAGE_1_SVG),
        }],
        diags,
        false,
        12,
        false,
        Vec::new(),
    );
    let mut pane = DocPaneState::default();
    pane.mode = PaneMode::Edit;
    pane.show_editor_wide = true;
    pane.split_ratio = 0.48;
    pane.show_strip = false;
    pane.dirty = true;
    pane.last_compile_ms = Some(12);

    seed_fixture_doc(&key, target, doc, pane);
    mount_single_typst_file_pane(s, path, "fidelity-error.typ", false);
}

pub fn scene_gaps_typst_present(s: &mut State) {
    let path = "docs/gaps-deck.typ";
    let key = format!("typfile:{path}");
    let target = DocTarget::Path(PathBuf::from(path));

    let doc = TypstDoc::from_fixture(
        target.clone(),
        "gaps-deck.typ".into(),
        2,
        "// Slides deck\n#import \"@theuth/slides\": *\n".into(),
        "// Slides deck\n#import \"@theuth/slides\": *\n".into(),
        vec![
            TypstPage {
                index: 0,
                width_pt: 720.0,
                height_pt: 405.0,
                svg: Arc::from(TYPST_SLIDE_1_SVG),
            },
            TypstPage {
                index: 1,
                width_pt: 720.0,
                height_pt: 405.0,
                svg: Arc::from(TYPST_SLIDE_2_SVG),
            },
            TypstPage {
                index: 2,
                width_pt: 720.0,
                height_pt: 405.0,
                svg: Arc::from(TYPST_SLIDE_3_SVG),
            },
        ],
        Vec::new(),
        true,
        14,
        true,
        vec![
            TypstNote {
                page: 0,
                text: "Open with the five fidelity gaps we closed on rune-gaps.".into(),
            },
            TypstNote {
                page: 1,
                text: "Emphasize that every heavy subsystem runs off the UI thread: WKWebView IPC, libghostty-vt PTY decoding, wgpu 3D rendering, and Typst SVG rasterization.".into(),
            },
            TypstNote {
                page: 2,
                text: "Wrap up with live read-only engine verification and zero RUNE_PERF_WARN regressions.".into(),
            },
        ],
    );
    let mut pane = DocPaneState::default();
    pane.present_open = true;
    pane.present_page = 1;
    pane.present_notes = true;
    pane.present_strip = true;

    seed_fixture_doc(&key, target, doc, pane);
    mount_single_typst_file_pane(s, path, "gaps-deck.typ", true);
}

// ============================================================================
// Gap 3: Diagram Snapshot Runner (`--snap-diagrams <out-dir>`)
// ============================================================================

/// Authoritative list of ALL 25 `json-render` diagram kinds rendered by the React app
/// (`crates/desktop/ui/src/components/chat/surface/diagrams/fixtures.test.ts`),
/// paired with their official fixture files in `crates/surface/fixtures/json-render/`.
const JSON_RENDER_DIAGRAMS: &[(&str, &str)] = &[
    ("Graph", "graph-architecture.json"),
    ("Sequence", "valid-sequence.json"),
    ("StateMachine", "valid-state-machine.json"),
    ("Entities", "valid-entities.json"),
    ("Swimlane", "valid-swimlane.json"),
    ("GraphDelta", "valid-graph-delta.json"),
    ("BarChart", "valid-bar-chart.json"),
    ("LineChart", "valid-line-chart.json"),
    ("ScatterChart", "valid-scatter-chart.json"),
    ("RadarChart", "valid-radar-chart.json"),
    ("Waterfall", "valid-waterfall.json"),
    ("Funnel", "valid-funnel.json"),
    ("Gantt", "valid-gantt.json"),
    ("Quadrant", "valid-quadrant.json"),
    ("Treemap", "valid-treemap.json"),
    ("Sankey", "valid-sankey.json"),
    ("Venn", "valid-venn.json"),
    ("Loop", "valid-loop.json"),
    ("Layers", "valid-layers.json"),
    ("Journey", "valid-journey.json"),
    ("Fishbone", "valid-fishbone.json"),
    ("Timeline", "valid-timeline-time.json"),
    ("Tree", "valid-tree-nodes.json"),
    ("Kanban", "valid-kanban.json"),
    ("Heatmap", "valid-heatmap.json"),
];

const FIXTURE_MERMAID_SRC: &str = concat!(
    "flowchart LR\n",
    "    A[Engine Event] --> B{FenceLang}\n",
    "    B -->|json-render| C[Rune CPU Runtime]\n",
    "    B -->|mermaid| D[SVG + Raster]\n",
    "    B -->|html| E[Offscreen WKWebView]\n",
    "    B -->|model3d| F[wgpu render_png]\n",
);

const FIXTURE_OPENUI_SRC: &str = concat!(
    "root = Card([\n",
    "  Header(\"Release Readiness\", \"OpenUI Fence Snapshot\"),\n",
    "  StatRow([\n",
    "    Stat(\"Unit Tests\", \"80 / 80\"),\n",
    "    Stat(\"Overflows\", \"0\"),\n",
    "    Stat(\"Diagrams\", \"30 / 30\")\n",
    "  ])\n",
    "])\n",
);

fn decode_png_rgba(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG decode header failed: {e}"))?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG output buffer size overflow".to_owned())?;
    let mut buf = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG decode frame failed: {e}"))?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for c in raw.chunks_exact(3) {
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for c in raw.chunks_exact(2) {
                out.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        other => return Err(format!("Unsupported PNG color type {other:?}")),
    };
    Ok((info.width, info.height, rgba))
}

/// Verify an image is neither blank/uniform nor all-black (returns distinct quantized RGB count).
fn verify_non_blank(rgba: &[u8]) -> Result<usize, String> {
    if rgba.len() < 16 {
        return Err("image buffer too small".into());
    }
    let mut buckets = std::collections::HashSet::new();
    let step = (rgba.len() / 4 / 4096).max(1);
    for px in rgba.chunks_exact(4).step_by(step) {
        let key = ((px[0] >> 4) as u16) << 8 | ((px[1] >> 4) as u16) << 4 | ((px[2] >> 4) as u16);
        buckets.insert(key);
        if buckets.len() >= 64 {
            break;
        }
    }
    if buckets.len() <= 1 {
        return Err("image is completely uniform / blank".into());
    }
    Ok(buckets.len())
}

/// Compose a crisp grid contact sheet PNG from labeled `(title, png_bytes)` items.
fn write_contact_sheet(
    out_path: &Path,
    items: &[(&str, Vec<u8>)],
    cols: usize,
    cell_w: u32,
    cell_h: u32,
) -> Result<(), String> {
    let rows = items.len().div_ceil(cols);
    let pad = 16u32;
    let total_w = pad + (cell_w + pad) * (cols as u32);
    let total_h = pad + (cell_h + pad) * (rows as u32);
    let mut canvas = vec![0u8; (total_w * total_h * 4) as usize];
    // Warm paper background (#ece8e0)
    for px in canvas.chunks_exact_mut(4) {
        px.copy_from_slice(&[0xec, 0xe8, 0xe0, 0xff]);
    }

    for (idx, (_label, png_bytes)) in items.iter().enumerate() {
        let (sw, sh, src) = decode_png_rgba(png_bytes)?;
        if sw == 0 || sh == 0 {
            continue;
        }
        let col_i = (idx % cols) as u32;
        let row_i = (idx / cols) as u32;
        let ox = pad + col_i * (cell_w + pad);
        let oy = pad + row_i * (cell_h + pad);

        // White cell frame with 1px subtle border
        for y in 0..cell_h {
            for x in 0..cell_w {
                let dst_i = (((oy + y) * total_w + (ox + x)) * 4) as usize;
                let border = x == 0 || y == 0 || x + 1 == cell_w || y + 1 == cell_h;
                if border {
                    canvas[dst_i..dst_i + 4].copy_from_slice(&[0xd6, 0xd3, 0xd1, 0xff]);
                } else {
                    canvas[dst_i..dst_i + 4].copy_from_slice(&[0xfa, 0xf8, 0xf5, 0xff]);
                }
            }
        }

        // Aspect-preserving nearest/box fit inside cell with 8px inner margin
        let inner_w = cell_w.saturating_sub(16) as f32;
        let inner_h = cell_h.saturating_sub(16) as f32;
        let scale = (inner_w / sw as f32).min(inner_h / sh as f32).min(1.0);
        let dw = ((sw as f32 * scale).round() as u32).max(1);
        let dh = ((sh as f32 * scale).round() as u32).max(1);
        let dx0 = ox + (cell_w - dw) / 2;
        let dy0 = oy + (cell_h - dh) / 2;

        for dy in 0..dh {
            let sy = ((dy as f32 / scale) as u32).min(sh - 1);
            for dx in 0..dw {
                let sx = ((dx as f32 / scale) as u32).min(sw - 1);
                let si = ((sy * sw + sx) * 4) as usize;
                let di = (((dy0 + dy) * total_w + (dx0 + dx)) * 4) as usize;
                canvas[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
    }

    let encoded = rune::encode_png_rgba8(total_w, total_h, &canvas)
        .map_err(|e| format!("encode contact sheet failed: {e}"))?;
    std::fs::write(out_path, encoded).map_err(|e| format!("write {}: {e}", out_path.display()))
}

pub fn run_snap_diagrams(out_dir: &str) -> i32 {
    let out_root = Path::new(out_dir);
    let indiv_dir = Path::new("/tmp/gaps-diag-all");
    if let Err(e) = std::fs::create_dir_all(indiv_dir) {
        eprintln!("FAIL: mkdir {}: {e}", indiv_dir.display());
        return 1;
    }
    if let Err(e) = std::fs::create_dir_all(out_root) {
        eprintln!("FAIL: mkdir {}: {e}", out_root.display());
        return 1;
    }

    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace parent")
        .join("crates/surface/fixtures/json-render");

    let mut rendered: Vec<(&'static str, Vec<u8>)> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    // 1. All 25 json-render diagram kinds
    for &(kind, file_name) in JSON_RENDER_DIAGRAMS {
        let p = fixtures_dir.join(file_name);
        let raw = match std::fs::read_to_string(&p) {
            Ok(s) => s,
            Err(e) => {
                failures.push(format!("{kind}: read {} failed: {e}", p.display()));
                continue;
            }
        };
        match crate::snapshot::fence::render_fence_sync(FenceLang::JsonRender, &raw, 800, 1, false)
        {
            Ok((w, h, png)) => match decode_png_rgba(&png).and_then(|(_, _, rgba)| verify_non_blank(&rgba)) {
                Ok(colors) => {
                    let indiv = indiv_dir.join(format!("{}.png", kind.to_ascii_lowercase()));
                    let _ = std::fs::write(&indiv, &png);
                    println!("OK  json-render/{kind:<14} {w}x{h}  {} B  ({colors} colors)", png.len());
                    rendered.push((kind, png));
                }
                Err(e) => failures.push(format!("json-render/{kind}: {e}")),
            },
            Err(e) => failures.push(format!("json-render/{kind}: {e}")),
        }
    }

    // 2. Mermaid
    match crate::snapshot::fence::render_fence_sync(
        FenceLang::Mermaid,
        FIXTURE_MERMAID_SRC,
        800,
        2,
        false,
    ) {
        Ok((w, h, png)) => match decode_png_rgba(&png).and_then(|(_, _, rgba)| verify_non_blank(&rgba)) {
            Ok(colors) => {
                let _ = std::fs::write(indiv_dir.join("mermaid.png"), &png);
                println!("OK  fence/Mermaid             {w}x{h}  {} B  ({colors} colors)", png.len());
                rendered.push(("Mermaid", png));
            }
            Err(e) => failures.push(format!("fence/Mermaid: {e}")),
        },
        Err(e) => failures.push(format!("fence/Mermaid: {e}")),
    }

    // 3. OpenUI
    match crate::snapshot::fence::render_fence_sync(
        FenceLang::Openui,
        FIXTURE_OPENUI_SRC,
        800,
        2,
        false,
    ) {
        Ok((w, h, png)) => match decode_png_rgba(&png).and_then(|(_, _, rgba)| verify_non_blank(&rgba)) {
            Ok(colors) => {
                let _ = std::fs::write(indiv_dir.join("openui.png"), &png);
                println!("OK  fence/Openui              {w}x{h}  {} B  ({colors} colors)", png.len());
                rendered.push(("Openui", png));
            }
            Err(e) => failures.push(format!("fence/Openui: {e}")),
        },
        Err(e) => failures.push(format!("fence/Openui: {e}")),
    }

    // 4. Model3d (.scene3d with all 7 layers via three_d::render_png)
    let scene3d_str = serde_json::to_string(&build_all_layers_scene3d()).unwrap_or_default();
    match crate::snapshot::fence::render_fence_sync(FenceLang::Model3d, &scene3d_str, 800, 2, false)
    {
        Ok((w, h, png)) => match decode_png_rgba(&png).and_then(|(_, _, rgba)| verify_non_blank(&rgba)) {
            Ok(colors) => {
                let _ = std::fs::write(indiv_dir.join("model3d.png"), &png);
                println!("OK  fence/Model3d             {w}x{h}  {} B  ({colors} colors)", png.len());
                rendered.push(("Model3d", png));
            }
            Err(e) => failures.push(format!("fence/Model3d: {e}")),
        },
        Err(e) => failures.push(format!("fence/Model3d: {e}")),
    }

    // 5. Typst SVG -> PNG via snapshot::rasterize_svg_d4
    let light_bg = crate::theme::light().bg_page;
    let standalone_typst = crate::snapshot::standalone_svg(TYPST_PAGE_1_SVG, light_bg);
    match crate::snapshot::rasterize_svg_d4(&standalone_typst, 800, 2, light_bg) {
        Ok((w, h, png)) => match decode_png_rgba(&png).and_then(|(_, _, rgba)| verify_non_blank(&rgba)) {
            Ok(colors) => {
                let _ = std::fs::write(indiv_dir.join("typst.png"), &png);
                println!("OK  fence/Typst               {w}x{h}  {} B  ({colors} colors)", png.len());
                rendered.push(("Typst", png));
            }
            Err(e) => failures.push(format!("fence/Typst: {e}")),
        },
        Err(e) => failures.push(format!("fence/Typst: {e}")),
    }

    // 6. HTML via real macOS offscreen WKWebView (`crate::web::snapshot::snapshot_blocking_on_main`)
    let html_with_theme = crate::snapshot::inject_html_appearance_override(FIXTURE_ARTIFACT_HTML, false);
    let html_spec = crate::web::WebSpec {
        key: "snap:diag:html".into(),
        source: crate::web::WebSource::Html {
            html: html_with_theme,
            base_url: None,
        },
        height: crate::web::WebHeight::Content {
            min: 180.0,
            max: Some(600.0),
        },
        themed: true,
        sandbox: crate::web::WebSandbox::Artifact,
        transparent: false,
    };
    match crate::web::web_snapshot_blocking(&html_spec, 800.0, 2.0, 12.0) {
        Ok(png) => match decode_png_rgba(&png).and_then(|(w, h, rgba)| {
            verify_non_blank(&rgba).map(|c| (w, h, c))
        }) {
            Ok((w, h, colors)) => {
                let _ = std::fs::write(indiv_dir.join("html.png"), &png);
                let _ = std::fs::write(out_root.join("gaps-diag-html.png"), &png);
                println!("OK  fence/Html (WKWebView)    {w}x{h}  {} B  ({colors} colors)", png.len());
                rendered.push(("Html", png));
            }
            Err(e) => failures.push(format!("fence/Html: {e}")),
        },
        Err(e) => failures.push(format!("fence/Html: {e}")),
    }

    // Write 4 clean contact sheets covering all 30 diagram/fence kinds!
    let sheets: &[(&str, &[&str], usize, u32, u32)] = &[
        (
            "gaps-diag-1-graphs.png",
            &[
                "Graph",
                "Sequence",
                "StateMachine",
                "Entities",
                "Swimlane",
                "GraphDelta",
                "Tree",
                "Sankey",
            ],
            2,
            720,
            460,
        ),
        (
            "gaps-diag-2-charts.png",
            &[
                "BarChart",
                "LineChart",
                "ScatterChart",
                "RadarChart",
                "Waterfall",
                "Funnel",
                "Quadrant",
                "Heatmap",
            ],
            2,
            720,
            460,
        ),
        (
            "gaps-diag-3-process.png",
            &[
                "Gantt",
                "Treemap",
                "Venn",
                "Loop",
                "Layers",
                "Journey",
                "Fishbone",
                "Timeline",
                "Kanban",
            ],
            3,
            560,
            400,
        ),
        (
            "gaps-diag-4-fences.png",
            &["Mermaid", "Openui", "Html", "Model3d", "Typst"],
            2,
            720,
            460,
        ),
    ];

    for &(file_name, names, cols, cw, ch) in sheets {
        let mut items: Vec<(&str, Vec<u8>)> = Vec::new();
        for &n in names {
            if let Some((_, bytes)) = rendered.iter().find(|(k, _)| *k == n) {
                items.push((n, bytes.clone()));
            }
        }
        if !items.is_empty() {
            let path = out_root.join(file_name);
            if let Err(e) = write_contact_sheet(&path, &items, cols, cw, ch) {
                failures.push(format!("sheet {file_name}: {e}"));
            } else {
                println!("WROTE {} ({} panels)", path.display(), items.len());
            }
        }
    }

    println!(
        "\nSummary: {}/30 diagram kinds snapshotted cleanly, {} failures",
        rendered.len(),
        failures.len()
    );
    if !failures.is_empty() {
        for f in &failures {
            eprintln!("FAIL: {f}");
        }
        return 1;
    }
    0
}

#[cfg(test)]
mod pty_tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn real_local_pty_less_alt_screen_into_ghostty_term() {
        // Create a temporary text file and run real `/usr/bin/less` inside a real OS PTY,
        // capturing its live full-screen byte stream before exiting cleanly with `q`.
        let tmp = std::env::temp_dir().join("theuth-gaps-pty-less-fixture.txt");
        let body = (1..=40)
            .map(|i| format!("THEUTH_PTY_LINE_{i:02}: libghostty-vt alt-screen integration proof"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&tmp, &body).expect("write temp file");

        let py = r#"
import fcntl, os, pty, select, struct, subprocess, sys, termios, time

path = sys.argv[1]
master, slave = pty.openpty()
# Set PTY window size to 24x80
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
env = dict(os.environ)
env["TERM"] = "xterm-256color"
env["LESS"] = "-R"
proc = subprocess.Popen(
    ["/usr/bin/less", path],
    stdin=slave,
    stdout=slave,
    stderr=slave,
    env=env,
    close_fds=True,
)
os.close(slave)

chunks = []
deadline = time.monotonic() + 2.5
sent_quit = False
while time.monotonic() < deadline:
    r, _, _ = select.select([master], [], [], 0.08)
    if r:
        try:
            data = os.read(master, 8192)
        except OSError:
            break
        if not data:
            break
        chunks.append(data)
        joined = b"".join(chunks)
        if not sent_quit and b"THEUTH_PTY_LINE_01" in joined:
            # Capture the active alt-screen frame BEFORE sending `q` (which exits alt screen)
            sys.stdout.buffer.write(joined)
            sys.stdout.buffer.flush()
            os.write(master, b"q")
            sent_quit = True
            break
    elif proc.poll() is not None:
        break

try:
    proc.wait(timeout=1.0)
except subprocess.TimeoutExpired:
    proc.kill()
os.close(master)
"#;

        let out = Command::new("python3")
            .args(["-c", py, tmp.to_str().unwrap()])
            .output()
            .expect("spawn python3 local PTY runner");
        let _ = std::fs::remove_file(&tmp);
        assert!(
            out.status.success(),
            "local PTY runner failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.stdout.is_empty(),
            "expected non-empty live PTY bytes from /usr/bin/less"
        );

        let mut term = crate::term::Term::new(24, 80);
        term.feed(&out.stdout);
        assert!(
            term.alt_screen(),
            "real /usr/bin/less in xterm-256color PTY should enter alt screen"
        );
        let text = term.plain_text();
        assert!(
            text.contains("THEUTH_PTY_LINE_01"),
            "Term plain_text missing line 01: {text}"
        );
        assert!(
            text.contains("THEUTH_PTY_LINE_15"),
            "Term plain_text missing line 15: {text}"
        );

        // Verify live resize preserves terminal integrity without panic.
        term.resize(30, 100);
        assert!(term.alt_screen());
    }
}

