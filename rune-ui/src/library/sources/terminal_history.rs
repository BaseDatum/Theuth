//! Terminal history library source (`components/library/sources/terminalHistory.ts`).
//! Owned by lane `library-sources-b`.

use std::collections::HashMap;

use rune::Tx;
use serde_json::json;

use crate::app::{Route, State};
use crate::composer_meta::money::now_ms;
use crate::library::router::{ViewHost, navigate_in_host, on_route_enter, parse_view_path};
use crate::library::sources::helpers::{set_source_error, set_source_loading, set_source_rows};
use crate::library::sources_registry::{
    LibraryItemType, LibraryRow, LibrarySource, RowAction, RowStatusTone,
};
use crate::panes::lib_panes::tile_of;
use crate::panes::lib_tiles::{encode_uri_component, tile_id};
use crate::panes::popout::open_popout;
use crate::panes::tiles::open::{open_surface_tile, talk_pane_to_keep};
use crate::panes::{DragPayload, DropEdge, PopoutTarget, TileKind, TileRecord};
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::wire::methods;
use crate::wire::types::{TerminalListFilter, TerminalRecord, TerminalState};

const SOURCE_ID: &str = "terminal-history";

pub struct TerminalHistorySource;
pub static SOURCE: TerminalHistorySource = TerminalHistorySource;

impl LibrarySource for TerminalHistorySource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }

    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Terminal
    }

    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    fn fetch(&self, s: &mut State) {
        set_source_loading(s, SOURCE_ID);
        let filter = TerminalListFilter {
            limit: Some(100),
            ..Default::default()
        };
        s.rpc
            .call::<methods::TerminalHistoryList>((filter,), move |s, res, _tx| match res {
                Ok(page) => {
                    s.viewers.terminals.history_records = page.records.clone();
                    let session_projects = session_project_map(s);
                    let rows = page
                        .records
                        .iter()
                        .map(|r| record_to_row(r, &session_projects))
                        .collect();
                    set_source_rows(s, SOURCE_ID, rows);
                }
                Err(err) => {
                    if err.code == crate::rpc::METHOD_NOT_FOUND_CODE {
                        set_source_rows(s, SOURCE_ID, Vec::new());
                    } else {
                        set_source_error(s, SOURCE_ID, err.message);
                    }
                }
            });
    }

    fn execute_action(&self, s: &mut State, row: &LibraryRow, action: RowAction, tx: &mut Tx) {
        match action {
            RowAction::Open => open_route(s, &row.route_path, tx),
            RowAction::OpenInPane(edge) => open_in_pane(s, row, edge, tx),
            RowAction::Popout => popout_row(s, row, tx),
            RowAction::CopyLink => {
                let link = format!("theuth://{}", row.route_path.trim_start_matches('/'));
                tx.copy(link);
                push_toast(s, NoticeKind::Info, "Copied link");
            }
            RowAction::Pin(pinned) => pin_record(s, row.id.clone(), pinned),
            RowAction::Delete => delete_record(s, row.id.clone()),
            RowAction::AttachToChat
            | RowAction::Rename
            | RowAction::ArchiveToggle
            | RowAction::Custom { .. } => {}
        }
    }
}

fn session_project_map(s: &State) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for sess in &s.sidebar.store.sessions {
        if let Some(ref p) = sess.project {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                map.insert(sess.id.clone(), trimmed.to_owned());
            }
        }
    }
    map
}

fn history_status(r: &TerminalRecord) -> (String, Option<RowStatusTone>) {
    match r.state {
        TerminalState::Running => ("Running".to_owned(), Some(RowStatusTone::Active)),
        TerminalState::Lost => ("Lost".to_owned(), Some(RowStatusTone::Warn)),
        TerminalState::Settled => {
            let label = r
                .exit
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| "Exited".to_owned());
            let tone = match r.exit_code {
                Some(0) => None,
                Some(_) => Some(RowStatusTone::Error),
                None => {
                    let lower = label.to_lowercase();
                    if lower.contains("kill") || lower.contains("timeout") || lower.contains("lost")
                    {
                        Some(RowStatusTone::Warn)
                    } else if lower == "exited 0" {
                        None
                    } else {
                        Some(RowStatusTone::Info)
                    }
                }
            };
            (label, tone)
        }
    }
}

fn record_to_row(
    r: &TerminalRecord,
    session_projects: &HashMap<String, String>,
) -> LibraryRow {
    let custom_name = r
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let cmd = r.command.trim();
    let title = custom_name
        .map(str::to_owned)
        .or_else(|| {
            if !cmd.is_empty() {
                Some(cmd.to_owned())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "Terminal".to_owned());
    let subtitle = if custom_name.is_some() && !cmd.is_empty() && Some(cmd) != custom_name {
        Some(cmd.to_owned())
    } else {
        None
    };

    let cwd = r
        .last_cwd
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| r.cwd.trim());
    let engine_label = {
        let e = r.engine.trim();
        if e.is_empty() { "local" } else { e }
    };
    let meta = if cwd.is_empty() {
        Some(engine_label.to_owned())
    } else {
        Some(format!("{cwd} · {engine_label}"))
    };

    let project = r
        .session_id
        .as_deref()
        .and_then(|sid| session_projects.get(sid).cloned());
    let updated_ms = if r.updated_ms > 0 {
        r.updated_ms as u64
    } else {
        r.started_ms.max(0) as u64
    };
    let (status_label, status_tone) = history_status(r);

    let route_path = format!("/terminals/{}", encode_uri_component(&r.id));
    let tile_props = json!({
        "path": route_path,
        "recordId": r.id,
    });
    let drag_payload = DragPayload::View {
        path: route_path.clone(),
        title: title.clone(),
    };

    let mut search_parts = vec![
        title.to_lowercase(),
        cmd.to_lowercase(),
        cwd.to_lowercase(),
        engine_label.to_lowercase(),
        status_label.to_lowercase(),
        r.id.to_lowercase(),
        "history".to_owned(),
    ];
    if let Some(ref p) = project {
        search_parts.push(p.to_lowercase());
    }
    if r.pinned {
        search_parts.push("pinned".to_owned());
    }

    LibraryRow {
        key: format!("terminal:history:{}", r.id),
        id: r.id.clone(),
        item_type: LibraryItemType::Terminal,
        sub_type: Some("history".to_owned()),
        title,
        subtitle,
        meta,
        project,
        updated_ms,
        search_text: search_parts.join(" "),
        status_label: Some(status_label),
        status_tone,
        pinned: r.pinned,
        route_path,
        tile_kind: Some(TileKind::View),
        tile_props,
        drag_payload: Some(drag_payload),
        attach_ref: None,
        can_popout: true,
        can_delete: true,
        thumbnail_b64: None,
        site: None,
        extra_actions: vec![RowAction::Pin(!r.pinned)],
    }
}

fn pin_record(s: &mut State, record_id: String, pinned: bool) {
    s.rpc.call::<methods::TerminalHistoryPin>(
        (record_id, pinned),
        move |s, res, _tx| match res {
            Ok(updated) => {
                if let Some(slot) = s
                    .viewers
                    .terminals
                    .history_records
                    .iter_mut()
                    .find(|r| r.id == updated.id)
                {
                    *slot = updated;
                }
                push_toast(
                    s,
                    NoticeKind::Done,
                    if pinned {
                        "Pinned terminal record"
                    } else {
                        "Unpinned terminal record"
                    },
                );
                SOURCE.fetch(s);
            }
            Err(err) => {
                push_toast(
                    s,
                    NoticeKind::Error,
                    format!("Failed to update pin: {}", err.message),
                );
            }
        },
    );
}

fn delete_record(s: &mut State, record_id: String) {
    s.viewers
        .terminals
        .history_records
        .retain(|r| r.id != record_id);
    if let Some(entry) = s.library.items.by_source.get_mut(SOURCE_ID) {
        entry.rows.retain(|r| r.id != record_id);
        s.library.items.revision = s.library.items.revision.wrapping_add(1);
    }

    s.rpc
        .call::<methods::TerminalHistoryDelete>((record_id,), move |s, res, _tx| match res {
            Ok(_) => {
                push_toast(s, NoticeKind::Done, "Terminal record deleted");
                SOURCE.fetch(s);
            }
            Err(err) => {
                push_toast(
                    s,
                    NoticeKind::Error,
                    format!("Failed to delete terminal record: {}", err.message),
                );
                SOURCE.fetch(s);
            }
        });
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
    let kind = row.tile_kind.unwrap_or(TileKind::View);
    open_surface_tile(
        s,
        kind,
        &host,
        Some(&row.route_path),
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
    let kind = row.tile_kind.unwrap_or(TileKind::View);
    let tid = tile_id(kind, &host, Some(&row.route_path));
    s.panes.tiles.insert(
        tid.clone(),
        TileRecord {
            id: tid.clone(),
            kind,
            host_session: host,
            key: row.route_path.clone(),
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
            id: format!("lib-term-history-{now}"),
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
