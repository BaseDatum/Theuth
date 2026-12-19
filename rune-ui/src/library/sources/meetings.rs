//! Meetings library source (`components/library/sources/meetings.ts`).
//! Owned by lane `library-sources-b`.

use rune::Tx;
use serde_json::json;

use crate::app::{Route, State};
use crate::composer::attach::{AttachKind, AttachRef};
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
use crate::session::describe::parse_rfc3339_ms;
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::wire::methods;
use crate::wire::types::{MeetingState, MeetingSummary, PostStage};

const SOURCE_ID: &str = "meetings";

pub struct MeetingsSource;
pub static SOURCE: MeetingsSource = MeetingsSource;

impl LibrarySource for MeetingsSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }

    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Meeting
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["meetings", "meet", "call"]
    }

    fn fetch(&self, s: &mut State) {
        set_source_loading(s, SOURCE_ID);
        s.viewers.meetings.list_loading = true;

        s.rpc
            .call::<methods::MeetingList>((None, None), move |s, res, _tx| match res {
                Ok(mut meetings) => {
                    meetings.sort_by(|a, b| meeting_updated_ms(b).cmp(&meeting_updated_ms(a)));
                    s.viewers.meetings.meetings = meetings.clone();
                    s.viewers.meetings.list_loaded = true;
                    s.viewers.meetings.list_loading = false;
                    let rows = meetings.iter().map(meeting_to_row).collect();
                    set_source_rows(s, SOURCE_ID, rows);
                }
                Err(err) => {
                    s.viewers.meetings.list_loading = false;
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
            RowAction::AttachToChat => attach_row(s, row),
            RowAction::CopyLink => {
                let link = format!("theuth://{}", row.route_path.trim_start_matches('/'));
                tx.copy(link);
                push_toast(s, NoticeKind::Info, "Copied link");
            }
            RowAction::Delete => delete_meeting(s, row.id.clone()),
            RowAction::Rename
            | RowAction::Pin(_)
            | RowAction::ArchiveToggle
            | RowAction::Custom { .. } => {}
        }
    }
}

fn meeting_updated_ms(m: &MeetingSummary) -> u64 {
    m.ended_at
        .as_deref()
        .and_then(parse_rfc3339_ms)
        .or_else(|| parse_rfc3339_ms(&m.started_at))
        .unwrap_or(0)
}

fn format_duration(ms: u64) -> String {
    let secs = ms / 1_000;
    if secs < 60 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!("{mins}m");
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if rem_mins > 0 {
        format!("{hours}h {rem_mins}m")
    } else {
        format!("{hours}h")
    }
}

fn meeting_status(state: &MeetingState) -> (Option<String>, Option<RowStatusTone>) {
    match state {
        MeetingState::Idle => (None, None),
        MeetingState::Starting => (Some("Starting".to_owned()), Some(RowStatusTone::Info)),
        MeetingState::Recording => (Some("Recording".to_owned()), Some(RowStatusTone::Active)),
        MeetingState::Paused => (Some("Paused".to_owned()), Some(RowStatusTone::Warn)),
        MeetingState::Stopping => (Some("Processing".to_owned()), Some(RowStatusTone::Info)),
        MeetingState::Post(stage) => {
            let label = match stage {
                PostStage::Transcribing => "Processing · Transcribing",
                PostStage::Diarizing => "Processing · Diarizing",
                PostStage::Aligning => "Processing · Aligning",
            };
            (Some(label.to_owned()), Some(RowStatusTone::Info))
        }
        MeetingState::Review => (Some("Review".to_owned()), Some(RowStatusTone::Warn)),
        MeetingState::Summarizing => (
            Some("Processing · Summarizing".to_owned()),
            Some(RowStatusTone::Info),
        ),
        MeetingState::Done => (Some("Ready".to_owned()), Some(RowStatusTone::Ok)),
        MeetingState::Failed => (Some("Failed".to_owned()), Some(RowStatusTone::Error)),
    }
}

fn meeting_to_row(m: &MeetingSummary) -> LibraryRow {
    let proc_name = m.process_name.trim();
    let title = m
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .or_else(|| {
            if !proc_name.is_empty() {
                Some(proc_name)
            } else {
                None
            }
        })
        .unwrap_or("Untitled meeting")
        .to_owned();

    let mut meta_parts = Vec::new();
    if !proc_name.is_empty() {
        meta_parts.push(proc_name.to_owned());
    }
    if let Some(dur) = m.duration_ms.filter(|&d| d > 0) {
        meta_parts.push(format_duration(dur));
    }
    let meta = if meta_parts.is_empty() {
        None
    } else {
        Some(meta_parts.join(" · "))
    };

    let project = m
        .project
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    let updated_ms = meeting_updated_ms(m);
    let (status_label, status_tone) = meeting_status(&m.state);

    let route_path = format!("/meetings/{}", encode_uri_component(&m.id));
    let tile_props = json!({
        "path": route_path,
        "meetingId": m.id,
        "session": m.session,
    });
    let drag_payload = DragPayload::View {
        path: route_path.clone(),
        title: title.clone(),
    };
    let attach_ref = AttachRef {
        kind: AttachKind::Meeting,
        id: m.id.clone(),
        title: title.clone(),
        meta: meta.clone().unwrap_or_default(),
    }
    .marker();

    let mut search_parts = vec![
        title.to_lowercase(),
        proc_name.to_lowercase(),
        m.id.to_lowercase(),
    ];
    if let Some(ref p) = project {
        search_parts.push(p.to_lowercase());
    }
    if let Some(ref st) = status_label {
        search_parts.push(st.to_lowercase());
    }

    LibraryRow {
        key: format!("meeting:{}", m.id),
        id: m.id.clone(),
        item_type: LibraryItemType::Meeting,
        sub_type: None,
        title,
        subtitle: None,
        meta,
        project,
        updated_ms,
        search_text: search_parts.join(" "),
        status_label,
        status_tone,
        pinned: false,
        route_path,
        tile_kind: Some(TileKind::View),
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

fn delete_meeting(s: &mut State, meeting_id: String) {
    s.viewers.meetings.meetings.retain(|m| m.id != meeting_id);
    if let Some(entry) = s.library.items.by_source.get_mut(SOURCE_ID) {
        entry.rows.retain(|r| r.id != meeting_id);
        s.library.items.revision = s.library.items.revision.wrapping_add(1);
    }

    s.rpc
        .call::<methods::MeetingDelete>((meeting_id,), move |s, res, _tx| match res {
            Ok(()) => {
                push_toast(s, NoticeKind::Done, "Meeting deleted");
                SOURCE.fetch(s);
            }
            Err(err) => {
                push_toast(
                    s,
                    NoticeKind::Error,
                    format!("Failed to delete meeting: {}", err.message),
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
            kind: AttachKind::Meeting,
            id: row.id.clone(),
            title: row.title.clone(),
            meta: row.meta.clone().unwrap_or_default(),
        });
    s.attach.add_ref(parsed);
    push_toast(s, NoticeKind::Done, "Attached meeting to chat");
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
            id: format!("lib-meetings-{now}"),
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
