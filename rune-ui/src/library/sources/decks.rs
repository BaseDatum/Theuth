//! Decks library source (`components/library/sources/decks.ts`).
//! Owned by lane `library-sources-b`.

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
use crate::wire::types::{DeckSummary, DecksRuntimeState};

const SOURCE_ID: &str = "decks";
const ACTION_COPY_ID: &str = "copy_id";

pub struct DecksSource;
pub static SOURCE: DecksSource = DecksSource;

impl LibrarySource for DecksSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }

    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Deck
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["decks", "dash", "dashboard"]
    }

    fn fetch(&self, s: &mut State) {
        set_source_loading(s, SOURCE_ID);
        s.deck.list_loading = true;
        s.rpc
            .call::<methods::DeckList>((Some(50),), move |s, res, _tx| match res {
                Ok(mut decks) => {
                    decks.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
                    s.deck.list = decks.clone();
                    s.deck.list_loaded = true;
                    s.deck.list_loading = false;
                    s.sidebar.desks.decks = decks.clone();
                    let rows = decks.iter().map(deck_to_row).collect();
                    set_source_rows(s, SOURCE_ID, rows);
                }
                Err(err) => {
                    s.deck.list_loading = false;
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
            RowAction::Pin(pin) => set_deck_pin(s, row.id.clone(), pin),
            RowAction::Delete => delete_deck(s, row.id.clone()),
            RowAction::Custom { ref id, .. } if id == ACTION_COPY_ID => {
                tx.copy(row.id.clone());
                push_toast(s, NoticeKind::Info, "Copied Deck ID");
            }
            RowAction::AttachToChat
            | RowAction::Rename
            | RowAction::ArchiveToggle
            | RowAction::Custom { .. } => {}
        }
    }
}

fn deck_status(d: &DeckSummary) -> (String, Option<RowStatusTone>) {
    let (base, mut tone) = if d.pending_rev.is_some() && d.active_rev.is_none() {
        ("Awaiting your approval", Some(RowStatusTone::Warn))
    } else {
        match d.state {
            DecksRuntimeState::Streaming | DecksRuntimeState::Starting => {
                ("Live", Some(RowStatusTone::Active))
            }
            DecksRuntimeState::Paused => ("Paused", Some(RowStatusTone::Warn)),
            DecksRuntimeState::Error => ("Error", Some(RowStatusTone::Error)),
            DecksRuntimeState::WaitingApproval => {
                ("Awaiting your approval", Some(RowStatusTone::Warn))
            }
            DecksRuntimeState::ScheduledIdle => ("Idle", None),
            DecksRuntimeState::Stopped => ("Stopped", None),
        }
    };

    if d.stale {
        if tone.is_none() {
            tone = Some(RowStatusTone::Warn);
        }
        (format!("{base} · stale"), tone)
    } else {
        (base.to_owned(), tone)
    }
}

fn deck_to_row(d: &DeckSummary) -> LibraryRow {
    let title = {
        let trimmed = d.title.trim();
        if trimmed.is_empty() {
            "Untitled deck".to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    let description = {
        let trimmed = d.description.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    };
    let sections = format!(
        "{} {}",
        d.section_count,
        if d.section_count == 1 {
            "section"
        } else {
            "sections"
        }
    );
    let project = d
        .project
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    let (status_label, status_tone) = deck_status(d);
    let pinned = d.pin.is_some();

    let route_path = format!("/decks/{}", encode_uri_component(&d.id));
    let tile_props = json!({
        "deckId": d.id,
        "deck_id": d.id,
        "id": d.id,
        "path": route_path,
    });
    let drag_payload = DragPayload::Tile {
        kind: TileKind::Deck,
        props: tile_props.clone(),
        key: Some(d.id.clone()),
        title: title.clone(),
    };

    let mut search_parts = vec![
        title.to_lowercase(),
        status_label.to_lowercase(),
        d.id.to_lowercase(),
    ];
    if let Some(ref desc) = description {
        search_parts.push(desc.to_lowercase());
    }
    if let Some(ref p) = project {
        search_parts.push(p.to_lowercase());
    }
    if pinned {
        search_parts.push("pinned".to_owned());
    }

    LibraryRow {
        key: format!("deck:{}", d.id),
        id: d.id.clone(),
        item_type: LibraryItemType::Deck,
        sub_type: None,
        title,
        subtitle: description,
        meta: Some(sections),
        project,
        updated_ms: d.updated_ms.max(0) as u64,
        search_text: search_parts.join(" "),
        status_label: Some(status_label),
        status_tone,
        pinned,
        route_path,
        tile_kind: Some(TileKind::Deck),
        tile_props,
        drag_payload: Some(drag_payload),
        attach_ref: None,
        can_popout: true,
        can_delete: true,
        thumbnail_b64: None,
        site: None,
        extra_actions: vec![
            RowAction::Pin(!pinned),
            RowAction::Custom {
                id: ACTION_COPY_ID.to_owned(),
                label: "Copy Deck ID".to_owned(),
                danger: false,
            },
        ],
    }
}

fn set_deck_pin(s: &mut State, deck_id: String, pin: bool) {
    s.rpc.call::<methods::DeckPinSet>(
        (deck_id, pin, None, None, None, None),
        move |s, res, _tx| match res {
            Ok(updated) => {
                if let Some(slot) = s.deck.list.iter_mut().find(|d| d.id == updated.id) {
                    *slot = updated.clone();
                }
                if let Some(slot) = s
                    .sidebar
                    .desks
                    .decks
                    .iter_mut()
                    .find(|d| d.id == updated.id)
                {
                    *slot = updated;
                }
                push_toast(
                    s,
                    NoticeKind::Done,
                    if pin { "Pinned deck" } else { "Unpinned deck" },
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

fn delete_deck(s: &mut State, deck_id: String) {
    s.deck.list.retain(|d| d.id != deck_id);
    s.sidebar.desks.decks.retain(|d| d.id != deck_id);
    if let Some(entry) = s.library.items.by_source.get_mut(SOURCE_ID) {
        entry.rows.retain(|r| r.id != deck_id);
        s.library.items.revision = s.library.items.revision.wrapping_add(1);
    }

    // Decks are backed by documents and deleted via `doc_delete` (matches React `decks.ts`).
    s.rpc
        .call::<methods::DocDelete>((deck_id,), move |s, res, _tx| match res {
            Ok(()) => {
                push_toast(s, NoticeKind::Done, "Deck deleted");
                SOURCE.fetch(s);
            }
            Err(err) => {
                push_toast(
                    s,
                    NoticeKind::Error,
                    format!("Failed to delete deck: {}", err.message),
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
    let kind = row.tile_kind.unwrap_or(TileKind::Deck);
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
    let kind = row.tile_kind.unwrap_or(TileKind::Deck);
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
            id: format!("lib-decks-{now}"),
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
