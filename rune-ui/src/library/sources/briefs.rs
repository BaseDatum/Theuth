//! Meeting briefs library source (`components/library/sources/briefs.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use serde_json::json;

use crate::app::{Route, State};
use crate::composer_meta::money::now_ms;
use crate::library::router::{ViewHost, navigate_in_host, on_route_enter, parse_view_path};
use crate::library::sources::helpers::{set_source_error, set_source_loading, set_source_rows};
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};
use crate::panes::lib_panes::tile_of;
use crate::panes::lib_tiles::encode_uri_component;
use crate::panes::tiles::open::{open_surface_tile, talk_pane_to_keep};
use crate::panes::{DragPayload, DropEdge, TileKind};
use crate::session::describe::parse_rfc3339_ms;
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::wire::methods;
use crate::wire::types::CachedBrief;

const SOURCE_ID: &str = "briefs";
const ACTION_OPEN_MEETING_PREFIX: &str = "open_source_meeting:";
const ACTION_OPEN_SESSION_PREFIX: &str = "open_source_session:";

pub struct BriefsSource;
pub static SOURCE: BriefsSource = BriefsSource;

impl LibrarySource for BriefsSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }

    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Brief
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["briefs", "brief"]
    }

    fn is_global(&self) -> bool {
        true
    }

    fn fetch(&self, s: &mut State) {
        set_source_loading(s, SOURCE_ID);
        s.rpc
            .call::<methods::BriefList>((None, Some(50)), move |s, res, _tx| match res {
                Ok(mut briefs) => {
                    briefs.sort_by(|a, b| brief_updated_ms(b).cmp(&brief_updated_ms(a)));
                    let rows = briefs.iter().map(brief_to_row).collect();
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
            RowAction::Delete => delete_brief(s, row.id.clone()),
            RowAction::Custom { ref id, .. } => {
                if let Some(mid) = id.strip_prefix(ACTION_OPEN_MEETING_PREFIX) {
                    let path = format!("/meetings/{}", encode_uri_component(mid));
                    open_route(s, &path, tx);
                } else if let Some(sid) = id.strip_prefix(ACTION_OPEN_SESSION_PREFIX) {
                    crate::app::navigate(s, Route::Session(sid.to_owned()), tx);
                }
            }
            RowAction::Popout
            | RowAction::AttachToChat
            | RowAction::Rename
            | RowAction::Pin(_)
            | RowAction::ArchiveToggle => {}
        }
    }
}

fn brief_updated_ms(b: &CachedBrief) -> u64 {
    parse_rfc3339_ms(&b.updated_at)
        .or_else(|| parse_rfc3339_ms(&b.created_at))
        .unwrap_or(0)
}

fn source_label(source: &str) -> Option<&'static str> {
    let trimmed = source.trim();
    if trimmed.starts_with("meeting:") {
        Some("from meeting")
    } else if trimmed.starts_with("session:") {
        Some("from chat")
    } else if trimmed == "user" {
        Some("user")
    } else {
        None
    }
}

fn brief_to_row(b: &CachedBrief) -> LibraryRow {
    let title = {
        let t = b.title.trim();
        if !t.is_empty() {
            t.to_owned()
        } else {
            b.aliases
                .first()
                .map(|a| a.trim())
                .filter(|a| !a.is_empty())
                .unwrap_or("Untitled brief")
                .to_owned()
        }
    };

    let preview = b
        .bullets
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut meta_parts = Vec::new();
    if b.uses > 0 {
        meta_parts.push(format!("used {}x", b.uses));
    }
    if let Some(src_lbl) = source_label(&b.source) {
        meta_parts.push(src_lbl.to_owned());
    }
    let meta = if meta_parts.is_empty() {
        None
    } else {
        Some(meta_parts.join(" · "))
    };

    let source_trimmed = b.source.trim();
    let sub_type = if source_trimmed.is_empty() {
        None
    } else {
        Some(source_trimmed.to_owned())
    };

    let route_path = format!("/meetings/briefs?id={}", encode_uri_component(&b.id));
    let source_meeting = source_trimmed
        .strip_prefix("meeting:")
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let source_session = source_trimmed
        .strip_prefix("session:")
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let tile_props = json!({
        "path": route_path,
        "briefId": b.id,
        "source": b.source,
        "sourceMeetingId": source_meeting,
        "sourceSessionId": source_session,
    });
    let drag_payload = DragPayload::View {
        path: route_path.clone(),
        title: title.clone(),
    };

    let mut extra_actions = Vec::new();
    if let Some(ref mid) = source_meeting {
        extra_actions.push(RowAction::Custom {
            id: format!("{ACTION_OPEN_MEETING_PREFIX}{mid}"),
            label: "Open source meeting".to_owned(),
            danger: false,
        });
    } else if let Some(ref sid) = source_session {
        extra_actions.push(RowAction::Custom {
            id: format!("{ACTION_OPEN_SESSION_PREFIX}{sid}"),
            label: "Open source chat".to_owned(),
            danger: false,
        });
    }

    let mut search_parts = vec![
        title.to_lowercase(),
        source_trimmed.to_lowercase(),
        b.id.to_lowercase(),
    ];
    for alias in &b.aliases {
        search_parts.push(alias.to_lowercase());
    }
    for bullet in &b.bullets {
        search_parts.push(bullet.to_lowercase());
    }
    for tag in &b.tags {
        search_parts.push(tag.to_lowercase());
    }

    LibraryRow {
        key: format!("brief:{}", b.id),
        id: b.id.clone(),
        item_type: LibraryItemType::Brief,
        sub_type,
        title,
        subtitle: preview,
        meta,
        project: None,
        updated_ms: brief_updated_ms(b),
        search_text: search_parts.join(" "),
        status_label: None,
        status_tone: None,
        pinned: false,
        route_path,
        tile_kind: Some(TileKind::View),
        tile_props,
        drag_payload: Some(drag_payload),
        attach_ref: None,
        can_popout: false,
        can_delete: true,
        thumbnail_b64: None,
        site: None,
        extra_actions,
    }
}

fn delete_brief(s: &mut State, brief_id: String) {
    if let Some(entry) = s.library.items.by_source.get_mut(SOURCE_ID) {
        entry.rows.retain(|r| r.id != brief_id);
        s.library.items.revision = s.library.items.revision.wrapping_add(1);
    }

    s.rpc
        .call::<methods::BriefDelete>((brief_id,), move |s, res, _tx| match res {
            Ok(()) => {
                push_toast(s, NoticeKind::Done, "Brief deleted");
                SOURCE.fetch(s);
            }
            Err(err) => {
                push_toast(
                    s,
                    NoticeKind::Error,
                    format!("Failed to delete brief: {}", err.message),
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

fn push_toast(s: &mut State, kind: NoticeKind, text: impl Into<String>) {
    let now = now_ms();
    push_notice(
        s,
        NoticeItem {
            id: format!("lib-briefs-{now}"),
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
