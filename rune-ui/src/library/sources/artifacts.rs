//! Artifacts library source (`components/library/sources/artifacts.ts`).
//! Owned by lane `library-sources-a`.

use std::collections::HashMap;

use rune::Tx;
use serde_json::json;

use crate::app::State;
use crate::composer::attach::{AttachKind, AttachRef, format_size};
use crate::composer_meta::money::{fmt_bytes, now_ms};
use crate::library::sources::helpers::{
    build_search_text, format_short_date, handle_common_row_action, handle_fetch_error,
    normalize_epoch_ms, project_for_session, project_name_for, set_source_loading,
    set_source_rows, set_source_unavailable, source_capability_allowed,
};
use crate::library::sources_registry::{
    LibraryItemType, LibraryRow, LibrarySource, LibrarySubType, RowAction,
};
use crate::panes::lib_popout::can_popout;
use crate::panes::{DragPayload, TileKind};
use crate::rpc::Requirements;
use crate::wire::methods::ListArtifacts;
use crate::wire::types::{Artifact, RpcComposeKind};

const SOURCE_ID: &str = "artifacts";

const ARTIFACTS_REQUIREMENTS: Requirements<'static> = Requirements {
    methods: &[
        "get_artifact",
        "get_attachment",
        "list_artifacts",
        "list_sessions",
    ],
    topics: &["artifact.shown@1"],
    fields: &[],
};

/// Wire string matching `crates/artifact/src/lib.rs` `Kind::as_str` and `RpcComposeKind` serde names.
pub fn artifact_kind_str(kind: RpcComposeKind) -> &'static str {
    match kind {
        RpcComposeKind::Markdown => "markdown",
        RpcComposeKind::Text => "text",
        RpcComposeKind::Csv => "csv",
        RpcComposeKind::Image => "image",
        RpcComposeKind::Video => "video",
        RpcComposeKind::Audio => "audio",
        RpcComposeKind::Svg => "svg",
        RpcComposeKind::Pdf => "pdf",
        RpcComposeKind::Html => "html",
        RpcComposeKind::App => "app",
        RpcComposeKind::Archive => "archive",
        RpcComposeKind::Mermaid => "mermaid",
        RpcComposeKind::Model => "model",
        RpcComposeKind::Scene => "scene",
        RpcComposeKind::Typst => "typst",
        RpcComposeKind::Webarchive => "webarchive",
        RpcComposeKind::File => "file",
    }
}

/// Collapse artifact versions by `(session, name)` keeping the latest version head
/// (`latestArtifacts` in `sources/artifacts.ts`), and skip `webarchive` records (252 §6.5).
pub fn latest_artifacts(all: &[Artifact]) -> Vec<Artifact> {
    let mut by_lineage: HashMap<(String, String), Artifact> = HashMap::new();
    for a in all {
        if a.kind == RpcComposeKind::Webarchive {
            continue;
        }
        let key = (a.session.clone(), a.name.clone());
        let replace = match by_lineage.get(&key) {
            None => true,
            Some(prev) => {
                a.version > prev.version
                    || (a.version == prev.version && a.created_at > prev.created_at)
            }
        };
        if replace {
            by_lineage.insert(key, a.clone());
        }
    }
    let mut out: Vec<Artifact> = by_lineage.into_values().collect();
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.call_id.cmp(&b.call_id))
    });
    out
}

/// Build the canonical `[attached artifact ...]` marker matching `lib/attach.ts` `toRef`.
fn artifact_attach_ref(a: &Artifact, updated_ms: u64, current_now_ms: u64) -> AttachRef {
    let kind_str = artifact_kind_str(a.kind);
    let mut parts = vec![kind_str.to_string(), format!("v{}", a.version)];
    if let Some(pages) = a.pages {
        parts.push(format!("{pages} pages"));
    }
    parts.push(format_size(a.bytes));
    let date_label = format_short_date(updated_ms, current_now_ms);
    if !date_label.is_empty() {
        parts.push(date_label);
    }
    let title = if !a.title.trim().is_empty() {
        a.title.clone()
    } else if !a.name.trim().is_empty() {
        a.name.clone()
    } else {
        "Untitled artifact".to_string()
    };
    AttachRef {
        kind: AttachKind::Artifact,
        id: a.call_id.clone(),
        title,
        meta: parts.join(" · "),
    }
}

/// Map one [`Artifact`] record into a normalized [`LibraryRow`].
pub fn artifact_to_library_row(s: &State, a: &Artifact, current_now_ms: u64) -> LibraryRow {
    let kind_str = artifact_kind_str(a.kind);
    let title = if !a.title.trim().is_empty() {
        a.title.clone()
    } else if !a.name.trim().is_empty() {
        a.name.clone()
    } else {
        "Untitled artifact".to_string()
    };
    let subtitle = {
        let mime = a.mime.trim();
        if mime.is_empty() {
            None
        } else {
            Some(mime.to_string())
        }
    };

    let mut meta_parts: Vec<String> = Vec::new();
    if !a.name.trim().is_empty() && a.name != a.title {
        meta_parts.push(a.name.clone());
    }
    if let Some(pages) = a.pages
        && pages > 0
    {
        meta_parts.push(format!(
            "{pages} {}",
            if pages == 1 { "page" } else { "pages" }
        ));
    }
    meta_parts.push(fmt_bytes(a.bytes));
    if a.version > 1 {
        meta_parts.push(format!("v{}", a.version));
    }
    let meta = if meta_parts.is_empty() {
        None
    } else {
        Some(meta_parts.join(" · "))
    };

    let project = project_name_for(s, a.project.as_deref())
        .or_else(|| project_for_session(s, &a.session));
    let updated_ms = normalize_epoch_ms(a.created_at);
    let route_path = format!("/artifacts/{}", a.call_id);
    let tile_props = json!({
        "callId": a.call_id,
        "session": a.session,
    });
    let attach = artifact_attach_ref(a, updated_ms, current_now_ms).marker();
    let search_text = build_search_text(&[
        Some(&title),
        Some(&a.name),
        Some(&a.call_id),
        Some(kind_str),
        subtitle.as_deref(),
        meta.as_deref(),
        project.as_deref(),
    ]);

    LibraryRow {
        key: format!("artifact:{}", a.call_id),
        id: a.call_id.clone(),
        item_type: LibraryItemType::Artifact,
        sub_type: Some(kind_str.to_string()),
        title: title.clone(),
        subtitle,
        meta,
        project,
        updated_ms,
        search_text,
        status_label: None,
        status_tone: None,
        pinned: false,
        route_path,
        tile_kind: Some(TileKind::Artifact),
        tile_props: tile_props.clone(),
        drag_payload: Some(DragPayload::Tile {
            kind: TileKind::Artifact,
            props: tile_props,
            key: Some(a.call_id.clone()),
            title,
        }),
        attach_ref: Some(attach),
        can_popout: can_popout(),
        can_delete: false,
        thumbnail_b64: None,
        site: None,
        extra_actions: Vec::new(),
    }
}

fn build_rows(s: &State, list: &[Artifact]) -> Vec<LibraryRow> {
    let now = now_ms();
    latest_artifacts(list)
        .iter()
        .map(|a| artifact_to_library_row(s, a, now))
        .collect()
}

pub struct ArtifactsSource;
pub static SOURCE: ArtifactsSource = ArtifactsSource;

impl LibrarySource for ArtifactsSource {
    fn source_id(&self) -> &'static str {
        SOURCE_ID
    }
    fn item_type(&self) -> LibraryItemType {
        LibraryItemType::Artifact
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["artifacts", "art"]
    }
    fn sub_types(&self) -> &'static [LibrarySubType] {
        // Exact 16 wire kinds from `artifacts.ts` (`Kind::as_str`), excluding `webarchive`.
        &[
            LibrarySubType { value: "markdown", label: "Markdown" },
            LibrarySubType { value: "text", label: "Text" },
            LibrarySubType { value: "csv", label: "CSV" },
            LibrarySubType { value: "image", label: "Image" },
            LibrarySubType { value: "video", label: "Video" },
            LibrarySubType { value: "audio", label: "Audio" },
            LibrarySubType { value: "svg", label: "SVG" },
            LibrarySubType { value: "pdf", label: "PDF" },
            LibrarySubType { value: "typst", label: "Typst" },
            LibrarySubType { value: "html", label: "HTML" },
            LibrarySubType { value: "app", label: "App" },
            LibrarySubType { value: "archive", label: "Archive" },
            LibrarySubType { value: "mermaid", label: "Diagram" },
            LibrarySubType { value: "model", label: "3D model" },
            LibrarySubType { value: "scene", label: "3D scene" },
            LibrarySubType { value: "file", label: "File" },
        ]
    }
    fn fetch(&self, s: &mut State) {
        if !source_capability_allowed(s, Some(&ARTIFACTS_REQUIREMENTS), &["list_artifacts"]) {
            set_source_unavailable(s, SOURCE_ID);
            return;
        }
        // Instant revisit: seed from viewer cache while the refresh RPC is in flight.
        let already_loaded = s
            .library
            .items
            .by_source
            .get(SOURCE_ID)
            .is_some_and(|e| e.loaded);
        if !already_loaded && s.viewers.artifacts.list_loaded && !s.viewers.artifacts.list.is_empty()
        {
            let cached = s.viewers.artifacts.list.clone();
            let rows = build_rows(s, &cached);
            set_source_rows(s, SOURCE_ID, rows);
        }

        set_source_loading(s, SOURCE_ID);
        s.rpc
            .call::<ListArtifacts>((None, None, None, None, None), move |s, res, _tx| {
                match res {
                    Ok(list) => {
                        s.viewers.artifacts.list = list.clone();
                        s.viewers.artifacts.list_loaded = true;
                        s.viewers.artifacts.list_loading = false;
                        s.viewers.artifacts.list_error = None;
                        let rows = build_rows(s, &list);
                        set_source_rows(s, SOURCE_ID, rows);
                    }
                    Err(err) => {
                        handle_fetch_error(s, SOURCE_ID, &err);
                    }
                }
            });
    }
    fn execute_action(&self, s: &mut State, row: &LibraryRow, action: RowAction, tx: &mut Tx) {
        let _ = handle_common_row_action(s, row, action, Some("Copied artifact ID"), tx);
    }
}
