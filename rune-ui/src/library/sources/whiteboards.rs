//! Whiteboards library source (`components/library/sources/whiteboards.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use serde_json::json;

use crate::app::{Route, State};
use crate::composer::attach::{AttachKind, AttachRef};
use crate::composer_meta::money::now_ms;
use crate::library::router::{ViewHost, navigate_in_host, on_route_enter, parse_view_path};
use crate::library::sources::helpers::{set_source_error, set_source_loading, set_source_rows};
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};
use crate::panes::lib_panes::tile_of;
use crate::panes::lib_tiles::{encode_uri_component, tile_id};
use crate::panes::popout::open_popout;
use crate::panes::tiles::open::{open_surface_tile, talk_pane_to_keep};
use crate::panes::{DragPayload, DropEdge, PopoutTarget, TileKind, TileRecord};
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::wire::methods;
use crate::wire::types::{DocKind, DocSummary};

const SOURCE_ID: &str = "whiteboards";

pub struct WhiteboardsSource;
pub static SOURCE: WhiteboardsSource = WhiteboardsSource;

impl LibrarySource for WhiteboardsSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }

    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Whiteboard
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["whiteboards", "wb", "canvas"]
    }

    fn fetch(&self, s: &mut State) {
        set_source_loading(s, SOURCE_ID);
        s.whiteboard.list_loading = true;
        s.rpc.call::<methods::DocList>(
            (Some(DocKind::Whiteboard), Some(500)),
            move |s, res, _tx| match res {
                Ok(mut docs) => {
                    docs.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
                    s.whiteboard.list = docs.clone();
                    s.whiteboard.list_loaded = true;
                    s.whiteboard.list_loading = false;
                    let rows = docs.iter().map(doc_to_row).collect();
                    set_source_rows(s, SOURCE_ID, rows);
                }
                Err(err) => {
                    s.whiteboard.list_loading = false;
                    if err.code == crate::rpc::METHOD_NOT_FOUND_CODE {
                        set_source_rows(s, SOURCE_ID, Vec::new());
                    } else {
                        set_source_error(s, SOURCE_ID, err.message);
                    }
                }
            },
        );
    }

    fn execute_action(&self, s: &mut State, row: &LibraryRow, action: RowAction, tx: &mut Tx) {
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
            RowAction::Delete => delete_whiteboard(s, row.id.clone()),
            RowAction::Rename
            | RowAction::Pin(_)
            | RowAction::ArchiveToggle
            | RowAction::Custom { .. } => {}
        }
    }
}

fn doc_to_row(doc: &DocSummary) -> LibraryRow {
    let title = {
        let trimmed = doc.title.trim();
        if trimmed.is_empty() {
            "Untitled whiteboard".to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    let project = doc
        .project
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    let route_path = format!("/whiteboards/{}", encode_uri_component(&doc.id));
    let tile_props = json!({
        "boardId": doc.id,
        "id": doc.id,
        "path": route_path,
    });
    let drag_payload = DragPayload::Tile {
        kind: TileKind::Whiteboard,
        props: tile_props.clone(),
        key: Some(doc.id.clone()),
        title: title.clone(),
    };
    let attach_ref = AttachRef {
        kind: AttachKind::Whiteboard,
        id: doc.id.clone(),
        title: title.clone(),
        meta: String::new(),
    }
    .marker();

    let mut search_parts = vec![title.to_lowercase(), doc.id.to_lowercase()];
    if let Some(ref p) = project {
        search_parts.push(p.to_lowercase());
    }

    LibraryRow {
        key: format!("whiteboard:{}", doc.id),
        id: doc.id.clone(),
        item_type: LibraryItemType::Whiteboard,
        sub_type: None,
        title,
        subtitle: None,
        meta: None,
        project,
        updated_ms: doc.updated_ms.max(0) as u64,
        search_text: search_parts.join(" "),
        status_label: None,
        status_tone: None,
        pinned: false,
        route_path,
        tile_kind: Some(TileKind::Whiteboard),
        tile_props,
        drag_payload: Some(drag_payload),
        attach_ref: Some(attach_ref),
        can_popout: true,
        can_delete: true,
        thumbnail_b64: None,
        site: None,
        extra_actions: Vec::new(),
    }
}

fn delete_whiteboard(s: &mut State, doc_id: String) {
    s.whiteboard.list.retain(|d| d.id != doc_id);
    if let Some(entry) = s.library.items.by_source.get_mut(SOURCE_ID) {
        entry.rows.retain(|r| r.id != doc_id);
        s.library.items.revision = s.library.items.revision.wrapping_add(1);
    }

    s.rpc
        .call::<methods::DocDelete>((doc_id,), move |s, res, _tx| match res {
            Ok(()) => {
                push_toast(s, NoticeKind::Done, "Whiteboard deleted");
                SOURCE.fetch(s);
            }
            Err(err) => {
                push_toast(
                    s,
                    NoticeKind::Error,
                    format!("Failed to delete whiteboard: {}", err.message),
                );
                SOURCE.fetch(s);
            }
        });
}

fn attach_row(s: &mut State, row: &LibraryRow) {
    let parsed = row
        .attach_ref
        .as_deref()
        .and_then(AttachRef::parse_line)
        .unwrap_or_else(|| AttachRef {
            kind: AttachKind::Whiteboard,
            id: row.id.clone(),
            title: row.title.clone(),
            meta: String::new(),
        });
    s.attach.add_ref(parsed);
    push_toast(s, NoticeKind::Done, "Attached whiteboard to chat");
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
    let kind = row.tile_kind.unwrap_or(TileKind::Whiteboard);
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
    let kind = row.tile_kind.unwrap_or(TileKind::Whiteboard);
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
            id: format!("lib-whiteboards-{now}"),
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
