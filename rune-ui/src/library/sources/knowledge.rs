//! Knowledge documents library source (`components/library/sources/knowledge.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use serde_json::json;

use crate::app::State;
use crate::composer::attach::{AttachKind, AttachRef};
use crate::composer_meta::money::now_ms;
use crate::library::sources::helpers::{
    build_search_text, format_short_date, handle_common_row_action, handle_fetch_error,
    parse_date_ms, push_toast, remove_source_row, rpc_error_message, set_source_loading,
    set_source_rows, set_source_unavailable, source_capability_allowed,
};
use crate::library::sources_registry::{
    LibraryItemType, LibraryRow, LibrarySource, RowAction, RowStatusTone,
};
use crate::panes::{DragPayload, TileKind};
use crate::rpc::Requirements;
use crate::status::NoticeKind;
use crate::wire::methods::{KnowledgeDelete, KnowledgeList};
use crate::wire::types::{Meta, RpcComposeSource, RpcComposeStatus};

const SOURCE_ID: &str = "knowledge";
const KNOWLEDGE_LIST_LIMIT: u32 = 100_000;

const KNOWLEDGE_REQUIREMENTS: Requirements<'static> = Requirements {
    methods: &[
        "knowledge_history",
        "knowledge_list",
        "knowledge_restore",
        "knowledge_revision",
        "knowledge_search",
        "knowledge_sync",
    ],
    topics: &["knowledge.changed@1"],
    fields: &[],
};

/// Whether a concept was created/touched by the dreaming routine or carries a non-tidy status
/// (`changedByDreaming` in `components/knowledge/status.ts`).
pub fn changed_by_dreaming(meta: &Meta) -> bool {
    meta.source == Some(RpcComposeSource::Dreaming) || meta.status != RpcComposeStatus::Tidy
}

fn status_as_str(status: RpcComposeStatus) -> &'static str {
    match status {
        RpcComposeStatus::Fresh => "fresh",
        RpcComposeStatus::Tidy => "tidy",
        RpcComposeStatus::Merged => "merged",
        RpcComposeStatus::Archived => "archived",
        RpcComposeStatus::Stale => "stale",
        RpcComposeStatus::Retired => "retired",
    }
}

/// Directory prefix of a knowledge concept id (`facts/foo` -> `Some("facts/")`).
fn directory_prefix(id: &str) -> Option<String> {
    id.rfind('/').map(|idx| id[..=idx].to_string())
}

/// Build the canonical `[attached knowledge ...]` marker matching `lib/attach.ts` `toRef`.
fn knowledge_attach_ref(m: &Meta, current_now_ms: u64) -> AttachRef {
    let title = if !m.title.trim().is_empty() {
        m.title.clone()
    } else {
        m.id.clone()
    };
    let mut parts: Vec<String> = Vec::new();
    if !m.r#type.trim().is_empty() {
        parts.push(m.r#type.clone());
    }
    if !m.id.trim().is_empty() {
        parts.push(m.id.clone());
    }
    let ts_ms = parse_date_ms(m.timestamp.as_deref());
    let ts_label = format_short_date(ts_ms, current_now_ms);
    if !ts_label.is_empty() {
        parts.push(ts_label);
    }
    AttachRef {
        kind: AttachKind::Knowledge,
        id: m.id.clone(),
        title,
        meta: parts.join(" · "),
    }
}

/// Map one knowledge [`Meta`] record into a normalized [`LibraryRow`].
pub fn knowledge_meta_to_row(m: &Meta, current_now_ms: u64) -> LibraryRow {
    let dreaming = changed_by_dreaming(m);
    let status_text = if m.status != RpcComposeStatus::Tidy {
        Some(status_as_str(m.status))
    } else {
        None
    };

    let mut meta_parts: Vec<&str> = Vec::new();
    if !m.id.trim().is_empty() {
        meta_parts.push(m.id.as_str());
    }
    if let Some(st) = status_text {
        meta_parts.push(st);
    }
    let meta = if meta_parts.is_empty() {
        None
    } else {
        Some(meta_parts.join(" · "))
    };

    let title = if !m.title.trim().is_empty() {
        m.title.clone()
    } else {
        m.id.clone()
    };
    let sub_type = {
        let t = m.r#type.trim();
        if t.is_empty() {
            "concept".to_string()
        } else {
            t.to_string()
        }
    };
    let subtitle = directory_prefix(&m.id);

    let updated_ms = {
        let c = parse_date_ms(m.consolidated_at.as_deref());
        if c > 0 {
            c
        } else {
            let t = parse_date_ms(m.timestamp.as_deref());
            if t > 0 {
                t
            } else {
                parse_date_ms(m.verified.as_deref())
            }
        }
    };

    let route_path = format!("/knowledge/{}", m.id);
    let tile_props = json!({
        "path": route_path,
        "tags": m.tags,
    });
    let attach = knowledge_attach_ref(m, current_now_ms).marker();
    let tags_joined = if m.tags.is_empty() {
        None
    } else {
        Some(m.tags.join(" "))
    };
    let search_text = build_search_text(&[
        Some(&title),
        Some(&m.id),
        Some(&m.description),
        Some(&sub_type),
        status_text,
        tags_joined.as_deref(),
        Some(&m.owner),
        m.scope.as_deref(),
    ]);

    LibraryRow {
        key: format!("knowledge:{}", m.id),
        id: m.id.clone(),
        item_type: LibraryItemType::Knowledge,
        sub_type: Some(sub_type),
        title: title.clone(),
        subtitle,
        meta,
        project: None,
        updated_ms,
        search_text,
        status_label: status_text.map(str::to_string),
        status_tone: dreaming.then_some(RowStatusTone::Warn),
        pinned: false,
        route_path: route_path.clone(),
        tile_kind: Some(TileKind::View),
        tile_props,
        drag_payload: Some(DragPayload::View {
            path: route_path,
            title,
        }),
        attach_ref: Some(attach),
        can_popout: false,
        can_delete: false,
        thumbnail_b64: None,
        site: None,
        extra_actions: Vec::new(),
    }
}

pub struct KnowledgeSource;
pub static SOURCE: KnowledgeSource = KnowledgeSource;

impl LibrarySource for KnowledgeSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }
    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Knowledge
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["kb", "docs", "wiki"]
    }
    fn is_global(&self) -> bool {
        true
    }
    fn fetch(&self, s: &mut State) {
        if !source_capability_allowed(s, Some(&KNOWLEDGE_REQUIREMENTS), &["knowledge_list"]) {
            set_source_unavailable(s, SOURCE_ID);
            return;
        }
        // Instant revisit: seed from `s.viewers.knowledge.docs` cache while the RPC is in flight.
        let already_loaded = s
            .library
            .items
            .by_source
            .get(SOURCE_ID)
            .is_some_and(|e| e.loaded);
        if !already_loaded && s.viewers.knowledge.list_loaded && !s.viewers.knowledge.docs.is_empty()
        {
            let now = now_ms();
            let rows = s
                .viewers
                .knowledge
                .docs
                .iter()
                .map(|c| knowledge_meta_to_row(&c.meta, now))
                .collect();
            set_source_rows(s, SOURCE_ID, rows);
        }

        set_source_loading(s, SOURCE_ID);
        s.rpc.call::<KnowledgeList>(
            (None, None, None, Some(KNOWLEDGE_LIST_LIMIT), None),
            move |s, res, _tx| match res {
                Ok(list) => {
                    let now = now_ms();
                    let rows = list
                        .iter()
                        .map(|m| knowledge_meta_to_row(m, now))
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
            handle_common_row_action(s, row, action, Some("Copied knowledge ID"), tx)
        else {
            return;
        };
        if matches!(remaining, RowAction::Delete) {
            let doc_id = row.id.clone();
            let title = row.title.clone();
            remove_source_row(s, SOURCE_ID, &row.key);
            s.viewers.knowledge.docs.retain(|c| c.meta.id != doc_id);
            s.rpc
                .call::<KnowledgeDelete>((doc_id,), move |s, res, _tx| match res {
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
