//! Web Archives library source (`components/library/sources/webArchives.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use serde_json::json;

use crate::app::State;
use crate::composer_meta::money::fmt_bytes;
use crate::library::sources::helpers::{
    build_search_text, handle_common_row_action, handle_fetch_error, normalize_epoch_ms,
    project_name_for, push_toast, remove_source_row, rpc_error_message, set_source_loading,
    set_source_rows, set_source_unavailable, source_capability_allowed,
};
use crate::library::sources_registry::{
    LibraryItemType, LibraryRow, LibrarySource, LibrarySubType, RowAction, RowStatusTone,
};
use crate::panes::lib_popout::can_popout;
use crate::panes::{DragPayload, TileKind};
use crate::status::NoticeKind;
use crate::wire::methods::{WebArchiveDelete, WebArchiveList};
use crate::wire::types::{FormatEntry, Formats, WebArchiveListItem};

const SOURCE_ID: &str = "web_archives";
const ARCHIVE_LIST_LIMIT: u32 = 200;

fn format_usable(entry: &FormatEntry) -> bool {
    entry.status == "ok" || entry.status == "partial"
}

/// Count usable captured formats (`countUsableFormats` in `webarchive/types.ts`).
pub fn count_usable_formats(formats: &Formats) -> usize {
    let mut count = 0usize;
    for entry in [
        &formats.reader_md,
        &formats.page_html,
        &formats.shot,
        &formats.thumb,
        &formats.pdf,
    ] {
        if format_usable(entry) {
            count += 1;
        }
    }
    if formats.image.as_ref().is_some_and(format_usable) {
        count += 1;
    }
    count
}

/// Derive the primary `sub:` classification for one web archive item (252 §6.5).
pub fn sub_for_archive(item: &WebArchiveListItem) -> &'static str {
    if item.status == "failed" {
        return "failed";
    }
    if item.status == "partial" {
        return "partial";
    }
    if item.later {
        return "later";
    }
    if item.read_at.is_some() {
        return "read";
    }
    if item.credentialed {
        return "credentialed";
    }
    "unread"
}

/// Map a [`WebArchiveListItem`] to a unified [`LibraryRow`] (`webArchiveItemToLibraryRow`).
pub fn web_archive_item_to_library_row(s: &State, item: &WebArchiveListItem) -> LibraryRow {
    let fmt_count = count_usable_formats(&item.formats);
    let mut meta_parts: Vec<String> = Vec::new();
    if !item.site.trim().is_empty() {
        meta_parts.push(item.site.clone());
    }
    if fmt_count > 0 {
        meta_parts.push(format!("{fmt_count} formats"));
    }
    if item.bytes > 0 {
        meta_parts.push(fmt_bytes(item.bytes));
    }
    if item.snapshots > 1 {
        meta_parts.push(format!("{} snapshots", item.snapshots));
    }
    if item.status == "partial" {
        meta_parts.push("partial".to_string());
    }
    let meta = if meta_parts.is_empty() {
        None
    } else {
        Some(meta_parts.join(" · "))
    };

    let status_tone = match item.status.as_str() {
        "failed" => Some(RowStatusTone::Error),
        "partial" => Some(RowStatusTone::Warn),
        _ if item.offline_here => Some(RowStatusTone::Active),
        _ => None,
    };

    let status_label = match item.status.as_str() {
        "failed" => {
            let needs_login = item
                .why
                .as_deref()
                .is_some_and(|w| w.to_ascii_lowercase().contains("login"));
            Some(if needs_login {
                "needs sign-in".to_string()
            } else {
                "failed".to_string()
            })
        }
        "partial" => Some("partial".to_string()),
        "pending" => Some("capturing".to_string()),
        _ if item.offline_here => Some("offline".to_string()),
        _ if !item.engine.trim().is_empty() => Some(format!("on {}", item.engine)),
        _ => None,
    };

    let title = if !item.title.trim().is_empty() {
        item.title.clone()
    } else if !item.url.trim().is_empty() {
        item.url.clone()
    } else {
        "Untitled archive".to_string()
    };
    let site = {
        let trimmed = item.site.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };
    let subtitle = site.clone().or_else(|| {
        let u = item.url.trim();
        if u.is_empty() { None } else { Some(u.to_string()) }
    });
    let project = project_name_for(s, item.project.as_deref());
    let updated_ms = normalize_epoch_ms(item.captured_at);
    let route_path = format!("/archives/{}", item.id);
    let sub = sub_for_archive(item);

    // Rich metadata in `tile_props` powers both `TileKind::Archive` (`archiveId`/`snapshotId`)
    // and `WebArchiveGrid` cards (tags, formats, excerpt, status, offline flags).
    let tile_props = json!({
        "archiveId": item.id,
        "snapshotId": item.latest_snapshot,
        "title": title,
        "url": item.url,
        "site": item.site,
        "status": item.status,
        "tags": item.tags,
        "later": item.later,
        "credentialed": item.credentialed,
        "offlineHere": item.offline_here,
        "offlinePin": item.offline_pin,
        "engine": item.engine,
        "why": item.why,
        "excerpt": item.excerpt,
        "thumbBlob": item.thumb_blob,
        "formats": item.formats,
    });
    let drag_props = json!({
        "archiveId": item.id,
        "snapshotId": item.latest_snapshot,
        "title": title,
    });

    let tags_joined = if item.tags.is_empty() {
        None
    } else {
        Some(item.tags.join(" "))
    };
    let search_text = build_search_text(&[
        Some(&title),
        site.as_deref(),
        Some(&item.url),
        Some(&item.id),
        Some(sub),
        meta.as_deref(),
        status_label.as_deref(),
        item.excerpt.as_deref(),
        item.note.as_deref(),
        tags_joined.as_deref(),
        project.as_deref(),
    ]);

    LibraryRow {
        key: format!("archive:{}", item.id),
        id: item.id.clone(),
        item_type: LibraryItemType::Archive,
        sub_type: Some(sub.to_string()),
        title: title.clone(),
        subtitle,
        meta,
        project,
        updated_ms,
        search_text,
        status_label,
        status_tone,
        pinned: item.offline_pin,
        route_path,
        tile_kind: Some(TileKind::Archive),
        tile_props,
        drag_payload: Some(DragPayload::Tile {
            kind: TileKind::Archive,
            props: drag_props,
            key: Some(item.id.clone()),
            title,
        }),
        attach_ref: None,
        can_popout: can_popout(),
        can_delete: true,
        thumbnail_b64: None,
        site,
        extra_actions: vec![RowAction::Custom {
            id: "copy_id".to_string(),
            label: "Copy ID".to_string(),
            danger: false,
        }],
    }
}

pub struct WebArchivesSource;
pub static SOURCE: WebArchivesSource = WebArchivesSource;

impl LibrarySource for WebArchivesSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }
    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Archive
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["archives", "web", "webarchive", "webarchives", "web-archive", "saved"]
    }
    fn sub_types(&self) -> &'static [LibrarySubType] {
        &[
            LibrarySubType { value: "later", label: "Later" },
            LibrarySubType { value: "unread", label: "Unread" },
            LibrarySubType { value: "read", label: "Read" },
            LibrarySubType { value: "partial", label: "Partial" },
            LibrarySubType { value: "failed", label: "Failed" },
            LibrarySubType { value: "credentialed", label: "Signed-in" },
        ]
    }
    fn fetch(&self, s: &mut State) {
        if !source_capability_allowed(s, None, &["web_archive_list"]) {
            set_source_unavailable(s, SOURCE_ID);
            return;
        }
        set_source_loading(s, SOURCE_ID);
        s.rpc.call::<WebArchiveList>(
            (
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(ARCHIVE_LIST_LIMIT),
                Some(0),
            ),
            move |s, res, _tx| match res {
                Ok(page) => {
                    let rows = page
                        .items
                        .iter()
                        .map(|item| web_archive_item_to_library_row(s, item))
                        .collect();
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
            handle_common_row_action(s, row, action, Some("Copied archive ID"), tx)
        else {
            return;
        };
        if matches!(remaining, RowAction::Delete) {
            let archive_id = row.id.clone();
            let title = row.title.clone();
            remove_source_row(s, SOURCE_ID, &row.key);
            s.viewers.webarchive.by_id.remove(&archive_id);
            s.rpc
                .call::<WebArchiveDelete>((archive_id, None), move |s, res, _tx| match res {
                    Ok(_) => {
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
