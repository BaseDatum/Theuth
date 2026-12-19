//! Notebook asks library source (`components/library/sources/asks.ts`).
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
use crate::panes::lib_tiles::encode_uri_component;
use crate::panes::tiles::open::{open_surface_tile, talk_pane_to_keep};
use crate::panes::{DragPayload, DropEdge, TileKind};
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::wire::methods;
use crate::wire::types::AskSummary;

const SOURCE_ID: &str = "asks";
const ACTION_OPEN_NOTEBOOK_PREFIX: &str = "open_notebook:";

pub struct AsksSource;
pub static SOURCE: AsksSource = AsksSource;

impl LibrarySource for AsksSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }

    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Ask
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["asks", "q"]
    }

    fn fetch(&self, s: &mut State) {
        set_source_loading(s, SOURCE_ID);
        s.rpc
            .call::<methods::NotebookAskList>((None,), move |s, res, _tx| match res {
                Ok(mut asks) => {
                    asks.sort_by(|a, b| b.created_ms.cmp(&a.created_ms));
                    let session_projects = session_project_map(s);
                    let notebook_titles = notebook_title_map(s);
                    let rows = asks
                        .iter()
                        .map(|a| ask_to_row(a, &session_projects, &notebook_titles))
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
            RowAction::CopyLink => {
                let link = format!("theuth://{}", row.route_path.trim_start_matches('/'));
                tx.copy(link);
                push_toast(s, NoticeKind::Info, "Copied link");
            }
            RowAction::Custom { ref id, .. } => {
                if let Some(nb_id) = id.strip_prefix(ACTION_OPEN_NOTEBOOK_PREFIX) {
                    let nb_path = format!("/notebooks/{}", encode_uri_component(nb_id));
                    open_route(s, &nb_path, tx);
                }
            }
            RowAction::Popout
            | RowAction::AttachToChat
            | RowAction::Rename
            | RowAction::Pin(_)
            | RowAction::ArchiveToggle
            | RowAction::Delete => {}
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

fn notebook_title_map(s: &State) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for nb in &s.viewers.notebooks.list {
        let title = nb.doc.title.trim();
        if !title.is_empty() {
            map.insert(nb.doc.id.clone(), title.to_owned());
        }
    }
    map
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn ask_to_row(
    a: &AskSummary,
    session_projects: &HashMap<String, String>,
    notebook_titles: &HashMap<String, String>,
) -> LibraryRow {
    let question = collapse_whitespace(&a.question);
    let title = if question.is_empty() {
        "Untitled ask".to_owned()
    } else {
        question
    };

    let scope_count = a.scope.len();
    let scope_meta = format!(
        "{scope_count} {}",
        if scope_count == 1 {
            "notebook"
        } else {
            "notebooks"
        }
    );

    let parent_names: Vec<String> = a
        .scope
        .iter()
        .filter_map(|nb_id| notebook_titles.get(nb_id).cloned())
        .collect();
    let subtitle = if parent_names.is_empty() {
        None
    } else {
        Some(parent_names.join(", "))
    };

    let project = session_projects.get(&a.session).cloned();
    let status_label = if a.done {
        "done".to_owned()
    } else {
        "running".to_owned()
    };
    let status_tone = if a.done {
        None
    } else {
        Some(RowStatusTone::Active)
    };

    // Route matches React `asks.ts` (`/ask/$session`) and `library/router.rs::LibraryRoute::AskSession`.
    let route_path = format!("/ask/{}", encode_uri_component(&a.session));
    let parent_notebook = a.scope.first().cloned();
    let tile_props = json!({
        "path": route_path,
        "session": a.session,
        "scope": a.scope,
        "notebookId": parent_notebook,
    });
    let drag_payload = DragPayload::View {
        path: route_path.clone(),
        title: title.clone(),
    };

    let mut extra_actions = Vec::new();
    if let Some(ref nb_id) = parent_notebook
        && a.scope.len() == 1
    {
        extra_actions.push(RowAction::Custom {
            id: format!("{ACTION_OPEN_NOTEBOOK_PREFIX}{nb_id}"),
            label: "Open parent notebook".to_owned(),
            danger: false,
        });
    }

    let mut search_parts = vec![
        title.to_lowercase(),
        a.session.to_lowercase(),
        status_label.clone(),
    ];
    for name in &parent_names {
        search_parts.push(name.to_lowercase());
    }
    if let Some(ref p) = project {
        search_parts.push(p.to_lowercase());
    }

    LibraryRow {
        key: format!("ask:{}", a.session),
        id: a.session.clone(),
        item_type: LibraryItemType::Ask,
        sub_type: None,
        title,
        subtitle,
        meta: Some(scope_meta),
        project,
        updated_ms: a.created_ms.max(0) as u64,
        search_text: search_parts.join(" "),
        status_label: Some(status_label),
        status_tone,
        pinned: false,
        route_path,
        tile_kind: Some(TileKind::View),
        tile_props,
        drag_payload: Some(drag_payload),
        attach_ref: None,
        can_popout: false,
        can_delete: false,
        thumbnail_b64: None,
        site: None,
        extra_actions,
    }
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

fn push_toast(s: &mut State, kind: NoticeKind, text: impl Into<String>) {
    let now = now_ms();
    push_notice(
        s,
        NoticeItem {
            id: format!("lib-asks-{now}"),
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
