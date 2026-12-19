//! Live terminals + mesh machine launchers library source (`components/library/sources/terminals.ts`).
//! Owned by lane `library-sources-b`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

use rune::Tx;
use serde_json::json;

use crate::app::{Route, State};
use crate::composer::attach::{AttachKind, AttachRef};
use crate::composer_meta::money::now_ms;
use crate::library::router::{ViewHost, navigate_in_host, on_route_enter, parse_view_path};
use crate::library::sources::helpers::{set_source_error, set_source_loading, set_source_rows};
use crate::library::sources_registry::{
    LibraryItemType, LibraryRow, LibrarySource, LibrarySubType, RowAction, RowStatusTone,
};
use crate::panes::lib_panes::tile_of;
use crate::panes::lib_tiles::{encode_uri_component, tile_id};
use crate::panes::popout::open_popout;
use crate::panes::tiles::open::{open_surface_tile, talk_pane_to_keep};
use crate::panes::{DragPayload, DropEdge, PopoutTarget, TileKind, TileRecord};
use crate::sidebar::create_terminal::{
    format_terminal_error, fresh_shell_id, terminal_name, terminal_nodes,
};
use crate::sidebar::library_popover::UserTerminalItem;
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::wire::methods;
use crate::wire::types::TerminalOpener;

const SOURCE_ID: &str = "terminals";
const ACTION_END_SHELL: &str = "end_shell";

static SUB_TYPES: &[LibrarySubType] = &[
    LibrarySubType {
        value: "live",
        label: "Live",
    },
    LibrarySubType {
        value: "history",
        label: "History",
    },
    LibrarySubType {
        value: "node",
        label: "Machines",
    },
];

/// Remember first-seen timestamp per `<norm_engine>:<shell>` so live rows keep a stable recency
/// sort across refreshes (mirrors `liveFirstSeen` in `terminals.ts`).
fn live_first_seen() -> &'static Mutex<HashMap<String, u64>> {
    static MAP: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

pub struct TerminalsSource;
pub static SOURCE: TerminalsSource = TerminalsSource;

impl LibrarySource for TerminalsSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }

    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Terminal
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["terminals", "term", "shell", "pty"]
    }

    fn sub_types(&self) -> &'static [LibrarySubType] {
        SUB_TYPES
    }

    fn is_global(&self) -> bool {
        true
    }

    fn fetch(&self, s: &mut State) {
        set_source_loading(s, SOURCE_ID);
        s.viewers.terminals.list_loading = true;

        s.rpc
            .call::<methods::TerminalsList>((None,), move |s, res, _tx| match res {
                Ok(list) => {
                    s.viewers.terminals.live_terminals = list;
                    s.viewers.terminals.list_loaded = true;
                    s.viewers.terminals.list_loading = false;
                    let rows = build_rows(s);
                    set_source_rows(s, SOURCE_ID, rows);
                }
                Err(err) => {
                    s.viewers.terminals.list_loading = false;
                    let rows = build_rows(s);
                    if rows.is_empty() && err.code != crate::rpc::METHOD_NOT_FOUND_CODE {
                        set_source_error(s, SOURCE_ID, err.message);
                    } else {
                        set_source_rows(s, SOURCE_ID, rows);
                    }
                }
            });

        s.rpc
            .call::<methods::MeshStatus>((), move |s, res, _tx| {
                if let Ok(mesh) = res {
                    s.pickers.mesh = Some(mesh);
                    s.pickers.mesh_loaded = true;
                    let rows = build_rows(s);
                    set_source_rows(s, SOURCE_ID, rows);
                }
            });
    }

    fn execute_action(&self, s: &mut State, row: &LibraryRow, action: RowAction, tx: &mut Tx) {
        if row.sub_type.as_deref() == Some("node") {
            execute_node_action(s, row, action, tx);
            return;
        }

        match action {
            RowAction::Open => open_route(s, &row.route_path, tx),
            RowAction::OpenInPane(edge) => open_in_pane(s, row, edge, tx),
            RowAction::Popout => popout_row(s, row, tx),
            RowAction::AttachToChat => attach_row(s, row),
            RowAction::CopyLink => {
                let link = format!("theuth://{}", row.route_path.trim_start_matches('/'));
                tx.copy(link);
                push_toast(s, NoticeKind::Info, "Copied link");
            }
            RowAction::Delete => close_live_terminal(s, row),
            RowAction::Custom { ref id, .. } if id == ACTION_END_SHELL => {
                close_live_terminal(s, row);
            }
            RowAction::Rename
            | RowAction::Pin(_)
            | RowAction::ArchiveToggle
            | RowAction::Custom { .. } => {}
        }
    }
}

#[derive(Clone, Debug)]
struct MergedLiveTerminal {
    engine: String,
    shell: String,
    name: String,
    created_ms: u64,
    state: String,
    exit_code: Option<i32>,
    cwd: String,
    command: String,
    last_line: String,
}

fn norm_engine(raw: &str, self_id: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "local" || (!self_id.is_empty() && trimmed == self_id) {
        String::new()
    } else {
        trimmed.to_owned()
    }
}

fn build_rows(s: &State) -> Vec<LibraryRow> {
    let now = now_ms();
    let mesh = s.pickers.mesh.as_ref();
    let self_id = mesh.map(|m| m.self_id.as_str()).unwrap_or("");
    let local_name = mesh
        .map(|m| m.self_name.trim())
        .filter(|n| !n.is_empty())
        .unwrap_or("This machine")
        .to_owned();

    let mut peer_names: HashMap<String, String> = HashMap::new();
    if let Some(m) = mesh {
        for p in &m.peers {
            let label = if p.name.trim().is_empty() {
                p.id.chars().take(8).collect()
            } else {
                p.name.trim().to_owned()
            };
            peer_names.insert(p.id.clone(), label);
        }
    }

    let node_label_for = |eng: &str| -> String {
        if eng.is_empty() {
            local_name.clone()
        } else {
            peer_names
                .get(eng)
                .cloned()
                .unwrap_or_else(|| eng.to_owned())
        }
    };

    // Merge local `user_terminals` with owner-opened live terminals from `terminals_list`.
    let mut merged: BTreeMap<String, MergedLiveTerminal> = BTreeMap::new();

    for u in &s.sidebar.library.user_terminals {
        let eng = norm_engine(&u.engine, self_id);
        let dedup_key = format!("{eng}:{}", u.shell);
        merged.insert(
            dedup_key,
            MergedLiveTerminal {
                engine: eng,
                shell: u.shell.clone(),
                name: if u.name.trim().is_empty() {
                    u.shell.clone()
                } else {
                    u.name.trim().to_owned()
                },
                created_ms: u.created_ms,
                state: "running".to_owned(),
                exit_code: None,
                cwd: String::new(),
                command: String::new(),
                last_line: String::new(),
            },
        );
    }

    for t in &s.viewers.terminals.live_terminals {
        if !matches!(t.opener, TerminalOpener::Owner) {
            continue;
        }
        let eng = norm_engine(&t.engine, self_id);
        let dedup_key = format!("{eng}:{}", t.id);

        if let Some(existing) = merged.get_mut(&dedup_key) {
            existing.state = t.state.clone();
            existing.exit_code = t.exit_code;
            existing.cwd = t.cwd.clone();
            existing.command = t.command.clone();
            existing.last_line = t.last_line.clone();
            if existing.name == existing.shell
                && let Some(ref label) = t.name
                && !label.trim().is_empty()
            {
                existing.name = label.trim().to_owned();
            }
        } else {
            let seeded_ts = if t.secs > 0 {
                now.saturating_sub(t.secs.saturating_mul(1_000))
            } else {
                now
            };
            let created_ms = if let Ok(mut guard) = live_first_seen().lock() {
                *guard.entry(dedup_key.clone()).or_insert(seeded_ts)
            } else {
                seeded_ts
            };
            let display_name = t
                .name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if eng.is_empty() {
                        "Terminal".to_owned()
                    } else {
                        format!("Terminal · {}", node_label_for(&eng))
                    }
                });
            merged.insert(
                dedup_key,
                MergedLiveTerminal {
                    engine: eng,
                    shell: t.id.clone(),
                    name: display_name,
                    created_ms,
                    state: t.state.clone(),
                    exit_code: t.exit_code,
                    cwd: t.cwd.clone(),
                    command: t.command.clone(),
                    last_line: t.last_line.clone(),
                },
            );
        }
    }

    let mut live_items: Vec<MergedLiveTerminal> = merged.into_values().collect();
    live_items.sort_by(|a, b| b.created_ms.cmp(&a.created_ms));

    let mut rows: Vec<LibraryRow> = Vec::with_capacity(live_items.len() + 4);

    for item in live_items {
        let node_label = node_label_for(&item.engine);
        let route_engine = if item.engine.is_empty() {
            "local"
        } else {
            item.engine.as_str()
        };
        let route_path = format!(
            "/terminal/{}/{}?name={}",
            encode_uri_component(route_engine),
            encode_uri_component(&item.shell),
            encode_uri_component(&item.name)
        );
        let row_id = format!("{}:{}", item.engine, item.shell);
        let (status_label, status_tone) = live_status(&item.state, item.exit_code);
        let subtitle = {
            let line = item.last_line.trim();
            if !line.is_empty() {
                Some(line.to_owned())
            } else {
                let cwd = item.cwd.trim();
                if !cwd.is_empty() {
                    Some(cwd.to_owned())
                } else {
                    None
                }
            }
        };
        let meta = if !item.last_line.trim().is_empty() && !item.cwd.trim().is_empty() {
            Some(format!("{node_label} · {}", item.cwd.trim()))
        } else {
            Some(node_label.clone())
        };
        let tile_props = json!({
            "ptyId": item.shell,
            "id": item.shell,
            "shell": item.shell,
            "engine": item.engine,
            "name": item.name,
            "path": route_path,
            "subType": "live",
        });
        let drag_payload = DragPayload::Tile {
            kind: TileKind::Terminals,
            props: tile_props.clone(),
            key: Some(row_id.clone()),
            title: item.name.clone(),
        };
        let attach_id = if item.engine.is_empty() {
            item.shell.clone()
        } else {
            format!("{}/{}", item.engine, item.shell)
        };
        let attach_ref = AttachRef {
            kind: AttachKind::Terminal,
            id: attach_id,
            title: item.name.clone(),
            meta: node_label.clone(),
        }
        .marker();

        let search_text = [
            item.name.to_lowercase(),
            item.shell.to_lowercase(),
            node_label.to_lowercase(),
            item.cwd.to_lowercase(),
            item.command.to_lowercase(),
            status_label.to_lowercase(),
            "live".to_owned(),
        ]
        .join(" ");

        rows.push(LibraryRow {
            key: format!("terminal:live:{row_id}"),
            id: row_id,
            item_type: LibraryItemType::Terminal,
            sub_type: Some("live".to_owned()),
            title: item.name,
            subtitle,
            meta,
            project: None,
            updated_ms: item.created_ms,
            search_text,
            status_label: Some(status_label),
            status_tone,
            pinned: false,
            route_path,
            tile_kind: Some(TileKind::Terminals),
            tile_props,
            drag_payload: Some(drag_payload),
            attach_ref: Some(attach_ref),
            can_popout: true,
            can_delete: true,
            thumbnail_b64: None,
            site: None,
            extra_actions: vec![RowAction::Custom {
                id: ACTION_END_SHELL.to_owned(),
                label: "Close terminal".to_owned(),
                danger: true,
            }],
        });
    }

    // Machine launchers (`sub_type: "node"`).
    for node in terminal_nodes(mesh, now) {
        let title = format!("New terminal on {}", node.name);
        let subtitle = if node.reachable {
            Some("Launch shell".to_owned())
        } else {
            Some("Node offline".to_owned())
        };
        let meta = if !node.status.is_empty() {
            Some(node.status.clone())
        } else if node.reachable {
            Some("Launch shell".to_owned())
        } else {
            Some("unreachable".to_owned())
        };
        let status_label = if node.reachable {
            "reachable".to_owned()
        } else {
            "offline".to_owned()
        };
        let status_tone = if node.reachable {
            Some(RowStatusTone::Active)
        } else {
            Some(RowStatusTone::Warn)
        };
        let route_path = format!("/terminals?launch={}", encode_uri_component(&node.key_id));
        let tile_props = json!({
            "subType": "node",
            "nodeId": node.id,
            "nodeKey": node.key_id,
            "nodeName": node.name,
            "isLocal": node.is_local,
            "reachable": node.reachable,
            "path": route_path,
        });
        let search_text = [
            title.to_lowercase(),
            node.name.to_lowercase(),
            node.status.to_lowercase(),
            status_label.clone(),
            "node machine launch shell".to_owned(),
        ]
        .join(" ");

        rows.push(LibraryRow {
            key: format!("terminal:node:{}", node.key_id),
            id: node.key_id,
            item_type: LibraryItemType::Terminal,
            sub_type: Some("node".to_owned()),
            title,
            subtitle,
            meta,
            project: None,
            updated_ms: 0,
            search_text,
            status_label: Some(status_label),
            status_tone,
            pinned: false,
            route_path,
            tile_kind: Some(TileKind::Terminals),
            tile_props,
            drag_payload: None,
            attach_ref: None,
            can_popout: node.reachable,
            can_delete: false,
            thumbnail_b64: None,
            site: None,
            extra_actions: Vec::new(),
        });
    }

    rows
}

fn live_status(state: &str, exit_code: Option<i32>) -> (String, Option<RowStatusTone>) {
    let trimmed = state.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("running") {
        return ("Running".to_owned(), Some(RowStatusTone::Active));
    }
    match exit_code {
        Some(0) => ("Exited".to_owned(), Some(RowStatusTone::Info)),
        Some(code) => (format!("Exited ({code})"), Some(RowStatusTone::Error)),
        None => ("Exited".to_owned(), Some(RowStatusTone::Warn)),
    }
}

#[derive(Clone, Copy)]
enum SpawnTarget {
    Route,
    Pane(Option<DropEdge>),
    Popout,
}

fn execute_node_action(s: &mut State, row: &LibraryRow, action: RowAction, tx: &mut Tx) {
    let target = match action {
        RowAction::Open => SpawnTarget::Route,
        RowAction::OpenInPane(edge) => SpawnTarget::Pane(edge),
        RowAction::Popout => SpawnTarget::Popout,
        RowAction::CopyLink => {
            let link = format!("theuth://{}", row.route_path.trim_start_matches('/'));
            tx.copy(link);
            push_toast(s, NoticeKind::Info, "Copied link");
            return;
        }
        RowAction::AttachToChat
        | RowAction::Rename
        | RowAction::Pin(_)
        | RowAction::ArchiveToggle
        | RowAction::Delete
        | RowAction::Custom { .. } => return,
    };

    let reachable = row
        .tile_props
        .get("reachable")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if !reachable {
        push_toast(s, NoticeKind::Warn, "Node is offline or unreachable.");
        return;
    }

    let is_local = row
        .tile_props
        .get("isLocal")
        .and_then(|v| v.as_bool())
        .unwrap_or(row.id == "local");
    let node_id = row
        .tile_props
        .get("nodeId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let node_name = row
        .tile_props
        .get("nodeName")
        .and_then(|v| v.as_str())
        .unwrap_or("This machine")
        .to_owned();

    let engine_param = if is_local || node_id.is_empty() {
        None
    } else {
        Some(node_id)
    };
    let shell_id = fresh_shell_id();
    let display_name = terminal_name(&node_name, is_local, &s.sidebar.library.user_terminals);

    s.rpc.call::<methods::EngineShell>(
        (engine_param, Some(shell_id), None, None),
        move |s, res, tx| match res {
            Ok(shell) => {
                let self_id = s
                    .pickers
                    .mesh
                    .as_ref()
                    .map(|m| m.self_id.as_str())
                    .unwrap_or("");
                let eng = norm_engine(&shell.engine, self_id);
                let created_ms = now_ms();
                s.sidebar.library.user_terminals.push(UserTerminalItem {
                    shell: shell.shell.clone(),
                    engine: eng.clone(),
                    name: display_name.clone(),
                    created_ms,
                });

                let route_engine = if eng.is_empty() {
                    "local"
                } else {
                    eng.as_str()
                };
                let route_path = format!(
                    "/terminal/{}/{}?name={}",
                    encode_uri_component(route_engine),
                    encode_uri_component(&shell.shell),
                    encode_uri_component(&display_name)
                );
                let key = format!("{eng}:{}", shell.shell);
                let props = json!({
                    "ptyId": shell.shell,
                    "id": shell.shell,
                    "shell": shell.shell,
                    "engine": eng,
                    "name": display_name,
                    "path": route_path,
                    "subType": "live",
                });

                match target {
                    SpawnTarget::Route => open_route(s, &route_path, tx),
                    SpawnTarget::Pane(edge) => {
                        let host = host_session(s);
                        open_surface_tile(
                            s,
                            TileKind::Terminals,
                            &host,
                            Some(&key),
                            &display_name,
                            props,
                            edge,
                            tx,
                        );
                        if matches!(s.route, Route::NewChat | Route::View(_)) {
                            s.route = Route::Session(host);
                        }
                        let parsed = parse_view_path(&route_path);
                        on_route_enter(s, &parsed, tx);
                    }
                    SpawnTarget::Popout => {
                        if !crate::panes::lib_popout::can_popout() {
                            open_route(s, &route_path, tx);
                        } else {
                            let host = host_session(s);
                            let tid = tile_id(TileKind::Terminals, &host, Some(&key));
                            s.panes.tiles.insert(
                                tid.clone(),
                                TileRecord {
                                    id: tid.clone(),
                                    kind: TileKind::Terminals,
                                    host_session: host,
                                    key,
                                    title: display_name.clone(),
                                    subtitle: None,
                                    props,
                                    arrived_at_ms: created_ms as f64,
                                },
                            );
                            let parsed = parse_view_path(&route_path);
                            on_route_enter(s, &parsed, tx);
                            open_popout(s, PopoutTarget::Tile(tid), tx);
                            tx.instant();
                        }
                    }
                }
                SOURCE.fetch(s);
            }
            Err(err) => {
                push_toast(s, NoticeKind::Error, format_terminal_error(&err.message));
            }
        },
    );
}

fn close_live_terminal(s: &mut State, row: &LibraryRow) {
    let shell = row
        .tile_props
        .get("shell")
        .or_else(|| row.tile_props.get("ptyId"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    if shell.is_empty() {
        return;
    }
    let engine = row
        .tile_props
        .get("engine")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let self_id = s
        .pickers
        .mesh
        .as_ref()
        .map(|m| m.self_id.as_str())
        .unwrap_or("")
        .to_owned();

    // Optimistic removal from local & cached live lists.
    s.sidebar
        .library
        .user_terminals
        .retain(|u| !(u.shell == shell && norm_engine(&u.engine, &self_id) == engine));
    s.viewers
        .terminals
        .live_terminals
        .retain(|t| !(t.id == shell && norm_engine(&t.engine, &self_id) == engine));
    let rows = build_rows(s);
    set_source_rows(s, SOURCE_ID, rows);

    let engine_param = if engine.is_empty() {
        None
    } else {
        Some(engine)
    };
    s.rpc
        .call::<methods::ShellClose>((shell, engine_param), move |s, res, _tx| match res {
            Ok(()) => {
                push_toast(s, NoticeKind::Done, "Terminal closed");
                SOURCE.fetch(s);
            }
            Err(err) if is_already_gone(&err.message) => {
                SOURCE.fetch(s);
            }
            Err(err) => {
                push_toast(
                    s,
                    NoticeKind::Error,
                    format!("Failed to close terminal: {}", err.message),
                );
                SOURCE.fetch(s);
            }
        });
}

fn is_already_gone(msg: &str) -> bool {
    let lower = msg.to_lowercase();
    lower.contains("not found")
        || lower.contains("already closed")
        || lower.contains("no such")
        || lower.contains("closed")
}

fn attach_row(s: &mut State, row: &LibraryRow) {
    let parsed = row
        .attach_ref
        .as_deref()
        .and_then(AttachRef::parse_line)
        .unwrap_or_else(|| AttachRef {
            kind: AttachKind::Terminal,
            id: row.id.clone(),
            title: row.title.clone(),
            meta: row.meta.clone().unwrap_or_default(),
        });
    s.attach.add_ref(parsed);
    push_toast(s, NoticeKind::Done, "Attached terminal to chat");
}

fn host_session(s: &State) -> String {
    match &s.route {
        Route::Session(id) => id.clone(),
        Route::NewChat | Route::View(_) => talk_pane_to_keep(s)
            .or_else(|| s.panes.focused.clone())
            .unwrap_or_default(),
    }
}

fn open_route(s: &mut State, path: &str, tx: &mut Tx) {
    crate::library::origin::set_origin(s, "/library", "Library");
    if matches!(s.route, Route::Session(_))
        && let Some(focused) = s.panes.focused.as_deref()
        && let Some(tid) = tile_of(focused)
        && let Some(tile) = s.panes.tiles.get(tid)
        && tile.kind == TileKind::View
    {
        let host = ViewHost::Tile {
            tile_id: tile.id.clone(),
            host_session: tile.host_session.clone(),
            is_first_panel: false,
            tiled: true,
        };
        navigate_in_host(s, &host, path, tx);
        return;
    }
    crate::app::navigate_view(s, path, tx);
}

fn open_in_pane(s: &mut State, row: &LibraryRow, edge: Option<DropEdge>, tx: &mut Tx) {
    let host = host_session(s);
    let kind = row.tile_kind.unwrap_or(TileKind::Terminals);
    open_surface_tile(
        s,
        kind,
        &host,
        Some(&row.id),
        &row.title,
        row.tile_props.clone(),
        edge,
        tx,
    );
    if matches!(s.route, Route::NewChat | Route::View(_)) {
        s.route = Route::Session(host);
    }
    let parsed = parse_view_path(&row.route_path);
    on_route_enter(s, &parsed, tx);
}

fn popout_row(s: &mut State, row: &LibraryRow, tx: &mut Tx) {
    if !row.can_popout || !crate::panes::lib_popout::can_popout() {
        return;
    }
    let host = host_session(s);
    let kind = row.tile_kind.unwrap_or(TileKind::Terminals);
    let tid = tile_id(kind, &host, Some(&row.id));
    s.panes.tiles.insert(
        tid.clone(),
        TileRecord {
            id: tid.clone(),
            kind,
            host_session: host,
            key: row.id.clone(),
            title: row.title.clone(),
            subtitle: row.subtitle.clone(),
            props: row.tile_props.clone(),
            arrived_at_ms: now_ms() as f64,
        },
    );
    let parsed = parse_view_path(&row.route_path);
    on_route_enter(s, &parsed, tx);
    open_popout(s, PopoutTarget::Tile(tid), tx);
    tx.instant();
}

fn push_toast(s: &mut State, kind: NoticeKind, text: impl Into<String>) {
    let now = now_ms();
    push_notice(
        s,
        NoticeItem {
            id: format!("lib-terminals-{now}"),
            kind,
            text: text.into(),
            detail: None,
            created_ms: now,
            expires_ms: Some(now + 3_000),
            action_label: None,
            cancel_label: None,
        },
    );
}
