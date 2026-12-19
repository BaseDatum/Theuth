//! Boards library source (`components/library/sources/boards.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use serde_json::json;

use crate::app::State;
use crate::composer::attach::{AttachKind, AttachRef, format_size};
use crate::composer_meta::money::{fmt_bytes, now_ms};
use crate::library::sources::helpers::{
    build_search_text, format_short_date, handle_common_row_action, handle_fetch_error,
    project_name_for, push_toast, remove_source_row, rpc_error_message, set_source_loading,
    set_source_rows, set_source_unavailable, source_capability_allowed,
};
use crate::library::sources_registry::{LibraryItemType, LibraryRow, LibrarySource, RowAction};
use crate::panes::lib_popout::can_popout;
use crate::panes::{DragPayload, TileKind};
use crate::rpc::Requirements;
use crate::status::NoticeKind;
use crate::wire::methods::{DocDelete, DocList};
use crate::wire::types::{DocKind, DocSummary};

const SOURCE_ID: &str = "boards";
const DOC_LIST_LIMIT: u32 = 500;

const NOTES_REQUIREMENTS: Requirements<'static> = Requirements {
    methods: &["doc_create", "doc_delete", "doc_list", "doc_rename"],
    topics: &["document.changed@1"],
    fields: &[],
};

/// Build the canonical `[attached note ...]` marker for a board (`toRef({ kind: 'note', doc })`).
fn board_attach_ref(doc: &DocSummary, current_now_ms: u64) -> AttachRef {
    let created_ms = doc.created_ms.max(0) as u64;
    let updated_ms = doc.updated_ms.max(0) as u64;
    let title = if !doc.title.trim().is_empty() {
        doc.title.clone()
    } else {
        let created_lbl = format_short_date(created_ms, current_now_ms);
        if created_lbl.is_empty() {
            "Untitled note".to_string()
        } else {
            format!("Untitled note · {created_lbl}")
        }
    };
    let updated_lbl = format_short_date(updated_ms, current_now_ms);
    let size_lbl = format_size(doc.bytes.max(0) as u64);
    let meta = format!("note · updated {updated_lbl} · {size_lbl}");
    AttachRef {
        kind: AttachKind::Note,
        id: doc.id.clone(),
        title,
        meta,
    }
}

/// Map one board [`DocSummary`] (`kind == DocKind::Board`) into a normalized [`LibraryRow`].
pub fn board_doc_to_library_row(s: &State, doc: &DocSummary, current_now_ms: u64) -> LibraryRow {
    let title = if !doc.title.trim().is_empty() {
        doc.title.clone()
    } else {
        "Untitled board".to_string()
    };
    let meta = if doc.bytes > 0 {
        Some(fmt_bytes(doc.bytes as u64))
    } else {
        None
    };
    let project = project_name_for(s, doc.project.as_deref());
    let updated_ms = doc.updated_ms.max(0) as u64;
    // Boards open on `/notes/$id` (matching `boards.ts:45` and `router.rs`), where `NotePage`
    // detects `kind == DocKind::Board` and renders `BoardReader`.
    let route_path = format!("/notes/{}", doc.id);
    let tile_props = json!({ "docId": doc.id });
    let attach = board_attach_ref(doc, current_now_ms).marker();
    let search_text = build_search_text(&[
        Some(&title),
        Some(&doc.id),
        meta.as_deref(),
        project.as_deref(),
    ]);

    LibraryRow {
        key: format!("board:{}", doc.id),
        id: doc.id.clone(),
        item_type: LibraryItemType::Board,
        sub_type: None,
        title: title.clone(),
        subtitle: None,
        meta,
        project,
        updated_ms,
        search_text,
        status_label: None,
        status_tone: None,
        pinned: false,
        route_path,
        tile_kind: Some(TileKind::Note),
        tile_props: tile_props.clone(),
        drag_payload: Some(DragPayload::Tile {
            kind: TileKind::Note,
            props: tile_props,
            key: Some(doc.id.clone()),
            title,
        }),
        attach_ref: Some(attach),
        can_popout: can_popout(),
        can_delete: true,
        thumbnail_b64: None,
        site: None,
        extra_actions: Vec::new(),
    }
}

fn build_board_rows(s: &State, docs: &[DocSummary]) -> Vec<LibraryRow> {
    let now = now_ms();
    docs.iter()
        .filter(|d| d.kind == DocKind::Board)
        .map(|d| board_doc_to_library_row(s, d, now))
        .collect()
}

pub struct BoardsSource;
pub static SOURCE: BoardsSource = BoardsSource;

impl LibrarySource for BoardsSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }
    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Board
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["boards"]
    }
    fn fetch(&self, s: &mut State) {
        if !source_capability_allowed(s, Some(&NOTES_REQUIREMENTS), &["doc_list"]) {
            set_source_unavailable(s, SOURCE_ID);
            return;
        }
        // Instant revisit: seed from `s.viewers.notes.docs` (only boards) while fetching.
        let already_loaded = s
            .library
            .items
            .by_source
            .get(SOURCE_ID)
            .is_some_and(|e| e.loaded);
        if !already_loaded && s.viewers.notes.list_loaded && !s.viewers.notes.docs.is_empty() {
            let cached = s.viewers.notes.docs.clone();
            let rows = build_board_rows(s, &cached);
            set_source_rows(s, SOURCE_ID, rows);
        }

        set_source_loading(s, SOURCE_ID);
        s.rpc.call::<DocList>(
            (Some(DocKind::Board), Some(DOC_LIST_LIMIT)),
            move |s, res, _tx| match res {
                Ok(list) => {
                    let board_docs: Vec<DocSummary> = list
                        .into_iter()
                        .filter(|d| d.kind == DocKind::Board)
                        .collect();
                    // Keep shared `s.viewers.notes.docs` in sync without clobbering cached notes.
                    s.viewers.notes.docs.retain(|d| d.kind != DocKind::Board);
                    s.viewers.notes.docs.extend(board_docs.iter().cloned());
                    s.viewers
                        .notes
                        .docs
                        .sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
                    s.viewers.notes.list_loaded = true;
                    s.viewers.notes.list_loading = false;
                    s.viewers.notes.list_error = None;

                    let rows = build_board_rows(s, &board_docs);
                    set_source_rows(s, SOURCE_ID, rows);
                }
                Err(err) => {
                    handle_fetch_error(s, SOURCE_ID, &err);
                }
            },
        );
    }
    fn execute_action(&self, s: &mut State, row: &LibraryRow, action: RowAction, tx: &mut Tx) {
        let Some(remaining) =
            handle_common_row_action(s, row, action, Some("Copied board ID"), tx)
        else {
            return;
        };
        if matches!(remaining, RowAction::Delete) {
            let doc_id = row.id.clone();
            let title = row.title.clone();
            remove_source_row(s, SOURCE_ID, &row.key);
            s.viewers.notes.docs.retain(|d| d.id != doc_id);
            s.rpc
                .call::<DocDelete>((doc_id,), move |s, res, _tx| match res {
                    Ok(()) => {
                        push_toast(s, NoticeKind::Done, format!("Deleted \"{title}\""));
                        SOURCE.fetch(s);
                    }
                    Err(err) => {
                        push_toast(
                            s,
                            NoticeKind::Error,
                            format!("Failed to delete \"{title}\": {}", rpc_error_message(&err)),
                        );
                        SOURCE.fetch(s);
                    }
                });
        }
    }
}
