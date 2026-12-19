//! Headless inspection scene fixtures for Surface 2 (left sidebar).
//!
//! Registered in `crate::scenes::SCENES` as `sidebar-open`, `sidebar-open-dark`, and `sidebar-rail`.
//! Populates deterministic, zero-I/O fixture state for pixel-accurate headless snapshots.
//! Owned by the `sidebar-shell` lane.

use std::collections::BTreeMap;

use crate::app::State;
use crate::new_chat::pickers::{Lens, MAIN_ID, ProjectColorKey};
use crate::sidebar::app_sidebar::SIDEBAR_WIDTH_DEFAULT;
use crate::sidebar::library_popover::UserTerminalItem;
use crate::sidebar::rail::RailPopoverKind;
use crate::sidebar::session_menu::SessionMenuTarget;
use crate::sidebar::store::{LiveActivity, PendingCounts};
use crate::wire::types::{
    AgentCoverage, AgentInfo, AgentState, AgentStatus, AgentSummary, AttentionItem, AttentionKind,
    AttentionLane, Binding, Budget, ChildCost, CostBucket, CostScope, DeckPin, DeckSummary,
    DecksRuntimeState, DocKind, DocSummary, HubPref, LeaseState, MemoryMode, MeshStatus, Money,
    Peer, PeerPath, Project, ProjectStyle, Retention, RosterAgentFile, SessionActivity,
    SessionActivityState, SessionCost, SessionKind, SessionSummary, TokenTotals, WorkspaceEnvEntry,
};

/// Fixed wall clock for deterministic relative timestamps (`2025-10-15T16:00:00Z`).
const SCENE_NOW_MS: u64 = 1_760_544_000_000;

fn make_session(
    id: &str,
    title: &str,
    project: Option<&str>,
    updated_at: &str,
    running: bool,
    pinned: bool,
    archived: bool,
    parent: Option<&str>,
    name: Option<&str>,
) -> SessionSummary {
    SessionSummary {
        agent: None,
        archived,
        context_size: Some(200_000),
        created_at: updated_at.to_owned(),
        cwd: None,
        desk: None,
        effort: Some("medium".to_owned()),
        environments: Vec::new(),
        epoch: 1,
        finished_at: if running {
            None
        } else {
            Some(updated_at.to_owned())
        },
        harness_model: None,
        here: true,
        id: id.to_owned(),
        kind: SessionKind::Chat,
        memory: MemoryMode::Epochs,
        mesh_id: None,
        model: "anthropic/claude-sonnet-4-6".to_owned(),
        name: name.map(str::to_owned),
        notebook: None,
        observed: None,
        owner: String::new(),
        parent: parent.map(str::to_owned),
        pinned,
        project: project.map(str::to_owned),
        remote_engine: None,
        remote_parent: None,
        remote_parent_engine: None,
        remote_session: None,
        retention: Retention::Durable,
        running,
        stream_fork_seq: None,
        stream_of: None,
        tags: Vec::new(),
        title: title.to_owned(),
        updated_at: updated_at.to_owned(),
    }
}

fn make_roster_agent(
    name: &str,
    title: &str,
    status: AgentStatus,
    desk: Option<&str>,
    open_tasks: u32,
) -> AgentSummary {
    AgentSummary {
        desk: desk.map(str::to_owned),
        effective_limits: None,
        error: None,
        file: RosterAgentFile {
            body: String::new(),
            budget: Budget::None,
            capabilities: None,
            effort: None,
            environments: None,
            fallback: Vec::new(),
            isolated_memory: false,
            limits: None,
            mcp: None,
            memory: None,
            memory_effort: None,
            memory_model: None,
            model: Some("anthropic/claude-sonnet-4-6".to_owned()),
            name: name.to_owned(),
            never: None,
            paused: matches!(status, AgentStatus::Paused),
            profile: None,
            profiles: None,
            proposed_by: None,
            reports_to: "theuth".to_owned(),
            roles: None,
            runs_in: "any".to_owned(),
            streams: 1,
            suggestions: false,
            tail_high_bytes: None,
            tail_high_share: None,
            tail_low_bytes: None,
            tail_low_share: None,
            tail_mode: None,
            title: title.to_owned(),
            tools: None,
            tools_extra: None,
            view_bytes: None,
        },
        held_wakes: 0,
        isolated_memory: false,
        open_tasks,
        spent_month: 0.0,
        status,
        suspended: false,
        waiting_on: None,
    }
}

fn make_attention(
    id: &str,
    kind: AttentionKind,
    lane: AttentionLane,
    title: &str,
    session: Option<&str>,
    project: Option<&str>,
    at_ms: u64,
) -> AttentionItem {
    AttentionItem {
        actions: None,
        agent: None,
        alert: None,
        approval: None,
        ask: None,
        ask_line: None,
        asker: None,
        at_ms,
        blocks: if matches!(lane, AttentionLane::Stopped) {
            1
        } else {
            0
        },
        context: None,
        deadline_ms: None,
        decision: None,
        detail: None,
        effort: None,
        expires_ms: None,
        id: id.to_owned(),
        kind,
        lane: Some(lane),
        next_steps: Vec::new(),
        outcomes: None,
        packet: None,
        parent_session: None,
        path: Vec::new(),
        priority: None,
        project: project.map(str::to_owned),
        rank: 5,
        reasons: Vec::new(),
        risk: None,
        root_session: session.map(str::to_owned),
        score: 10,
        session: session.map(str::to_owned),
        session_live: matches!(lane, AttentionLane::Stopped),
        stop: None,
        summary: None,
        task: None,
        task_key: None,
        title: title.to_owned(),
        tool: None,
        turn: None,
        waiting_behind: None,
        waiting_since_ms: if matches!(lane, AttentionLane::Stopped) {
            Some(at_ms)
        } else {
            None
        },
        why_here: None,
    }
}

fn usd(nanos: &str) -> Money {
    Money {
        currency: "USD".to_owned(),
        nanos: nanos.to_owned(),
    }
}

fn bucket(nanos: &str, input: u64, output: u64, calls: u32) -> CostBucket {
    CostBucket {
        calls,
        dispatched: calls,
        estimated_for_unavailable: Vec::new(),
        returned: vec![usd(nanos)],
        tokens: TokenTotals {
            cache_read: input / 2,
            cache_write: 0,
            input,
            output,
            unknown_calls: 0,
        },
        unavailable: 0,
        unresolved: 0,
    }
}

fn seed_sidebar_fixtures(s: &mut State, open: bool, rail_enabled: bool) {
    crate::scenes::seed_connected_new_chat(s);

    s.sidebar.shell.open = open;
    s.sidebar.shell.rail_enabled = rail_enabled;
    s.sidebar.shell.width = SIDEBAR_WIDTH_DEFAULT;
    s.sidebar.shell.update_ready = true;
    s.sidebar.shell.app_version = "0.4.2".to_owned();
    crate::sidebar::sync_header_flags(s);

    s.sidebar.store.now_ms = SCENE_NOW_MS;
    s.pickers.now_ms = SCENE_NOW_MS;

    // ── Projects & Mineral Styles ──
    let projects = vec![
        Project {
            color: Some("ochre".to_owned()),
            created_ms: Some(1_750_000_000_000),
            description: Some("Core agent runtime and desktop client".to_owned()),
            icon: Some("Code".to_owned()),
            implicit: false,
            key: Some("T".to_owned()),
            metadata: BTreeMap::new(),
            name: "theuth".to_owned(),
            status: "active".to_owned(),
        },
        Project {
            color: Some("malachite".to_owned()),
            created_ms: Some(1_755_000_000_000),
            description: Some("Native Rust Rune UI port".to_owned()),
            icon: Some("Terminal".to_owned()),
            implicit: false,
            key: Some("R".to_owned()),
            metadata: BTreeMap::new(),
            name: "rune-port".to_owned(),
            status: "active".to_owned(),
        },
        Project {
            color: Some("lapis".to_owned()),
            created_ms: Some(1_758_000_000_000),
            description: Some("Benchmarks and design investigations".to_owned()),
            icon: Some("Book".to_owned()),
            implicit: false,
            key: Some("Q".to_owned()),
            metadata: BTreeMap::new(),
            name: "research".to_owned(),
            status: "active".to_owned(),
        },
    ];
    let mut styles = BTreeMap::new();
    for p in &projects {
        styles.insert(
            p.name.clone(),
            ProjectStyle {
                color: p.color.clone(),
                icon: p.icon.clone(),
                name: p.name.clone(),
            },
        );
    }
    s.pickers.projects = projects;
    s.pickers.projects_loaded = true;
    s.pickers.project_styles = styles;

    // ── Mesh (so EngineSwitcher renders "333" in sidebar header) ──
    s.pickers.mesh = Some(MeshStatus {
        docs_homes_on: true,
        lease: LeaseState {
            holder: Some("engine-local".to_owned()),
            reason: "elected".to_owned(),
            since_ms: SCENE_NOW_MS - 3_600_000,
        },
        mesh_name: Some("home-mesh".to_owned()),
        messaging_off: Vec::new(),
        nearby: true,
        peers: vec![Peer {
            addrs: vec!["192.168.1.42:9940".to_owned()],
            hub_pref: HubPref::Eligible,
            id: "engine-studio".to_owned(),
            last_seen_ms: SCENE_NOW_MS - 1_500,
            name: "studio".to_owned(),
            path: PeerPath::Lan,
            reachable: true,
            rtt_ms: Some(2),
            version: Some("0.4.2".to_owned()),
        }],
        quarantined: Vec::new(),
        relay: None,
        replica: None,
        self_class_override: None,
        self_hub_pref: HubPref::Eligible,
        self_id: "engine-local".to_owned(),
        self_name: "333".to_owned(),
        stats: Vec::new(),
        traffic: Vec::new(),
    });

    // ── Spaces / Lenses ──
    s.pickers.lenses = vec![
        Lens::main_lens(),
        Lens {
            id: "space-core".to_owned(),
            name: "Core".to_owned(),
            archived: false,
            projects: Some(vec!["rune-port".to_owned(), "theuth".to_owned()]),
            color: Some("ochre".to_owned()),
            icon: Some("Code".to_owned()),
        },
        Lens {
            id: "space-research".to_owned(),
            name: "Research".to_owned(),
            archived: false,
            projects: Some(vec!["research".to_owned(), "theuth".to_owned()]),
            color: Some("lapis".to_owned()),
            icon: Some("Book".to_owned()),
        },
        Lens {
            id: "space-legacy".to_owned(),
            name: "Legacy".to_owned(),
            archived: true,
            projects: Some(vec!["archive-app".to_owned()]),
            color: Some("slate".to_owned()),
            icon: Some("Archive".to_owned()),
        },
    ];
    s.pickers.active_lens_id = MAIN_ID.to_owned();
    s.sidebar.spaces.envs_by_space.insert(
        "space-core".to_owned(),
        vec![
            WorkspaceEnvEntry {
                env: "dev-box".to_owned(),
                mode: "on".to_owned(),
            },
            WorkspaceEnvEntry {
                env: "staging".to_owned(),
                mode: "available".to_owned(),
            },
        ],
    );

    // ── Sessions (Active, Pinned, Multi-project, Ungrouped, Archived, Subagents) ──
    s.sidebar.store.loading = false;
    s.sidebar.store.error = None;
    s.sidebar.store.sessions = vec![
        make_session(
            "sess-01",
            "Port desktop left sidebar to Rune",
            Some("theuth"),
            "2025-10-15T15:58:00Z",
            true,
            false,
            false,
            None,
            None,
        ),
        make_session(
            "sub-01a",
            "Inspect sidebar layout tokens",
            Some("theuth"),
            "2025-10-15T15:57:00Z",
            true,
            false,
            false,
            Some("sess-01"),
            Some("researcher"),
        ),
        make_session(
            "sub-01b",
            "Verify Rune El API signatures",
            Some("theuth"),
            "2025-10-15T15:54:00Z",
            false,
            false,
            false,
            Some("sess-01"),
            Some("verifier"),
        ),
        make_session(
            "sess-02",
            "Audit virtual_rows scroll anchoring",
            Some("rune-port"),
            "2025-10-15T15:55:00Z",
            true,
            false,
            false,
            None,
            None,
        ),
        make_session(
            "sess-03",
            "Wire subscribe_events reducer for store",
            Some("theuth"),
            "2025-10-15T15:40:00Z",
            false,
            false,
            false,
            None,
            None,
        ),
        make_session(
            "sess-03b",
            "Regenerate Lucide icon pack from source",
            Some("rune-port"),
            "2025-10-15T15:25:00Z",
            false,
            false,
            false,
            None,
            None,
        ),
        make_session(
            "sess-04",
            "Surface 2 parity checklist",
            Some("theuth"),
            "2025-10-15T10:20:00Z",
            false,
            true,
            false,
            None,
            None,
        ),
        make_session(
            "sess-05",
            "Liquid glass vibrancy tokens",
            Some("rune-port"),
            "2025-10-15T09:30:00Z",
            false,
            true,
            false,
            None,
            None,
        ),
        make_session(
            "sess-06",
            "Fix macOS traffic-light header clearance",
            Some("theuth"),
            "2025-10-15T11:10:00Z",
            false,
            false,
            false,
            None,
            None,
        ),
        make_session(
            "sess-07",
            "Compare Tauri vs Rune font metrics",
            Some("rune-port"),
            "2025-10-14T19:45:00Z",
            false,
            false,
            false,
            None,
            None,
        ),
        make_session(
            "sess-08",
            "Benchmark glyph atlas cache hit rate",
            Some("research"),
            "2025-10-14T10:15:00Z",
            false,
            false,
            false,
            None,
            None,
        ),
        make_session(
            "sess-09",
            "Survey mineral colour contrast ratios",
            Some("research"),
            "2025-10-11T16:00:00Z",
            false,
            false,
            false,
            None,
            None,
        ),
        make_session(
            "sess-10",
            "Quick regex for OpenRPC schemas",
            None,
            "2025-10-15T11:30:00Z",
            false,
            false,
            false,
            None,
            None,
        ),
        make_session(
            "sess-11",
            "Draft release notes for v0.4",
            None,
            "2025-10-13T09:00:00Z",
            false,
            false,
            false,
            None,
            None,
        ),
        make_session(
            "sess-12",
            "Legacy CSS sidebar prototype",
            Some("theuth"),
            "2025-10-01T12:00:00Z",
            false,
            false,
            true,
            None,
            None,
        ),
    ];

    // ── Live Activity, Pending Counts, Unread ──
    s.sidebar
        .store
        .activities
        .insert("sess-01".to_owned(), LiveActivity::Streaming);
    s.sidebar
        .store
        .activities
        .insert("sess-02".to_owned(), LiveActivity::Thinking);
    s.sidebar
        .store
        .activities
        .insert("sess-03".to_owned(), LiveActivity::Waiting);

    s.sidebar.store.pending.insert(
        "sess-01".to_owned(),
        PendingCounts {
            jobs: 1,
            ptys: 1,
            reminders: 0,
            approvals: 0,
            asks: 1,
        },
    );
    s.sidebar.store.pending.insert(
        "sess-03".to_owned(),
        PendingCounts {
            jobs: 0,
            ptys: 0,
            reminders: 1,
            approvals: 1,
            asks: 0,
        },
    );

    s.sidebar.store.unread.insert("sess-03".to_owned());
    s.sidebar.store.unread.insert("sess-04".to_owned());
    s.sidebar.store.unread.insert("sess-10".to_owned());

    // ── Expanded Subagent Tree on `sess-01` ──
    s.sidebar.tree.expanded_roots.insert("sess-01".to_owned());
    s.sidebar.tree.agents_by_root.insert(
        "sess-01".to_owned(),
        vec![
            AgentInfo {
                activity: SessionActivity {
                    activity: SessionActivityState::Running,
                    asks: None,
                    children: 0,
                    jobs: 1,
                    last_active: Some("2025-10-15T15:58:00Z".to_owned()),
                    live: true,
                    ptys: 0,
                    state: AgentState::Running,
                    turn_started_at: Some("2025-10-15T15:57:00Z".to_owned()),
                    waiting_on: Vec::new(),
                    waiting_since_ms: None,
                    working_children: 0,
                },
                agent: None,
                cap: None,
                depth: 1,
                finished_at: None,
                id: "sub-01a".to_owned(),
                kind: SessionKind::Chat,
                last: "Mapping Tailwind spacing tokens from AppSidebar.tsx".to_owned(),
                model: "anthropic/claude-sonnet-4-6".to_owned(),
                name: "researcher".to_owned(),
                observed: None,
                parent: "sess-01".to_owned(),
                project: Some("theuth".to_owned()),
                retention: Retention::Durable,
                started_at: Some("2025-10-15T15:57:00Z".to_owned()),
                state: AgentState::Running,
                stream_fork_seq: None,
            },
            AgentInfo {
                activity: SessionActivity {
                    activity: SessionActivityState::Idle,
                    asks: None,
                    children: 0,
                    jobs: 0,
                    last_active: Some("2025-10-15T15:54:00Z".to_owned()),
                    live: false,
                    ptys: 0,
                    state: AgentState::Idle,
                    turn_started_at: None,
                    waiting_on: Vec::new(),
                    waiting_since_ms: None,
                    working_children: 0,
                },
                agent: None,
                cap: None,
                depth: 1,
                finished_at: Some("2025-10-15T15:54:00Z".to_owned()),
                id: "sub-01b".to_owned(),
                kind: SessionKind::Chat,
                last: "Confirmed all frozen Surface 2 module signatures".to_owned(),
                model: "openai/o4-mini".to_owned(),
                name: "verifier".to_owned(),
                observed: None,
                parent: "sess-01".to_owned(),
                project: Some("theuth".to_owned()),
                retention: Retention::Durable,
                started_at: None,
                state: AgentState::Idle,
                stream_fork_seq: None,
            },
        ],
    );
    s.sidebar.tree.costs_by_root.insert(
        "sess-01".to_owned(),
        SessionCost {
            children: vec![
                ChildCost {
                    deleted: false,
                    name: Some("researcher".to_owned()),
                    scope: CostScope::Native,
                    session: "sub-01a".to_owned(),
                    total: bucket("42000000", 14_200, 1_800, 3),
                },
                ChildCost {
                    deleted: false,
                    name: Some("verifier".to_owned()),
                    scope: CostScope::Native,
                    session: "sub-01b".to_owned(),
                    total: bucket("18000000", 8_400, 950, 2),
                },
            ],
            delta_suspected: false,
            descendants: bucket("60000000", 22_600, 2_750, 5),
            direct: bucket("125000000", 48_000, 5_100, 6),
            history_coverage: AgentCoverage::Complete,
            remote_meter_gaps: 0,
            remote_tokens: Vec::new(),
            revision: 1,
            scope: CostScope::Native,
            session: "sess-01".to_owned(),
            total: bucket("185000000", 70_600, 7_850, 11),
        },
    );

    // ── Attention Items (2 Stopped -> AttentionBadge shows "2"; 1 Digest ignored) ──
    s.sidebar.store.attention = vec![
        make_attention(
            "approval:apr-01",
            AttentionKind::Approval,
            AttentionLane::Stopped,
            "Allow shell command in rune-port",
            Some("sess-03"),
            Some("theuth"),
            SCENE_NOW_MS - 300_000,
        ),
        make_attention(
            "ask:ask-01",
            AttentionKind::Ask,
            AttentionLane::Stopped,
            "Confirm default sidebar width cap",
            Some("sess-01"),
            Some("theuth"),
            SCENE_NOW_MS - 120_000,
        ),
        make_attention(
            "finished:sess-06:4",
            AttentionKind::Finished,
            AttentionLane::Digest,
            "Fixed macOS traffic-light clearance",
            Some("sess-06"),
            Some("theuth"),
            SCENE_NOW_MS - 600_000,
        ),
    ];

    // ── Roster Agent Desks ──
    s.sidebar.desks.agents = vec![
        make_roster_agent(
            "theuth",
            "Theuth",
            AgentStatus::Working,
            Some("desk-theuth"),
            2,
        ),
        make_roster_agent(
            "scribe",
            "Scribe",
            AgentStatus::Blocked,
            Some("desk-scribe"),
            1,
        ),
        make_roster_agent("scout", "Scout", AgentStatus::Idle, None, 0),
    ];

    // ── Pinned Decks ──
    s.sidebar.desks.decks = vec![
        DeckSummary {
            active_rev: Some(4),
            description: "Build status and live port metrics".to_owned(),
            home_engine_id: None,
            id: "deck-release".to_owned(),
            pending_rev: None,
            pin: Some(DeckPin {
                color: Some("malachite".to_owned()),
                icon: "Activity".to_owned(),
                label: Some("Release Health".to_owned()),
                order: 0,
            }),
            project: Some("rune-port".to_owned()),
            section_count: 4,
            session_id: "sess-deck-01".to_owned(),
            stale: false,
            state: DecksRuntimeState::Streaming,
            title: "Release Health".to_owned(),
            trusted: true,
            updated_ms: (SCENE_NOW_MS - 60_000) as i64,
        },
        DeckSummary {
            active_rev: Some(2),
            description: "Morning synthesis across projects".to_owned(),
            home_engine_id: None,
            id: "deck-brief".to_owned(),
            pending_rev: None,
            pin: Some(DeckPin {
                color: Some("ochre".to_owned()),
                icon: "Sparkles".to_owned(),
                label: Some("Daily Brief".to_owned()),
                order: 1,
            }),
            project: Some("theuth".to_owned()),
            section_count: 3,
            session_id: "sess-deck-02".to_owned(),
            stale: false,
            state: DecksRuntimeState::ScheduledIdle,
            title: "Daily Brief".to_owned(),
            trusted: true,
            updated_ms: (SCENE_NOW_MS - 3_600_000) as i64,
        },
    ];

    // ── Library Docs & Recent Terminals ──
    s.sidebar.library.docs = vec![
        DocSummary {
            binding: Binding::Note,
            bytes: 4_820,
            created_ms: (SCENE_NOW_MS - 7_200_000) as i64,
            id: "doc-note-01".to_owned(),
            kind: DocKind::Note,
            project: Some("rune-port".to_owned()),
            title: "Surface 2 Integration Notes".to_owned(),
            updated_ms: (SCENE_NOW_MS - 300_000) as i64,
        },
        DocSummary {
            binding: Binding::Whiteboard,
            bytes: 12_400,
            created_ms: (SCENE_NOW_MS - 86_400_000) as i64,
            id: "doc-wb-01".to_owned(),
            kind: DocKind::Whiteboard,
            project: Some("theuth".to_owned()),
            title: "Sidebar Layout & Popover Flows".to_owned(),
            updated_ms: (SCENE_NOW_MS - 1_800_000) as i64,
        },
        DocSummary {
            binding: Binding::Note,
            bytes: 2_140,
            created_ms: (SCENE_NOW_MS - 172_800_000) as i64,
            id: "doc-note-02".to_owned(),
            kind: DocKind::Note,
            project: Some("research".to_owned()),
            title: "Mineral Palette Contrast Audit".to_owned(),
            updated_ms: (SCENE_NOW_MS - 18_000_000) as i64,
        },
    ];
    s.sidebar.library.user_terminals = vec![UserTerminalItem {
        shell: "/bin/zsh".to_owned(),
        engine: "local".to_owned(),
        name: "rune-ui build".to_owned(),
        created_ms: SCENE_NOW_MS - 900_000,
    }];

    // Build virtualized rows so `session_list` renders immediately on frame 1.
    crate::sidebar::store::rebuild_rows(s);
}

/// Light-mode desktop scene with the expanded left sidebar populated with sample sessions,
/// projects, active/running + pinned rows, an expanded subagent tree, desks, pinned decks,
/// spaces, attention count, and archived bucket.
pub fn scene_sidebar_open(s: &mut State) {
    seed_sidebar_fixtures(s, true, true);
}

/// Dark-mode counterpart of `scene_sidebar_open`.
pub fn scene_sidebar_open_dark(s: &mut State) {
    seed_sidebar_fixtures(s, true, true);
}

/// Light-mode desktop scene with the sidebar collapsed into the 56 pt icon rail.
pub fn scene_sidebar_rail(s: &mut State) {
    seed_sidebar_fixtures(s, false, true);
}

/// Expanded sidebar with multi-selection active and `SelectBar` visible at the bottom.
pub fn scene_sidebar_select_bar(s: &mut State) {
    seed_sidebar_fixtures(s, true, true);
    s.sidebar.list.selected_ids.insert("sess-04".to_owned());
    s.sidebar.list.selected_ids.insert("sess-06".to_owned());
    s.sidebar.list.selected_ids.insert("sess-10".to_owned());
    s.sidebar.list.anchor_id = Some("sess-04".to_owned());
}

/// Expanded sidebar with `SessionMenu` context dropdown open for the top active session.
pub fn scene_sidebar_session_menu(s: &mut State) {
    seed_sidebar_fixtures(s, true, true);
    s.sidebar.menu.open_target = Some(SessionMenuTarget {
        session_id: "sess-01".to_owned(),
        anchor_key: "sidebar/menu-btn/active:sess-01".to_owned(),
        pointer_rect: None,
    });
}

/// Collapsed 56 pt icon rail with the `Active` section popover open beside the rail.
pub fn scene_sidebar_rail_popover(s: &mut State) {
    seed_sidebar_fixtures(s, false, true);
    s.sidebar.rail.open_popover = Some(RailPopoverKind::Active);
    s.sidebar.rail.pinned_open = true;
}

/// Expanded sidebar with the `LibraryPopover` open showing New actions and recent items.
pub fn scene_sidebar_library(s: &mut State) {
    seed_sidebar_fixtures(s, true, true);
    s.sidebar.library.open = true;
}

/// Expanded sidebar with the `Spaces` (Workspace switcher) popover open (light, Main active).
pub fn scene_sidebar_spaces(s: &mut State) {
    seed_sidebar_fixtures(s, true, true);
    s.sidebar.spaces.popover_open = true;
}

/// Dark-mode expanded sidebar with `Core` active (coloured dot on Spaces row + `Edit Core…` footer)
/// and the `Spaces` popover open.
pub fn scene_sidebar_spaces_dark(s: &mut State) {
    seed_sidebar_fixtures(s, true, true);
    s.pickers.active_lens_id = "space-core".to_owned();
    crate::sidebar::store::rebuild_rows(s);
    s.sidebar.spaces.popover_open = true;
}

/// Expanded sidebar with `SpaceEditorDialog` open in Edit mode for `Core` (name, icon, colour,
/// project multi-select with shared-space badges, and the Environments section).
pub fn scene_sidebar_spaces_editor(s: &mut State) {
    seed_sidebar_fixtures(s, true, true);
    s.pickers.active_lens_id = "space-core".to_owned();
    crate::sidebar::store::rebuild_rows(s);

    let envs = s
        .sidebar
        .spaces
        .envs_by_space
        .get("space-core")
        .cloned()
        .unwrap_or_default();
    let sp = &mut s.sidebar.spaces;
    sp.editor_open = true;
    sp.editor_id = Some("space-core".to_owned());
    sp.editor_name.replace_text("Core");
    sp.editor_color = Some(ProjectColorKey::Ochre);
    sp.editor_icon = Some("Code".to_owned());
    sp.editor_projects = ["rune-port".to_owned(), "theuth".to_owned()]
        .into_iter()
        .collect();
    sp.editor_project_filter.replace_text("");
    sp.editor_envs = envs;
    sp.editor_envs_loading = false;
    sp.editor_env_input.replace_text("");
    sp.editor_env_mode = "on".to_owned();
    sp.editor_env_busy = false;
    sp.editor_env_error = None;
    sp.editor_error = None;
    sp.editor_busy = false;
}

/// Collapsed 56 pt icon rail with `Core` active (top-right colour dot on Eye rail icon)
/// and the `Spaces` popover open beside the rail.
pub fn scene_sidebar_spaces_rail(s: &mut State) {
    seed_sidebar_fixtures(s, false, true);
    s.pickers.active_lens_id = "space-core".to_owned();
    crate::sidebar::store::rebuild_rows(s);
    s.sidebar.spaces.popover_open = true;
}
