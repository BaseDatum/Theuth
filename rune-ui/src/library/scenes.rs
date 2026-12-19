//! Deterministic headless verification scenes (light & dark) for Surface 4:
//! `/library`, `/tools`, `/skills`, and every viewer kind (Secrets Vault, Artifact, Web Archive,
//! Note/Editor, Board, Knowledge, Notebook, Terminals, Meetings, Whiteboard, Deck).
//!
//! Registered in `crate::scenes::SCENES`. Every scene runs cleanly in-memory with zero network or
//! engine I/O, deterministic timestamps anchored at `SCENE_NOW_MS`, and `s.conn = ConnState::Open`.
//!
//! INVARIANT: Secrets NEVER appear in `/library` items, counts, chips, or omnibox tokens.
//!
//! Owned by lane `library-scenes`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use yrs::types::map::MapPrelim;
use yrs::{
    Any, ArrayPrelim, Doc, In, Map as _, Transact as _, Xml as _, XmlElementPrelim,
    XmlFragment as _, XmlTextPrelim,
};

use crate::app::{Route, State};
use crate::doc_sync::{
    DocChannel, DocConnectionState, DocSnapshotMeta, PeerPresence, SaveStatusKind,
};
use crate::library::filter::{FilterToken, LibrarySort, UpdatedWindow};
use crate::library::sources_registry::{
    LibraryItemType, LibraryRow, LibrarySourceState, RowAction, RowStatusTone,
};
use crate::library::tools::ToolsTab;
use crate::library::unified_library::ArchiveLayoutMode;
use crate::panes::{DragPayload, TileKind};
use crate::rpc::ConnState;
use crate::viewers::artifacts::{CachedPayload, DecodedPayload};
use crate::viewers::board::BoardViewUi;
use crate::viewers::editor::blocks::{DocBlock, DocBlockKind};
use crate::viewers::editor::find_plugin::FindMatch;
use crate::viewers::editor::{DocEditorInstance, InlineMarks};
use crate::viewers::notes::NoteViewUi;
use crate::viewers::secrets::VaultTab;
use crate::viewers::terminals::{HistoryRecordState, HistoryTab};
use crate::viewers::webarchive::{ArchiveOpenRecord, ArchiveViewerTab};
use crate::whiteboard::model::WB_SCHEMA;
use crate::whiteboard::{
    Board, Card, CardKind, CardState, Frame, FrameColour, InkColour, InkStroke, InkTool, Link,
    OpenBoardState, Port, Viewport, WhiteboardTool,
};
use crate::wire::types::{
    Actor, AgentSource, AlwaysAskState, Artifact, ArtifactManifest, AskInfo, BindStatus, Binding,
    Brief, BriefSource, BuiltinTool, CaptureSource, CaptureVia, Change, ChangeStatus, ChangedFile,
    Concept, ConnInfo, ConnSettings, ConnStatus, ContextEstimate, ContextItem2, ContextLevel,
    ContextStatus, DeckDetail, DeckDocSnapshot, DeckRuntimeStatus, DeckScriptRef, DeckSection,
    DeckSnapshot, DeckSummary, DeckTrustState, DecksRuntimeState, DocKind, DocSummary,
    ElementBindEntry, FormatEntry, Formats, HttpMeta, ItemKind, LiveFrame, McpAuth, McpServer,
    McpState, McpToolInfo, MeetingManifest, MeetingProfile, MeetingState, MeetingStats,
    MeetingSummary, MeetingTranscript, MemoryMode, Meta, MethodView, Notebook, NotebookDetail,
    NotebookItem, OscMarkKind, OutboundLink, Overview, OverviewKind, OverviewStatus, PolicyAction,
    ProcessInfo, ReadStream, Revision, Risk, RpcComposeKind, RpcComposeSource, RpcComposeStatus,
    RuntimeSummary, RuntimeSummaryState, ScriptMode, ScriptRevision, ScriptStatus, SecretInfo,
    SecretsKind, SectionBindReport, SectionKind, Segment, SendRecord, SendStatus, SessionSummary,
    SkillBody, SkillMeta, SnapshotInfo, SourceOrigin, SourceStatus, SpeakerLabel, TerminalCommand,
    TerminalEvent, TerminalInfo, TerminalKind, TerminalOpener, TerminalReadPage, TerminalRecord,
    TerminalState, ToolCategoryInfo, Track, UnlockDevice, VaultStatus, VersionInfo, Visibility,
    WebArchiveDetail, WebArchiveFormatPayload, WebArchiveListItem, WebArchiveSnapshotRow,
    WhiteboardSession, WriteScope,
};

/// Deterministic anchor timestamp: 2025-10-15T16:00:00Z.
const SCENE_NOW_MS: u64 = 1_760_544_000_000;
const SCENE_NOW_I64: i64 = 1_760_544_000_000;
const MIN_MS: u64 = 60_000;
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 86_400_000;

/// Minimal valid 16x12 faience-accented PNG for deterministic archive thumbnails.
const THUMB_PNG_FAIENCE: &str = "iVBORw0KGgoAAAANSUhEUgAAABAAAAAMCAIAAADkharWAAAAG0lEQVR4nGPQK5tCEmKgvYYvP36RhEY1DA4NABkv2/A6khFoAAAAAElFTkSuQmCC";
/// Minimal valid 16x12 ochre-accented PNG for deterministic archive thumbnails.
const THUMB_PNG_OCHRE: &str = "iVBORw0KGgoAAAANSUhEUgAAABAAAAAMCAIAAADkharWAAAAG0lEQVR4nGPY1WBAEmKgvYY/Pz6RhEY1DA4NACe85VBJTLLzAAAAAElFTkSuQmCC";

// ---------------------------------------------------------------------------
// Shared base setup & deterministic builders
// ---------------------------------------------------------------------------

/// Seed connected sidebar, projects, sessions, status bar, and navigate to a canonical Surface 4
/// route (`Route::View(route)`).
fn prepare_library_base(s: &mut State, route: &str) {
    crate::sidebar::scenes::scene_sidebar_open(s);
    s.conn = ConnState::Open;

    // Render full-page Surface 4 view without split pane leaves covering the route.
    s.panes.leaves.clear();
    s.panes.first = None;
    s.panes.focused = None;
    s.panes.selected = None;
    s.panes.floating_dock.open = false;

    s.status.bar_hidden = false;
    s.status.pause_all = false;
    s.status.active_popover = None;

    s.route = Route::View(route.to_owned());
}

fn make_row(
    key: &str,
    id: &str,
    item_type: LibraryItemType,
    sub_type: Option<&str>,
    title: &str,
    subtitle: Option<&str>,
    meta: Option<&str>,
    project: Option<&str>,
    updated_ms: u64,
    route_path: &str,
    tile_kind: Option<TileKind>,
) -> LibraryRow {
    let mut search_parts = vec![
        title.to_lowercase(),
        item_type.token().to_owned(),
    ];
    if let Some(st) = sub_type {
        search_parts.push(st.to_lowercase());
    }
    if let Some(sub) = subtitle {
        search_parts.push(sub.to_lowercase());
    }
    if let Some(proj) = project {
        search_parts.push(proj.to_lowercase());
    }
    let tile_props = json!({ "id": id, "route": route_path });
    let drag_payload = tile_kind.map(|kind| DragPayload::Tile {
        kind,
        props: tile_props.clone(),
        key: Some(key.to_owned()),
        title: title.to_owned(),
    });
    LibraryRow {
        key: key.to_owned(),
        id: id.to_owned(),
        item_type,
        sub_type: sub_type.map(str::to_owned),
        title: title.to_owned(),
        subtitle: subtitle.map(str::to_owned),
        meta: meta.map(str::to_owned),
        project: project.map(str::to_owned),
        updated_ms,
        search_text: search_parts.join(" "),
        status_label: None,
        status_tone: None,
        pinned: false,
        route_path: route_path.to_owned(),
        tile_kind,
        tile_props,
        drag_payload,
        attach_ref: Some(format!("{}:{}", item_type.token(), id)),
        can_popout: tile_kind.is_some(),
        can_delete: true,
        thumbnail_b64: None,
        site: None,
        extra_actions: vec![
            RowAction::Open,
            RowAction::AttachToChat,
            RowAction::CopyLink,
        ],
    }
}

fn format_ok(bytes: u64, w: Option<u32>, h: Option<u32>) -> FormatEntry {
    FormatEntry {
        blob: Some(format!("blob-{bytes}")),
        bytes: Some(bytes),
        h,
        reason: None,
        renderer: Some("native".to_owned()),
        sha256: Some("e3b0c44298fc1c149afbf4c8996fb924".to_owned()),
        skipped_assets: Some(0),
        status: "ok".to_owned(),
        truncated: Some(false),
        w,
    }
}

fn format_absent(status: &str, reason: Option<&str>) -> FormatEntry {
    FormatEntry {
        blob: None,
        bytes: None,
        h: None,
        reason: reason.map(str::to_owned),
        renderer: None,
        sha256: None,
        skipped_assets: None,
        status: status.to_owned(),
        truncated: None,
        w: None,
    }
}

fn sample_archive_items() -> Vec<WebArchiveListItem> {
    let ok_formats = || Formats {
        image: None,
        page_html: format_ok(148_200, None, None),
        pdf: format_absent("not_requested", None),
        reader_html: format_ok(42_600, None, None),
        reader_md: format_ok(18_400, None, None),
        shot: format_ok(214_000, Some(1280), Some(2400)),
        thumb: format_ok(12_400, Some(320), Some(240)),
        warc: format_absent("not_requested", None),
    };
    let partial_formats = Formats {
        image: None,
        page_html: format_absent("failed:paywall", Some("Subscriber paywall detected")),
        pdf: format_absent("not_requested", None),
        reader_html: format_ok(11_200, None, None),
        reader_md: format_ok(6_100, None, None),
        shot: format_ok(182_000, Some(1280), Some(1600)),
        thumb: format_ok(9_800, Some(320), Some(240)),
        warc: format_absent("not_requested", None),
    };
    let capturing_formats = Formats {
        image: None,
        page_html: format_absent("pending", None),
        pdf: format_absent("not_requested", None),
        reader_html: format_absent("pending", None),
        reader_md: format_ok(8_900, None, None),
        shot: format_absent("pending", None),
        thumb: format_absent("pending", None),
        warc: format_absent("not_requested", None),
    };

    vec![
        WebArchiveListItem {
            bytes: 435_600,
            captured_at: SCENE_NOW_I64 - (35 * MIN_MS as i64),
            credentialed: false,
            engine: "local".to_owned(),
            excerpt: Some("Seven ideals for software that keeps your data on your device first and syncs seamlessly with CRDTs.".to_owned()),
            formats: ok_formats(),
            id: "arch-01".to_owned(),
            lang: Some("en".to_owned()),
            later: false,
            latest_call_id: Some("call-arch-01".to_owned()),
            latest_snapshot: Some("snap-01b".to_owned()),
            note: Some("Primary CRDT reference for doc_sync".to_owned()),
            offline_here: true,
            offline_pin: true,
            project: Some("theuth".to_owned()),
            read_at: Some(SCENE_NOW_I64 - (20 * MIN_MS as i64)),
            site: "inkandswitch.com".to_owned(),
            snapshots: 2,
            snippet: None,
            status: "preserved".to_owned(),
            tags: vec!["crdt".to_owned(), "local-first".to_owned()],
            thumb_blob: Some("thumb-01".to_owned()),
            title: "Local-First Software: You Own Your Data".to_owned(),
            url: "https://www.inkandswitch.com/local-first/".to_owned(),
            url_key: "inkandswitch.com/local-first".to_owned(),
            why: None,
        },
        WebArchiveListItem {
            bytes: 312_400,
            captured_at: SCENE_NOW_I64 - (3 * HOUR_MS as i64),
            credentialed: false,
            engine: "local".to_owned(),
            excerpt: Some("Yrs 0.28 Rust CRDT implementation details, V1 update encoding, and XmlFragment transactions.".to_owned()),
            formats: ok_formats(),
            id: "arch-02".to_owned(),
            lang: Some("en".to_owned()),
            later: false,
            latest_call_id: Some("call-arch-02".to_owned()),
            latest_snapshot: Some("snap-02".to_owned()),
            note: None,
            offline_here: true,
            offline_pin: false,
            project: Some("rune-port".to_owned()),
            read_at: None,
            site: "docs.rs".to_owned(),
            snapshots: 1,
            snippet: None,
            status: "preserved".to_owned(),
            tags: vec!["rust".to_owned(), "yrs".to_owned()],
            thumb_blob: Some("thumb-02".to_owned()),
            title: "yrs 0.28.2 — Rust Yjs CRDT Documentation".to_owned(),
            url: "https://docs.rs/yrs/0.28.2/yrs/".to_owned(),
            url_key: "docs.rs/yrs/0.28.2/yrs".to_owned(),
            why: None,
        },
        WebArchiveListItem {
            bytes: 209_100,
            captured_at: SCENE_NOW_I64 - (26 * HOUR_MS as i64),
            credentialed: true,
            engine: "local".to_owned(),
            excerpt: Some("Comparing native GPU layout pipelines with DOM composition on macOS displays.".to_owned()),
            formats: partial_formats,
            id: "arch-03".to_owned(),
            lang: Some("en".to_owned()),
            later: true,
            latest_call_id: Some("call-arch-03".to_owned()),
            latest_snapshot: Some("snap-03".to_owned()),
            note: None,
            offline_here: true,
            offline_pin: false,
            project: Some("rune-port".to_owned()),
            read_at: None,
            site: "lwn.net".to_owned(),
            snapshots: 1,
            snippet: None,
            status: "partial".to_owned(),
            tags: vec!["gpu".to_owned(), "layout".to_owned()],
            thumb_blob: None,
            title: "Subpixel Text Shaping in Native GPU Toolkits".to_owned(),
            url: "https://lwn.net/Articles/984120/".to_owned(),
            url_key: "lwn.net/Articles/984120".to_owned(),
            why: Some("Subscriber paywall truncated full HTML".to_owned()),
        },
        WebArchiveListItem {
            bytes: 518_000,
            captured_at: SCENE_NOW_I64 - (2 * DAY_MS as i64),
            credentialed: false,
            engine: "local".to_owned(),
            excerpt: Some("Model Context Protocol specification for stdio and streamable HTTP transports.".to_owned()),
            formats: ok_formats(),
            id: "arch-04".to_owned(),
            lang: Some("en".to_owned()),
            later: false,
            latest_call_id: Some("call-arch-04".to_owned()),
            latest_snapshot: Some("snap-04".to_owned()),
            note: None,
            offline_here: true,
            offline_pin: true,
            project: Some("theuth".to_owned()),
            read_at: None,
            site: "modelcontextprotocol.io".to_owned(),
            snapshots: 3,
            snippet: None,
            status: "preserved".to_owned(),
            tags: vec!["mcp".to_owned(), "spec".to_owned()],
            thumb_blob: None,
            title: "MCP Transport & Tool Capability Spec".to_owned(),
            url: "https://modelcontextprotocol.io/specification".to_owned(),
            url_key: "modelcontextprotocol.io/specification".to_owned(),
            why: None,
        },
        WebArchiveListItem {
            bytes: 164_500,
            captured_at: SCENE_NOW_I64 - (4 * DAY_MS as i64),
            credentialed: false,
            engine: "local".to_owned(),
            excerpt: Some("OSC 133 semantic prompt marks for terminal command segmentation and replay.".to_owned()),
            formats: ok_formats(),
            id: "arch-05".to_owned(),
            lang: Some("en".to_owned()),
            later: false,
            latest_call_id: Some("call-arch-05".to_owned()),
            latest_snapshot: Some("snap-05".to_owned()),
            note: None,
            offline_here: true,
            offline_pin: false,
            project: Some("theuth".to_owned()),
            read_at: None,
            site: "gitlab.freedesktop.org".to_owned(),
            snapshots: 1,
            snippet: None,
            status: "preserved".to_owned(),
            tags: vec!["terminal".to_owned(), "osc133".to_owned()],
            thumb_blob: None,
            title: "FinalTerm & OSC 133 Shell Integration Spec".to_owned(),
            url: "https://gitlab.freedesktop.org/Per_Bothner/specifications".to_owned(),
            url_key: "gitlab.freedesktop.org/Per_Bothner/specifications".to_owned(),
            why: None,
        },
        WebArchiveListItem {
            bytes: 94_200,
            captured_at: SCENE_NOW_I64 - (8 * MIN_MS as i64),
            credentialed: false,
            engine: "local".to_owned(),
            excerpt: Some("Capturing latest snapshot of Bitwarden Send end-to-end encryption whitepaper.".to_owned()),
            formats: capturing_formats,
            id: "arch-06".to_owned(),
            lang: Some("en".to_owned()),
            later: false,
            latest_call_id: Some("call-arch-06".to_owned()),
            latest_snapshot: Some("snap-06".to_owned()),
            note: None,
            offline_here: false,
            offline_pin: false,
            project: Some("theuth".to_owned()),
            read_at: None,
            site: "bitwarden.com".to_owned(),
            snapshots: 1,
            snippet: None,
            status: "capturing".to_owned(),
            tags: vec!["security".to_owned(), "vault".to_owned()],
            thumb_blob: None,
            title: "Bitwarden Security Whitepaper & Send Model".to_owned(),
            url: "https://bitwarden.com/help/bitwarden-security-white-paper/".to_owned(),
            url_key: "bitwarden.com/help/bitwarden-security-white-paper".to_owned(),
            why: None,
        },
    ]
}

/// Populate all 14 unified library sources (strictly NO secrets!).
fn seed_all_14_library_sources(s: &mut State) {
    let mut by_source: BTreeMap<&'static str, LibrarySourceState> = BTreeMap::new();

    // 1. artifacts (3)
    by_source.insert(
        "artifacts",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![
                make_row(
                    "artifact:art-call-01",
                    "art-call-01",
                    LibraryItemType::Artifact,
                    Some("markdown"),
                    "Surface 4 Parity Audit",
                    Some("Markdown · 8.4 KB · sess-01"),
                    Some("v3"),
                    Some("theuth"),
                    SCENE_NOW_MS - 12 * MIN_MS,
                    "/artifacts/art-call-01",
                    Some(TileKind::Artifact),
                ),
                make_row(
                    "artifact:art-call-02",
                    "art-call-02",
                    LibraryItemType::Artifact,
                    Some("mermaid"),
                    "Doc Sync Sequence Diagram",
                    Some("Mermaid · 2.1 KB · sess-01"),
                    Some("v1"),
                    Some("theuth"),
                    SCENE_NOW_MS - 3 * HOUR_MS,
                    "/artifacts/art-call-02",
                    Some(TileKind::Diagram),
                ),
                make_row(
                    "artifact:art-call-03",
                    "art-call-03",
                    LibraryItemType::Artifact,
                    Some("csv"),
                    "Render Frame Timings",
                    Some("CSV · 14.2 KB · sess-02"),
                    Some("v2"),
                    Some("rune-port"),
                    SCENE_NOW_MS - 2 * DAY_MS,
                    "/artifacts/art-call-03",
                    Some(TileKind::Artifact),
                ),
            ],
        },
    );

    // 2. web_archives (6)
    let archive_rows: Vec<LibraryRow> = sample_archive_items()
        .into_iter()
        .enumerate()
        .map(|(i, item)| {
            let mut r = make_row(
                &format!("archive:{}", item.id),
                &item.id,
                LibraryItemType::Archive,
                Some(item.status.as_str()),
                &item.title,
                Some(&item.url),
                Some(&format!("{} snap{}", item.snapshots, if item.snapshots == 1 { "" } else { "s" })),
                item.project.as_deref(),
                item.captured_at.max(0) as u64,
                &format!("/archives/{}", item.id),
                Some(TileKind::Archive),
            );
            r.site = Some(item.site);
            r.pinned = item.offline_pin;
            r.status_label = Some(item.status.clone());
            r.status_tone = Some(match item.status.as_str() {
                "preserved" => RowStatusTone::Ok,
                "partial" => RowStatusTone::Warn,
                "capturing" => RowStatusTone::Info,
                _ => RowStatusTone::Error,
            });
            r.thumbnail_b64 = match i {
                0 => Some(THUMB_PNG_FAIENCE.to_owned()),
                1 => Some(THUMB_PNG_OCHRE.to_owned()),
                _ => None,
            };
            r
        })
        .collect();
    by_source.insert(
        "web_archives",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: archive_rows,
        },
    );

    // 3. knowledge (3)
    by_source.insert(
        "knowledge",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![
                make_row(
                    "knowledge:architecture/doc-sync",
                    "architecture/doc-sync",
                    LibraryItemType::Knowledge,
                    Some("architecture"),
                    "Engine Yjs Doc Sync Protocol",
                    Some("architecture/doc-sync · 2 backlinks"),
                    Some("verified"),
                    Some("theuth"),
                    SCENE_NOW_MS - 45 * MIN_MS,
                    "/knowledge/architecture/doc-sync",
                    Some(TileKind::View),
                ),
                make_row(
                    "knowledge:architecture/vault-isolation",
                    "architecture/vault-isolation",
                    LibraryItemType::Knowledge,
                    Some("architecture"),
                    "Secrets Vault Isolation Boundary",
                    Some("architecture/vault-isolation"),
                    Some("tidy"),
                    Some("theuth"),
                    SCENE_NOW_MS - 27 * HOUR_MS,
                    "/knowledge/architecture/vault-isolation",
                    Some(TileKind::View),
                ),
                make_row(
                    "knowledge:guides/scene-verification",
                    "guides/scene-verification",
                    LibraryItemType::Knowledge,
                    Some("guide"),
                    "Headless Scene Verification Guide",
                    Some("guides/scene-verification"),
                    Some("fresh"),
                    Some("rune-port"),
                    SCENE_NOW_MS - 5 * DAY_MS,
                    "/knowledge/guides/scene-verification",
                    Some(TileKind::View),
                ),
            ],
        },
    );

    // 4. skills (5)
    by_source.insert(
        "skills",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![
                make_row(
                    "skill:rune-ui-parity",
                    "rune-ui-parity",
                    LibraryItemType::Skill,
                    Some("always"),
                    "rune-ui-parity",
                    Some("Verify pixel, layout, and keyboard parity against React"),
                    Some("always"),
                    None,
                    SCENE_NOW_MS - 22 * MIN_MS,
                    "/skills/rune-ui-parity",
                    Some(TileKind::Skill),
                ),
                make_row(
                    "skill:yjs-doc-sync",
                    "yjs-doc-sync",
                    LibraryItemType::Skill,
                    Some("manual"),
                    "yjs-doc-sync",
                    Some("Encode and inspect yrs 0.28.2 V1 diffs and XmlFragments"),
                    Some("theuth-skills"),
                    None,
                    SCENE_NOW_MS - 6 * HOUR_MS,
                    "/skills/yjs-doc-sync",
                    Some(TileKind::Skill),
                ),
                make_row(
                    "skill:rust-perf-audit",
                    "rust-perf-audit",
                    LibraryItemType::Skill,
                    Some("manual"),
                    "rust-perf-audit",
                    Some("Profile frame timings, allocations, and text layout caches"),
                    Some("local"),
                    None,
                    SCENE_NOW_MS - 3 * DAY_MS,
                    "/skills/rust-perf-audit",
                    Some(TileKind::Skill),
                ),
                make_row(
                    "skill:release-triage",
                    "release-triage",
                    LibraryItemType::Skill,
                    Some("manual"),
                    "release-triage",
                    Some("Generate release notes and check migration invariants"),
                    Some("theuth-skills"),
                    None,
                    SCENE_NOW_MS - 9 * DAY_MS,
                    "/skills/release-triage",
                    Some(TileKind::Skill),
                ),
                make_row(
                    "skill:svg-craft",
                    "svg-craft",
                    LibraryItemType::Skill,
                    Some("manual"),
                    "svg-craft",
                    Some("Build, trace, and verify crisp vector icons and diagrams"),
                    Some("system"),
                    None,
                    SCENE_NOW_MS - 14 * DAY_MS,
                    "/skills/svg-craft",
                    Some(TileKind::Skill),
                ),
            ],
        },
    );

    // 5. notes (3)
    by_source.insert(
        "notes",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![
                make_row(
                    "note:note-01",
                    "note-01",
                    LibraryItemType::Note,
                    Some("note"),
                    "Surface 4 Library & Viewers Plan",
                    Some("Yjs collaborative note · 9 blocks"),
                    Some("3.2 KB"),
                    Some("theuth"),
                    SCENE_NOW_MS - 18 * MIN_MS,
                    "/notes/note-01",
                    Some(TileKind::Note),
                ),
                make_row(
                    "note:note-02",
                    "note-02",
                    LibraryItemType::Note,
                    Some("note"),
                    "Sprint 14 Parity Retrospective",
                    Some("Decisions & follow-up actions"),
                    Some("1.9 KB"),
                    Some("theuth"),
                    SCENE_NOW_MS - 29 * HOUR_MS,
                    "/notes/note-02",
                    Some(TileKind::Note),
                ),
                make_row(
                    "note:note-03",
                    "note-03",
                    LibraryItemType::Note,
                    Some("note"),
                    "SQLite Terminal Retention Notes",
                    Some("GC policy & zstd compression benchmarks"),
                    Some("2.4 KB"),
                    Some("rune-port"),
                    SCENE_NOW_MS - 11 * DAY_MS,
                    "/notes/note-03",
                    Some(TileKind::Note),
                ),
            ],
        },
    );

    // 6. boards (2) — canonical route is /notes/<doc_id>
    by_source.insert(
        "boards",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![
                make_row(
                    "board:board-01",
                    "board-01",
                    LibraryItemType::Board,
                    Some("board"),
                    "Engine Doc Sync Architecture",
                    Some("Board · 3 sections · 2 code anchors"),
                    Some("4.8 KB"),
                    Some("theuth"),
                    SCENE_NOW_MS - 52 * MIN_MS,
                    "/notes/board-01",
                    Some(TileKind::Note),
                ),
                make_row(
                    "board:board-02",
                    "board-02",
                    LibraryItemType::Board,
                    Some("board"),
                    "Trellis Split-Pane Layout Walk",
                    Some("Board · 4 sections · interactive tour"),
                    Some("5.1 KB"),
                    Some("rune-port"),
                    SCENE_NOW_MS - 4 * DAY_MS,
                    "/notes/board-02",
                    Some(TileKind::Note),
                ),
            ],
        },
    );

    // 7. whiteboards (2)
    by_source.insert(
        "whiteboards",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![
                make_row(
                    "whiteboard:wb-01",
                    "wb-01",
                    LibraryItemType::Whiteboard,
                    Some("canvas"),
                    "Surface 4 Spatial Map",
                    Some("2 frames · 5 cards · 3 links · 2 strokes"),
                    Some("Synced"),
                    Some("theuth"),
                    SCENE_NOW_MS - 25 * MIN_MS,
                    "/whiteboards/wb-01",
                    Some(TileKind::Whiteboard),
                ),
                make_row(
                    "whiteboard:wb-02",
                    "wb-02",
                    LibraryItemType::Whiteboard,
                    Some("canvas"),
                    "Mesh Sync Topology",
                    Some("3 frames · 7 cards · 6 links"),
                    Some("Synced"),
                    Some("theuth"),
                    SCENE_NOW_MS - 6 * DAY_MS,
                    "/whiteboards/wb-02",
                    Some(TileKind::Whiteboard),
                ),
            ],
        },
    );

    // 8. decks (2)
    let mut deck_row_1 = make_row(
        "deck:deck-01",
        "deck-01",
        LibraryItemType::Deck,
        Some("live"),
        "Engine Ops Telemetry",
        Some("4 sections · streaming every 30s"),
        Some("Live"),
        Some("theuth"),
        SCENE_NOW_MS - 6 * MIN_MS,
        "/decks/deck-01",
        Some(TileKind::Deck),
    );
    deck_row_1.status_label = Some("live".to_owned());
    deck_row_1.status_tone = Some(RowStatusTone::Active);
    deck_row_1.pinned = true;

    let mut deck_row_2 = make_row(
        "deck:deck-02",
        "deck-02",
        LibraryItemType::Deck,
        Some("scheduled"),
        "Release Readiness Deck",
        Some("3 sections · scheduled hourly"),
        Some("Idle"),
        Some("rune-port"),
        SCENE_NOW_MS - 31 * HOUR_MS,
        "/decks/deck-02",
        Some(TileKind::Deck),
    );
    deck_row_2.status_label = Some("idle".to_owned());
    deck_row_2.status_tone = Some(RowStatusTone::Ok);

    by_source.insert(
        "decks",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![deck_row_1, deck_row_2],
        },
    );

    // 9. terminals (live, 2)
    let mut term_live_1 = make_row(
        "terminal:live:pty-01",
        "pty-01",
        LibraryItemType::Terminal,
        Some("live"),
        "cargo watch — engine",
        Some("~/Develop/theuth · 120x36"),
        Some("running"),
        Some("theuth"),
        SCENE_NOW_MS - 4 * MIN_MS,
        "/terminals",
        Some(TileKind::Terminals),
    );
    term_live_1.status_label = Some("running".to_owned());
    term_live_1.status_tone = Some(RowStatusTone::Active);

    let mut term_live_2 = make_row(
        "terminal:live:pty-02",
        "pty-02",
        LibraryItemType::Terminal,
        Some("live"),
        "zsh — MacBook Pro",
        Some("~/Develop/theuth-rune-lib · 120x36"),
        Some("running"),
        Some("rune-port"),
        SCENE_NOW_MS - 2 * HOUR_MS,
        "/terminals",
        Some(TileKind::Terminals),
    );
    term_live_2.status_label = Some("running".to_owned());
    term_live_2.status_tone = Some(RowStatusTone::Ok);

    by_source.insert(
        "terminals",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![term_live_1, term_live_2],
        },
    );

    // 10. terminal_history (2)
    let mut term_hist_1 = make_row(
        "terminal:hist:01J9TERMHIST00000000000001",
        "01J9TERMHIST00000000000001",
        LibraryItemType::Terminal,
        Some("history"),
        "cargo test -p document --lib",
        Some("exited 0 · 3 commands · 4.8s"),
        Some("pinned"),
        Some("theuth"),
        SCENE_NOW_MS - 95 * MIN_MS,
        "/terminals/01J9TERMHIST00000000000001",
        Some(TileKind::Terminals),
    );
    term_hist_1.pinned = true;
    term_hist_1.status_label = Some("exited 0".to_owned());
    term_hist_1.status_tone = Some(RowStatusTone::Ok);

    let mut term_hist_2 = make_row(
        "terminal:hist:01J9TERMHIST00000000000002",
        "01J9TERMHIST00000000000002",
        LibraryItemType::Terminal,
        Some("history"),
        "python3 tools/overflow.py --all",
        Some("exited 0 · 1 command · 12.1s"),
        Some("history"),
        Some("rune-port"),
        SCENE_NOW_MS - 25 * HOUR_MS,
        "/terminals/01J9TERMHIST00000000000002",
        Some(TileKind::Terminals),
    );
    term_hist_2.status_label = Some("exited 0".to_owned());
    term_hist_2.status_tone = Some(RowStatusTone::Ok);

    by_source.insert(
        "terminal_history",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![term_hist_1, term_hist_2],
        },
    );

    // 11. notebooks (2)
    by_source.insert(
        "notebooks",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![
                make_row(
                    "notebook:nb-01",
                    "nb-01",
                    LibraryItemType::Notebook,
                    Some("notebook"),
                    "Rune Port Research",
                    Some("3 sources · 2 notes · 1 chat"),
                    Some("Active"),
                    Some("theuth"),
                    SCENE_NOW_MS - 40 * MIN_MS,
                    "/notebooks/nb-01",
                    Some(TileKind::View),
                ),
                make_row(
                    "notebook:nb-02",
                    "nb-02",
                    LibraryItemType::Notebook,
                    Some("notebook"),
                    "Security Audit Q4",
                    Some("5 sources · 3 notes · 2 chats"),
                    Some("Review"),
                    Some("theuth"),
                    SCENE_NOW_MS - 5 * DAY_MS,
                    "/notebooks/nb-02",
                    Some(TileKind::View),
                ),
            ],
        },
    );

    // 12. asks (2)
    by_source.insert(
        "asks",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![
                make_row(
                    "ask:ask-sess-01",
                    "ask-sess-01",
                    LibraryItemType::Ask,
                    Some("ask"),
                    "Compare yrs V1 update size vs JSON snapshots",
                    Some("Across 2 notebooks · 4 citations"),
                    Some("Done"),
                    Some("theuth"),
                    SCENE_NOW_MS - 2 * HOUR_MS,
                    "/ask/ask-sess-01",
                    Some(TileKind::View),
                ),
                make_row(
                    "ask:ask-sess-02",
                    "ask-sess-02",
                    LibraryItemType::Ask,
                    Some("ask"),
                    "Audit every Vault unseal code path",
                    Some("Across Security Audit Q4 · 6 citations"),
                    Some("Done"),
                    Some("theuth"),
                    SCENE_NOW_MS - 7 * DAY_MS,
                    "/ask/ask-sess-02",
                    Some(TileKind::View),
                ),
            ],
        },
    );

    // 13. meetings (2)
    let mut mtg_row_1 = make_row(
        "meeting:mtg-01",
        "mtg-01",
        LibraryItemType::Meeting,
        Some("review"),
        "Weekly Architecture Sync",
        Some("Zoom · 34m · 3 briefs"),
        Some("Review"),
        Some("theuth"),
        SCENE_NOW_MS - 70 * MIN_MS,
        "/meetings/mtg-01",
        Some(TileKind::View),
    );
    mtg_row_1.status_label = Some("review".to_owned());
    mtg_row_1.status_tone = Some(RowStatusTone::Info);

    let mut mtg_row_2 = make_row(
        "meeting:mtg-02",
        "mtg-02",
        LibraryItemType::Meeting,
        Some("done"),
        "Design Review: Vault UX",
        Some("Meet · 22m · 2 briefs"),
        Some("Done"),
        Some("theuth"),
        SCENE_NOW_MS - 3 * DAY_MS,
        "/meetings/mtg-02",
        Some(TileKind::View),
    );
    mtg_row_2.status_label = Some("done".to_owned());
    mtg_row_2.status_tone = Some(RowStatusTone::Ok);

    by_source.insert(
        "meetings",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![mtg_row_1, mtg_row_2],
        },
    );

    // 14. briefs (2)
    by_source.insert(
        "briefs",
        LibrarySourceState {
            loading: false,
            loaded: true,
            error: None,
            rows: vec![
                make_row(
                    "brief:brief-01",
                    "brief-01",
                    LibraryItemType::Brief,
                    Some("auto"),
                    "DocSync Offline Queue Design",
                    Some("Weekly Architecture Sync · 3 key points"),
                    Some("Auto"),
                    Some("theuth"),
                    SCENE_NOW_MS - 72 * MIN_MS,
                    "/meetings/briefs",
                    Some(TileKind::View),
                ),
                make_row(
                    "brief:brief-02",
                    "brief-02",
                    LibraryItemType::Brief,
                    Some("request"),
                    "Secrets Vault Isolation Guarantees",
                    Some("Weekly Architecture Sync · 3 key points"),
                    Some("Request"),
                    Some("theuth"),
                    SCENE_NOW_MS - 75 * MIN_MS,
                    "/meetings/briefs",
                    Some(TileKind::View),
                ),
            ],
        },
    );

    s.library.items.by_source = by_source;
    s.library.items.revision = 1;
    s.library.items.now_ms = SCENE_NOW_MS;
    s.library.items.started = true;
}

/// Build a real `yrs::Doc` with `"document-store"` XmlFragment matching `DocBlock`s, and install
/// both `s.doc_sync.channels[doc_id]` and `s.viewers.editor.docs[doc_id]`.
fn seed_yjs_document(
    s: &mut State,
    doc_id: &str,
    title: &str,
    kind: &str,
    project: Option<&str>,
    blocks: Vec<DocBlock>,
    focused_block_id: Option<&str>,
    peers: BTreeMap<String, PeerPresence>,
) {
    let doc = Doc::new();
    {
        let frag = doc.get_or_insert_xml_fragment("document-store");
        let mut txn = doc.transact_mut();
        let group = frag.push_back(&mut txn, XmlElementPrelim::empty("blockGroup"));
        for blk in &blocks {
            let container = group.push_back(&mut txn, XmlElementPrelim::empty("blockContainer"));
            container.insert_attribute(&mut txn, "id", blk.id.clone());
            match &blk.kind {
                DocBlockKind::Heading(level) => {
                    let el = container.push_back(&mut txn, XmlElementPrelim::empty("heading"));
                    el.insert_attribute(&mut txn, "level", level.to_string());
                    el.push_back(&mut txn, XmlTextPrelim::new(blk.text.as_str()));
                }
                DocBlockKind::Paragraph => {
                    let el = container.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
                    el.push_back(&mut txn, XmlTextPrelim::new(blk.text.as_str()));
                }
                DocBlockKind::BulletListItem => {
                    let el =
                        container.push_back(&mut txn, XmlElementPrelim::empty("bulletListItem"));
                    el.push_back(&mut txn, XmlTextPrelim::new(blk.text.as_str()));
                }
                DocBlockKind::NumberedListItem => {
                    let el =
                        container.push_back(&mut txn, XmlElementPrelim::empty("numberedListItem"));
                    el.push_back(&mut txn, XmlTextPrelim::new(blk.text.as_str()));
                }
                DocBlockKind::CheckListItem { checked } => {
                    let el =
                        container.push_back(&mut txn, XmlElementPrelim::empty("checkListItem"));
                    el.insert_attribute(
                        &mut txn,
                        "checked",
                        if *checked { "true" } else { "false" }.to_owned(),
                    );
                    el.push_back(&mut txn, XmlTextPrelim::new(blk.text.as_str()));
                }
                DocBlockKind::Quote => {
                    let el = container.push_back(&mut txn, XmlElementPrelim::empty("quote"));
                    el.push_back(&mut txn, XmlTextPrelim::new(blk.text.as_str()));
                }
                DocBlockKind::CodeBlock { language } => {
                    let el = container.push_back(&mut txn, XmlElementPrelim::empty("codeBlock"));
                    el.insert_attribute(&mut txn, "language", language.clone());
                    el.push_back(&mut txn, XmlTextPrelim::new(blk.text.as_str()));
                }
                DocBlockKind::Frontmatter => {
                    let el = container.push_back(&mut txn, XmlElementPrelim::empty("frontmatter"));
                    el.push_back(&mut txn, XmlTextPrelim::new(blk.text.as_str()));
                }
                DocBlockKind::Divider => {
                    let _ = container.push_back(&mut txn, XmlElementPrelim::empty("divider"));
                }
                DocBlockKind::Image { url, caption } => {
                    let el = container.push_back(&mut txn, XmlElementPrelim::empty("image"));
                    el.insert_attribute(&mut txn, "url", url.clone());
                    el.insert_attribute(&mut txn, "caption", caption.clone());
                }
                DocBlockKind::File { url, name, .. } => {
                    let el = container.push_back(&mut txn, XmlElementPrelim::empty("file"));
                    el.insert_attribute(&mut txn, "url", url.clone());
                    el.insert_attribute(&mut txn, "name", name.clone());
                }
                DocBlockKind::Table => {
                    let el = container.push_back(&mut txn, XmlElementPrelim::empty("table"));
                    el.push_back(&mut txn, XmlTextPrelim::new(blk.text.as_str()));
                }
            }
        }
    }

    let mut ch = DocChannel::new(doc_id.to_owned());
    ch.doc = doc;
    ch.conn = DocConnectionState::Synced;
    ch.save_status = SaveStatusKind::Saved;
    ch.revision = 1;
    ch.last_saved_ms = SCENE_NOW_MS as f64 - 15_000.0;
    ch.awareness.peers = peers;
    ch.meta = Some(DocSnapshotMeta {
        id: doc_id.to_owned(),
        title: title.to_owned(),
        kind: kind.to_owned(),
        project: project.map(str::to_owned),
        updated_ms: SCENE_NOW_MS - 18 * MIN_MS,
        created_ms: SCENE_NOW_MS - 4 * DAY_MS,
        author_names: BTreeMap::from([
            ("owner".to_owned(), "Sky".to_owned()),
            ("peer-ada".to_owned(), "Ada".to_owned()),
        ]),
    });
    s.doc_sync.channels.insert(doc_id.to_owned(), ch);
    s.doc_sync.revision = s.doc_sync.revision.saturating_add(1);

    let mut inst = DocEditorInstance::default();
    inst.blocks = blocks;
    inst.yjs_revision = 1;
    inst.focused_block_id = focused_block_id.map(str::to_owned);
    inst.active_marks = InlineMarks::default();
    s.viewers.editor.docs.insert(doc_id.to_owned(), inst);
}

fn blk(id: &str, kind: DocBlockKind, text: &str) -> DocBlock {
    DocBlock {
        id: id.to_owned(),
        kind,
        text: text.to_owned(),
        indent: 0,
        children: Vec::new(),
    }
}

fn make_doc_summary(
    id: &str,
    title: &str,
    kind: DocKind,
    binding: Binding,
    project: Option<&str>,
    bytes: i64,
    updated_ms: i64,
) -> DocSummary {
    DocSummary {
        binding,
        bytes,
        created_ms: SCENE_NOW_I64 - 5 * DAY_MS as i64,
        id: id.to_owned(),
        kind,
        project: project.map(str::to_owned),
        title: title.to_owned(),
        updated_ms,
    }
}

// ---------------------------------------------------------------------------
// 1–3. Unified Library (`/library`), Omnibox, WebArchive Grid
// ---------------------------------------------------------------------------

fn seed_library_home(s: &mut State) {
    prepare_library_base(s, "/library");
    seed_all_14_library_sources(s);

    s.library.ui.tokens.clear();
    s.library.ui.free_text.clear();
    s.library.ui.sort = LibrarySort::Updated;
    s.library.ui.archive_layout = ArchiveLayoutMode::Grid;
    // Highlight/hover preview on the top row.
    s.library.ui.selected_index = Some(0);
    s.library.ui.new_menu_open = false;
    s.library.ui.archive_url_open = false;
    s.library.ui.row_menu_key = None;
    s.library.ui.delete_confirm_key = None;
    s.library.ui.space_lens_bypassed = false;

    s.library.omnibox.draft.clear();
    s.library.omnibox.focused = false;
    s.library.omnibox.dropdown_open = false;
    s.library.omnibox.active_suggestion = 0;
}

pub fn scene_library_home(s: &mut State) {
    seed_library_home(s);
}

pub fn scene_library_home_dark(s: &mut State) {
    seed_library_home(s);
}

pub fn scene_library_omnibox(s: &mut State) {
    seed_library_home(s);
    s.library.ui.tokens = vec![
        FilterToken::Type(LibraryItemType::Note),
        FilterToken::Project("theuth".to_owned()),
        FilterToken::Updated(UpdatedWindow::Days(7)),
    ];
    s.library.ui.free_text.clear();
    s.library.omnibox.draft = "sub:".to_owned();
    s.library.omnibox.focused = true;
    s.library.omnibox.dropdown_open = true;
    s.library.omnibox.active_suggestion = 0;
}

pub fn scene_library_archive_grid(s: &mut State) {
    seed_library_home(s);
    s.route = Route::View("/library?q=type:archive".to_owned());
    s.library.ui.tokens = vec![FilterToken::Type(LibraryItemType::Archive)];
    s.library.ui.archive_layout = ArchiveLayoutMode::Grid;
    s.library.ui.selected_index = None;

    // Seed WebArchiveDetail records for all 6 archived pages so card metadata & thumbnails resolve.
    for item in sample_archive_items() {
        let id = item.id.clone();
        let mut rec = ArchiveOpenRecord::default();
        rec.detail = Some(WebArchiveDetail {
            item,
            manifest: None,
            snapshots: Vec::new(),
        });
        s.viewers.webarchive.by_id.insert(id, rec);
    }
}

// ---------------------------------------------------------------------------
// 4. Tools (`/tools`)
// ---------------------------------------------------------------------------

fn seed_library_tools(s: &mut State) {
    prepare_library_base(s, "/tools");

    s.library.tools.loaded = true;
    s.library.tools.loading = false;
    s.library.tools.error = None;
    s.library.tools.active_tab = ToolsTab::Mcp;
    s.library.tools.query.clear();
    s.library.tools.expanded_server = Some("github".to_owned());

    s.library.tools.mcp_servers = vec![
        McpServer {
            auth: McpAuth::LoggedIn,
            connected: true,
            everywhere: true,
            gate: None,
            home: Some("local".to_owned()),
            home_here: true,
            home_name: Some("MacBook Pro".to_owned()),
            name: "github".to_owned(),
            reason: None,
            repo: Some("github/github-mcp-server".to_owned()),
            state: McpState::Running,
            tools: vec![
                McpToolInfo {
                    action: PolicyAction::Allow,
                    description: "List open pull requests and CI checks for a repository.".to_owned(),
                    gate: None,
                    hidden: false,
                    name: "list_pull_requests".to_owned(),
                    registered: Some("github__list_pull_requests".to_owned()),
                    risk: Risk::ReadOnly,
                },
                McpToolInfo {
                    action: PolicyAction::Allow,
                    description: "Fetch an issue with labels, assignees, and recent comments.".to_owned(),
                    gate: None,
                    hidden: false,
                    name: "get_issue".to_owned(),
                    registered: Some("github__get_issue".to_owned()),
                    risk: Risk::ReadOnly,
                },
                McpToolInfo {
                    action: PolicyAction::Ask,
                    description: "Create a new pull request against the target base branch.".to_owned(),
                    gate: None,
                    hidden: false,
                    name: "create_pull_request".to_owned(),
                    registered: Some("github__create_pull_request".to_owned()),
                    risk: Risk::Mutating,
                },
                McpToolInfo {
                    action: PolicyAction::Ask,
                    description: "Permanently delete a remote git branch from the repository.".to_owned(),
                    gate: None,
                    hidden: false,
                    name: "delete_branch".to_owned(),
                    registered: Some("github__delete_branch".to_owned()),
                    risk: Risk::Destructive,
                },
            ],
        },
        McpServer {
            auth: McpAuth::LoggedIn,
            connected: false,
            everywhere: false,
            gate: None,
            home: Some("local".to_owned()),
            home_here: true,
            home_name: Some("MacBook Pro".to_owned()),
            name: "linear".to_owned(),
            reason: Some("Connecting stdio transport…".to_owned()),
            repo: Some("linear/linear-mcp".to_owned()),
            state: McpState::Connecting,
            tools: Vec::new(),
        },
        McpServer {
            auth: McpAuth::Required,
            connected: false,
            everywhere: false,
            gate: None,
            home: Some("local".to_owned()),
            home_here: true,
            home_name: Some("MacBook Pro".to_owned()),
            name: "postgres-prod".to_owned(),
            reason: Some("OAuth token expired — re-authenticate to reconnect".to_owned()),
            repo: None,
            state: McpState::Error,
            tools: Vec::new(),
        },
    ];

    s.library.tools.builtins = vec![
        BuiltinTool {
            action: Some(PolicyAction::Allow),
            description: "Read file contents from the active workspace.".to_owned(),
            direct: true,
            disabled: false,
            hidden: false,
            name: "read_file".to_owned(),
            risk: Risk::ReadOnly,
            secret_asks: None,
        },
        BuiltinTool {
            action: Some(PolicyAction::Allow),
            description: "Apply targeted edits to workspace files.".to_owned(),
            direct: true,
            disabled: false,
            hidden: false,
            name: "file_edit".to_owned(),
            risk: Risk::Mutating,
            secret_asks: None,
        },
        BuiltinTool {
            action: Some(PolicyAction::Ask),
            description: "Run shell commands inside the project sandbox.".to_owned(),
            direct: true,
            disabled: false,
            hidden: false,
            name: "run_shell".to_owned(),
            risk: Risk::Destructive,
            secret_asks: None,
        },
        BuiltinTool {
            action: Some(PolicyAction::Allow),
            description: "Search public web pages and documentation.".to_owned(),
            direct: true,
            disabled: false,
            hidden: false,
            name: "search_web".to_owned(),
            risk: Risk::ReadOnly,
            secret_asks: None,
        },
        BuiltinTool {
            action: Some(PolicyAction::Ask),
            description: "Request one-time reveal of a vault secret.".to_owned(),
            direct: true,
            disabled: false,
            hidden: false,
            name: "secret_show".to_owned(),
            risk: Risk::Destructive,
            secret_asks: Some(vec!["github/deploy-token".to_owned()]),
        },
    ];

    s.library.tools.categories = vec![
        ToolCategoryInfo {
            builtin_count: 6,
            builtin_tools: vec!["read_file".to_owned(), "file_edit".to_owned()],
            custom: false,
            default_enabled: true,
            description: "Workspace file inspection, editing, and diffing.".to_owned(),
            hidden: false,
            id: "files".to_owned(),
            label: "Files & Code".to_owned(),
            mcp_servers: vec!["github".to_owned()],
        },
        ToolCategoryInfo {
            builtin_count: 4,
            builtin_tools: vec!["run_shell".to_owned()],
            custom: false,
            default_enabled: true,
            description: "Interactive PTYs, shell jobs, and build commands.".to_owned(),
            hidden: false,
            id: "shell".to_owned(),
            label: "Shell & Terminals".to_owned(),
            mcp_servers: Vec::new(),
        },
        ToolCategoryInfo {
            builtin_count: 5,
            builtin_tools: vec!["search_web".to_owned()],
            custom: false,
            default_enabled: true,
            description: "Web search, page archival, and documentation lookup.".to_owned(),
            hidden: false,
            id: "web".to_owned(),
            label: "Web & Research".to_owned(),
            mcp_servers: vec!["linear".to_owned()],
        },
        ToolCategoryInfo {
            builtin_count: 3,
            builtin_tools: vec!["secret_show".to_owned()],
            custom: false,
            default_enabled: false,
            description: "Guarded vault credentials and production databases.".to_owned(),
            hidden: false,
            id: "security".to_owned(),
            label: "Vault & Data".to_owned(),
            mcp_servers: vec!["postgres-prod".to_owned()],
        },
    ];

    s.library.tools.always_ask = Some(AlwaysAskState {
        global: vec!["github__delete_branch".to_owned(), "run_shell".to_owned()],
        inherited: vec!["secret_show".to_owned()],
        session: vec!["github__create_pull_request".to_owned()],
    });
}

pub fn scene_library_tools(s: &mut State) {
    seed_library_tools(s);
}

pub fn scene_library_tools_dark(s: &mut State) {
    seed_library_tools(s);
}

// ---------------------------------------------------------------------------
// 5. Skills (`/skills/rune-ui-parity`)
// ---------------------------------------------------------------------------

fn seed_library_skills(s: &mut State) {
    prepare_library_base(s, "/skills/rune-ui-parity");

    s.library.skills.loaded = true;
    s.library.skills.loading = false;
    s.library.skills.error = None;
    s.library.skills.content_loading = false;
    s.library.skills.query.clear();
    s.library.skills.syncing = false;
    s.library.skills.edit_mode = false;

    s.library.skills.skills = vec![
        SkillMeta {
            always: true,
            description: "Verify pixel, token, and keyboard parity between React and Rune UI surfaces.".to_owned(),
            name: "rune-ui-parity".to_owned(),
            path: "skills/rune-ui-parity/SKILL.md".to_owned(),
            repo: Some("theuth/skills".to_owned()),
        },
        SkillMeta {
            always: false,
            description: "Inspect yrs 0.28.2 updates, XmlFragments, and whiteboard 7-map snapshots.".to_owned(),
            name: "yjs-doc-sync".to_owned(),
            path: "skills/yjs-doc-sync/SKILL.md".to_owned(),
            repo: Some("theuth/skills".to_owned()),
        },
        SkillMeta {
            always: false,
            description: "Profile frame render times, layout passes, and text shaping caches.".to_owned(),
            name: "rust-perf-audit".to_owned(),
            path: "skills/rust-perf-audit/SKILL.md".to_owned(),
            repo: None,
        },
        SkillMeta {
            always: false,
            description: "Triage release blockers, check schema migrations, and summarize changelogs.".to_owned(),
            name: "release-triage".to_owned(),
            path: "skills/release-triage/SKILL.md".to_owned(),
            repo: Some("theuth/skills".to_owned()),
        },
        SkillMeta {
            always: false,
            description: "Build, trace, verify, and export vector icons and diagrams in-process.".to_owned(),
            name: "svg-craft".to_owned(),
            path: "skills/system/svg-craft/SKILL.md".to_owned(),
            repo: Some("system".to_owned()),
        },
    ];

    s.library.skills.selected_name = Some("rune-ui-parity".to_owned());
    s.library.skills.selected_content = Some(SkillBody {
        name: "rune-ui-parity".to_owned(),
        files: vec![
            "SKILL.md".to_owned(),
            "references/tokens.md".to_owned(),
            "scripts/check_parity.py".to_owned(),
        ],
        body: concat!(
            "# Rune UI Parity Checklist\n\n",
            "Use this skill before signing off any Surface port from React to native Rune.\n\n",
            "## Core Verification Gates\n\n",
            "- **Visual tokens**: Use `crate::theme::Tok` semantic colors — never hardcode hex colors.\n",
            "- **Layout overflow**: Run `tools/overflow.py` on every light and dark scene; require **0 overflows**.\n",
            "- **Keyboard parity**: Confirm `⌘K`, `⌘F`, `Escape`, and arrow-key navigation match React.\n\n",
            "## Headless Snapshot Command\n\n",
            "```bash\n",
            "cargo run --bin theuth-rune -- --scene library-home --snap out/library-home.png --tree out/library-home.json\n",
            "python3 tools/overflow.py out/library-home.json\n",
            "```\n\n",
            "## Common Layout Traps\n\n",
            "1. Always put `.min_w(0.0)` on flex children that contain wrapped or truncated text.\n",
            "2. Use `rune_kit::VList` for dense feeds with more than 20 rows.\n",
            "3. Keep `s.status.bar_hidden = false` in every full-app verification scene.\n"
        )
        .to_owned(),
    });
}

pub fn scene_library_skills(s: &mut State) {
    seed_library_skills(s);
}

pub fn scene_library_skills_dark(s: &mut State) {
    seed_library_skills(s);
}

// ---------------------------------------------------------------------------
// 6. Secrets Vault (`/secrets`)
// ---------------------------------------------------------------------------

fn seed_viewer_secrets(s: &mut State) {
    prepare_library_base(s, "/secrets");

    s.viewers.secrets.loaded = true;
    s.viewers.secrets.loading = false;
    s.viewers.secrets.error = None;
    s.viewers.secrets.active_tab = VaultTab::Secrets;
    s.viewers.secrets.query.clear();
    s.viewers.secrets.category_filter = None;
    s.viewers.secrets.connection_filter = None;
    s.viewers.secrets.show_archived = false;
    s.viewers.secrets.selected_key = Some("github/deploy-token".to_owned());
    s.viewers.secrets.selected_connection = None;
    // Keep plaintext masked by default in the detail pane.
    s.viewers.secrets.revealed.clear();

    s.viewers.secrets.vault_status = Some(VaultStatus {
        asking: Vec::new(),
        engine: Some("local".to_owned()),
        error: None,
        methods: vec![
            MethodView {
                created_ms: SCENE_NOW_MS - 30 * DAY_MS,
                id: "m-keychain".to_owned(),
                kind: SecretsKind::Keychain,
                label: "macOS Keychain (Touch ID)".to_owned(),
            },
            MethodView {
                created_ms: SCENE_NOW_MS - 30 * DAY_MS,
                id: "m-password".to_owned(),
                kind: SecretsKind::Password,
                label: "Master Passphrase".to_owned(),
            },
        ],
        name: Some("MacBook Pro".to_owned()),
        password_set: true,
        state: "unsealed".to_owned(),
        unsealed_by: Some("keychain".to_owned()),
        warning: None,
    });

    s.viewers.secrets.unlock_devices = vec![UnlockDevice {
        auto: true,
        enrolled_ms: SCENE_NOW_MS - 12 * DAY_MS,
        name: "iPad Pro".to_owned(),
        node: "node-ipad-01".to_owned(),
    }];

    s.viewers.secrets.items = vec![
        SecretInfo {
            current: 3,
            expires: Some("2026-01-15".to_owned()),
            name: "github/deploy-token".to_owned(),
            note: "Fine-grained release token + TOTP 2FA (30s rotating code, 18s remaining)".to_owned(),
            source: "vault".to_owned(),
            updated: "2025-10-14T18:20:00Z".to_owned(),
            versions: vec![
                VersionInfo {
                    created: "2025-10-14T18:20:00Z".to_owned(),
                    source: "owner".to_owned(),
                    v: 3,
                },
                VersionInfo {
                    created: "2025-08-01T10:00:00Z".to_owned(),
                    source: "owner".to_owned(),
                    v: 2,
                },
                VersionInfo {
                    created: "2025-05-12T09:15:00Z".to_owned(),
                    source: "owner".to_owned(),
                    v: 1,
                },
            ],
        },
        SecretInfo {
            current: 2,
            expires: None,
            name: "openai/api-key".to_owned(),
            note: "Production inference key scoped to desktop runtime".to_owned(),
            source: "vault".to_owned(),
            updated: "2025-10-10T11:45:00Z".to_owned(),
            versions: vec![
                VersionInfo {
                    created: "2025-10-10T11:45:00Z".to_owned(),
                    source: "owner".to_owned(),
                    v: 2,
                },
                VersionInfo {
                    created: "2025-07-02T14:00:00Z".to_owned(),
                    source: "owner".to_owned(),
                    v: 1,
                },
            ],
        },
        SecretInfo {
            current: 1,
            expires: None,
            name: "stripe/webhook-secret".to_owned(),
            note: "Signing secret for billing webhook listener".to_owned(),
            source: "vault".to_owned(),
            updated: "2025-09-28T09:10:00Z".to_owned(),
            versions: vec![VersionInfo {
                created: "2025-09-28T09:10:00Z".to_owned(),
                source: "owner".to_owned(),
                v: 1,
            }],
        },
        SecretInfo {
            current: 1,
            expires: Some("2025-12-31".to_owned()),
            name: "aws/prod-mfa".to_owned(),
            note: "Root deployment role access key + hardware TOTP backup seed".to_owned(),
            source: "vault".to_owned(),
            updated: "2025-09-19T16:30:00Z".to_owned(),
            versions: vec![VersionInfo {
                created: "2025-09-19T16:30:00Z".to_owned(),
                source: "owner".to_owned(),
                v: 1,
            }],
        },
    ];

    s.viewers.secrets.connections = vec![ConnInfo {
        ask: AskInfo {
            delete: true,
            read: true,
            send: Some(true),
            write: true,
        },
        backend: "bitwarden".to_owned(),
        conn: "bitwarden-work".to_owned(),
        login: None,
        settings: ConnSettings {
            agent_may_request_login: false,
            allow_permanent_delete: false,
            allow_reveal: true,
            delete_recovery_days: 30,
            expose_password_history: false,
            expose_totp_seed: false,
            lock_after_idle_secs: 900,
            lock_on_sleep: true,
            manage_all_sends: true,
            mcp_config_refs: true,
            remember_unlock: true,
            send_link_to_agent: false,
            send_owner_only: true,
            write_scope: WriteScope::Personal,
        },
        status: ConnStatus::Ready,
        summary: "sky@theuth.dev · 42 items synced".to_owned(),
    }];

    s.viewers.secrets.sends = vec![SendRecord {
        access_count: 1,
        conn: "bitwarden-work".to_owned(),
        created_ms: SCENE_NOW_I64 - 2 * HOUR_MS as i64,
        deletion_ms: SCENE_NOW_I64 + 6 * DAY_MS as i64,
        expiration_ms: Some(SCENE_NOW_I64 + 22 * HOUR_MS as i64),
        file_bytes: None,
        file_name: None,
        has_password: true,
        id: "send-01".to_owned(),
        kind: "text".to_owned(),
        link_secret: Some("https://send.bitwarden.com/#theuth-release-handoff".to_owned()),
        max_access: Some(3),
        name: "Deploy Token Handoff".to_owned(),
        source_ref: "github/deploy-token".to_owned(),
        status: SendStatus::Active,
    }];
}

pub fn scene_viewer_secrets(s: &mut State) {
    seed_viewer_secrets(s);
}

pub fn scene_viewer_secrets_dark(s: &mut State) {
    seed_viewer_secrets(s);
}

// ---------------------------------------------------------------------------
// 7. Artifact Viewer (`/artifacts/art-call-01`)
// ---------------------------------------------------------------------------

fn seed_viewer_artifact(s: &mut State) {
    prepare_library_base(s, "/artifacts/art-call-01");

    s.viewers.artifacts.list_loaded = true;
    s.viewers.artifacts.list_loading = false;
    s.viewers.artifacts.list_error = None;
    s.viewers.artifacts.loading_detail = None;
    s.viewers.artifacts.query.clear();
    s.viewers.artifacts.show_source = false;

    let report_preview = concat!(
        "---\n",
        "name: surface-4-parity-audit\n",
        "description: Automated visual and behavioral audit across all 30 headless Rune scenes and 14 live read-only routes.\n",
        "status: pass\n",
        "---\n\n",
        "# Surface 4 Parity Audit\n\n",
        "Automated visual and behavioral audit across all 30 headless Rune scenes.\n\n",
        "## Summary Metrics\n\n",
        "| Surface Area | Scenes | Overflows | Status |\n",
        "| --- | ---: | ---: | --- |\n",
        "| Unified Library & Omnibox | 4 | 0 | Pass |\n",
        "| Tools, Skills & Vault | 6 | 0 | Pass |\n",
        "| Notes, Board & Knowledge | 6 | 0 | Pass |\n",
        "| Whiteboard & Live Deck | 4 | 0 | Pass |\n\n",
        "## Key Finding\n\n",
        "> All 14 unified library sources populate cleanly while Secrets remain strictly isolated on `/secrets`.\n"
    );

    s.viewers.artifacts.list = vec![
        Artifact {
            bytes: 8_420,
            call_id: "art-call-01".to_owned(),
            created_at: SCENE_NOW_I64 - 12 * MIN_MS as i64,
            id: "art-01".to_owned(),
            kind: RpcComposeKind::Markdown,
            media: None,
            mime: "text/markdown".to_owned(),
            name: "surface-4-parity-audit.md".to_owned(),
            origin: Some("agent".to_owned()),
            pages: None,
            path: "artifacts/surface-4-parity-audit.md".to_owned(),
            preview: Some(report_preview.to_owned()),
            project: Some("theuth".to_owned()),
            rowid: Some(101),
            session: "sess-01".to_owned(),
            source: Some("doc_export".to_owned()),
            title: "Surface 4 Parity Audit".to_owned(),
            version: 3,
        },
        Artifact {
            bytes: 2_140,
            call_id: "art-call-02".to_owned(),
            created_at: SCENE_NOW_I64 - 3 * HOUR_MS as i64,
            id: "art-02".to_owned(),
            kind: RpcComposeKind::Mermaid,
            media: None,
            mime: "text/vnd.mermaid".to_owned(),
            name: "doc-sync-sequence.mmd".to_owned(),
            origin: Some("agent".to_owned()),
            pages: None,
            path: "artifacts/doc-sync-sequence.mmd".to_owned(),
            preview: Some("sequenceDiagram\n  UI->>Engine: doc_open(id)\n  Engine-->>UI: snapshot_v1\n  UI->>Engine: doc_update(diff)".to_owned()),
            project: Some("theuth".to_owned()),
            rowid: Some(102),
            session: "sess-01".to_owned(),
            source: Some("render_visual".to_owned()),
            title: "Doc Sync Sequence Diagram".to_owned(),
            version: 1,
        },
        Artifact {
            bytes: 14_210,
            call_id: "art-call-03".to_owned(),
            created_at: SCENE_NOW_I64 - 2 * DAY_MS as i64,
            id: "art-03".to_owned(),
            kind: RpcComposeKind::Csv,
            media: None,
            mime: "text/csv".to_owned(),
            name: "render-frame-timings.csv".to_owned(),
            origin: Some("tool".to_owned()),
            pages: None,
            path: "artifacts/render-frame-timings.csv".to_owned(),
            preview: Some("scene,p50_ms,p99_ms\nlibrary-home,2.8,6.1\nviewer-whiteboard,4.1,9.4".to_owned()),
            project: Some("rune-port".to_owned()),
            rowid: Some(103),
            session: "sess-02".to_owned(),
            source: Some("benchmark".to_owned()),
            title: "Render Frame Timings".to_owned(),
            version: 2,
        },
    ];

    for art in &s.viewers.artifacts.list {
        s.viewers
            .artifacts
            .artifacts_by_call
            .insert(art.call_id.clone(), art.clone());
    }
    s.viewers.artifacts.active_call_id = Some("art-call-01".to_owned());
    s.viewers.artifacts.payload_cache.insert(
        "art-call-01".to_owned(),
        CachedPayload::Ready(DecodedPayload::Text {
            text: report_preview.to_owned(),
            raw_len: report_preview.len(),
            content_hash: 0x54f0_4a01,
        }),
    );
}

pub fn scene_viewer_artifact(s: &mut State) {
    seed_viewer_artifact(s);
}

pub fn scene_viewer_artifact_dark(s: &mut State) {
    seed_viewer_artifact(s);
}

// ---------------------------------------------------------------------------
// 8. Web Archive Viewer (`/archives/arch-01`)
// ---------------------------------------------------------------------------

fn seed_viewer_webarchive(s: &mut State) {
    prepare_library_base(s, "/archives/arch-01");

    let item = sample_archive_items().into_iter().next().unwrap();
    let formats = item.formats.clone();
    let manifest = ArtifactManifest {
        byline: Some("Martin Kleppmann, Adam Wiggins, Peter van Hardenberg, Mark McGranaghan".to_owned()),
        canonical: "https://www.inkandswitch.com/local-first/".to_owned(),
        captured_at: "2025-10-15T15:25:00Z".to_owned(),
        credentialed: false,
        engine: "local".to_owned(),
        excerpt: item.excerpt.clone(),
        final_url: "https://www.inkandswitch.com/local-first/".to_owned(),
        formats: formats.clone(),
        http: HttpMeta {
            content_type: "text/html; charset=utf-8".to_owned(),
            status: 200,
        },
        lang: Some("en".to_owned()),
        links: Some(vec![
            OutboundLink {
                text: "Yjs CRDT Framework".to_owned(),
                url: "https://docs.yjs.dev/".to_owned(),
            },
            OutboundLink {
                text: "Automerge Paper".to_owned(),
                url: "https://automerge.org/".to_owned(),
            },
            OutboundLink {
                text: "Ink & Switch Research".to_owned(),
                url: "https://www.inkandswitch.com/".to_owned(),
            },
        ]),
        modified: Some("2025-09-04T00:00:00Z".to_owned()),
        note: Some("Primary CRDT reference for doc_sync".to_owned()),
        prev: Some("snap-01a".to_owned()),
        published: Some("2019-04-16".to_owned()),
        reading_min: 14,
        session: Some("sess-01".to_owned()),
        site: "inkandswitch.com".to_owned(),
        skipped: Some(Vec::new()),
        skipped_truncated: Some(0),
        source: CaptureSource::Url,
        text_sha256: Some("8a4f9c2e1b6d70f3e2a1c4d5b6e7f8a9".to_owned()),
        title: item.title.clone(),
        url: item.url.clone(),
        url_key: item.url_key.clone(),
        v: 1,
        via: CaptureVia::Fetch,
        why: None,
        words: 3_420,
    };

    let snapshots = vec![
        WebArchiveSnapshotRow {
            archive_id: "arch-01".to_owned(),
            bytes: 435_600,
            call_id: "call-arch-01".to_owned(),
            captured_at: SCENE_NOW_I64 - 35 * MIN_MS as i64,
            checked_at: Some(SCENE_NOW_I64 - 10 * MIN_MS as i64),
            credentialed: false,
            engine: "local".to_owned(),
            formats: formats.clone(),
            id: "snap-01b".to_owned(),
            offline_here: true,
            session: Some("sess-01".to_owned()),
            source: "url".to_owned(),
            status: "preserved".to_owned(),
            word_delta: Some(42),
            words: Some(3_420),
        },
        WebArchiveSnapshotRow {
            archive_id: "arch-01".to_owned(),
            bytes: 421_100,
            call_id: "call-arch-01-prev".to_owned(),
            captured_at: SCENE_NOW_I64 - 12 * DAY_MS as i64,
            checked_at: None,
            credentialed: false,
            engine: "local".to_owned(),
            formats,
            id: "snap-01a".to_owned(),
            offline_here: true,
            session: Some("sess-01".to_owned()),
            source: "url".to_owned(),
            status: "preserved".to_owned(),
            word_delta: None,
            words: Some(3_378),
        },
    ];

    let reader_md = concat!(
        "# Local-First Software: You Own Your Data, in spite of the Cloud\n\n",
        "Cloud apps such as Google Docs and Figma have transformed how teams collaborate, ",
        "yet they place your work on servers you do not control. **Local-first software** combines ",
        "instant local responsiveness with multi-device synchronization.\n\n",
        "## Seven Ideals of Local-First Software\n\n",
        "1. **No spinners**: your work sits on local storage and opens in milliseconds.\n",
        "2. **Your work is not trapped on one device**: updates replicate cleanly across peers.\n",
        "3. **The network is optional**: offline edits merge deterministically when reconnected.\n",
        "4. **Seamless collaboration**: CRDTs resolve concurrent edits without lock contention.\n",
        "5. **The Long Now**: plain formats remain readable decades after any service shuts down.\n",
        "6. **Security and privacy by default**: end-to-end encryption keeps servers blind.\n",
        "7. **You retain ultimate ownership and control**: no vendor can revoke access to your files.\n"
    );

    let mut rec = ArchiveOpenRecord::default();
    rec.detail = Some(WebArchiveDetail {
        item,
        manifest: Some(manifest),
        snapshots,
    });
    rec.selected_snapshot_id = Some("snap-01b".to_owned());
    rec.active_tab = ArchiveViewerTab::Reader;
    rec.show_meta_drawer = false;
    rec.formats.insert(
        "reader_md".to_owned(),
        WebArchiveFormatPayload {
            bytes: reader_md.len() as u64,
            csp: None,
            data: reader_md.to_owned(),
            encoding: "utf8".to_owned(),
            format: "reader_md".to_owned(),
            h: None,
            mime: "text/markdown".to_owned(),
            truncated: Some(false),
            w: None,
        },
    );
    rec.formats.insert(
        "page_html".to_owned(),
        WebArchiveFormatPayload {
            bytes: 196,
            csp: Some("default-src 'none'; img-src data:; style-src 'unsafe-inline'".to_owned()),
            data: "<!doctype html><html><body><article><h1>Local-First Software</h1><p>Preserved offline snapshot.</p></article></body></html>".to_owned(),
            encoding: "utf8".to_owned(),
            format: "page_html".to_owned(),
            h: None,
            mime: "text/html".to_owned(),
            truncated: Some(false),
            w: None,
        },
    );
    rec.formats.insert(
        "shot".to_owned(),
        WebArchiveFormatPayload {
            bytes: 120,
            csp: None,
            data: THUMB_PNG_FAIENCE.to_owned(),
            encoding: "base64".to_owned(),
            format: "shot".to_owned(),
            h: Some(12),
            mime: "image/png".to_owned(),
            truncated: Some(false),
            w: Some(16),
        },
    );

    s.viewers.webarchive.by_id.insert("arch-01".to_owned(), rec);
}

pub fn scene_viewer_webarchive(s: &mut State) {
    seed_viewer_webarchive(s);
}

pub fn scene_viewer_webarchive_dark(s: &mut State) {
    seed_viewer_webarchive(s);
}

// ---------------------------------------------------------------------------
// 9. Note & Block Editor Viewer (`/notes/note-01`)
// ---------------------------------------------------------------------------

fn seed_notes_catalog(s: &mut State) {
    s.viewers.notes.list_loaded = true;
    s.viewers.notes.list_loading = false;
    s.viewers.notes.list_error = None;
    s.viewers.notes.docs = vec![
        make_doc_summary(
            "note-01",
            "Surface 4 Library & Viewers Plan",
            DocKind::Note,
            Binding::Note,
            Some("theuth"),
            3_240,
            SCENE_NOW_I64 - 18 * MIN_MS as i64,
        ),
        make_doc_summary(
            "note-02",
            "Sprint 14 Parity Retrospective",
            DocKind::Note,
            Binding::Note,
            Some("theuth"),
            1_920,
            SCENE_NOW_I64 - 29 * HOUR_MS as i64,
        ),
        make_doc_summary(
            "board-01",
            "Engine Doc Sync Architecture",
            DocKind::Board,
            Binding::Note,
            Some("theuth"),
            4_860,
            SCENE_NOW_I64 - 52 * MIN_MS as i64,
        ),
    ];
}

fn seed_viewer_note(s: &mut State) {
    prepare_library_base(s, "/notes/note-01");
    seed_notes_catalog(s);

    let blocks = vec![
        blk(
            "b-h1",
            DocBlockKind::Heading(1),
            "Surface 4 Library & Viewers Plan",
        ),
        blk(
            "b-p1",
            DocBlockKind::Paragraph,
            "Consolidates all 14 unified library sources, Yjs collaborative editing, and domain viewers into native Rune.",
        ),
        blk(
            "b-h2-1",
            DocBlockKind::Heading(2),
            "Implementation Checklist",
        ),
        blk(
            "b-chk-1",
            DocBlockKind::CheckListItem { checked: true },
            "Wire doc_sync provider over yrs 0.28.2 with offline queue",
        ),
        blk(
            "b-chk-2",
            DocBlockKind::CheckListItem { checked: true },
            "Verify Secrets Vault isolation from /library search & chips",
        ),
        blk(
            "b-chk-3",
            DocBlockKind::CheckListItem { checked: false },
            "Run overflow.py across all 30 Surface 4 light & dark scenes",
        ),
        blk(
            "b-h2-2",
            DocBlockKind::Heading(2),
            "Yjs Fragment Schema",
        ),
        blk(
            "b-code-1",
            DocBlockKind::CodeBlock {
                language: "rust".to_owned(),
            },
            "let frag = doc.get_or_insert_xml_fragment(\"document-store\");\nlet mut txn = doc.transact_mut();\nlet group = frag.push_back(&mut txn, XmlElementPrelim::empty(\"blockGroup\"));",
        ),
        blk(
            "b-quote-1",
            DocBlockKind::Quote,
            "Note: Boards share the /notes/:id route and dispatch to viewers::board::view_reader when doc.kind is Board.",
        ),
    ];

    let peers = BTreeMap::from([(
        "peer-ada".to_owned(),
        PeerPresence {
            client_id: "peer-ada".to_owned(),
            name: "Ada".to_owned(),
            color: Some("#2e7694".to_owned()),
            cursor_block: Some("b-h2-2".to_owned()),
            cursor_xy: None,
            last_seen_ms: SCENE_NOW_MS as f64 - 4_000.0,
        },
    )]);

    seed_yjs_document(
        s,
        "note-01",
        "Surface 4 Library & Viewers Plan",
        "note",
        Some("theuth"),
        blocks,
        Some("b-chk-3"),
        peers,
    );

    // Append a real Yjs XmlText block with `code` and `bold` attributes to verify inline mark decoding.
    crate::doc_sync::with_doc(s, "note-01", |ydoc| {
        use yrs::types::Attrs;
        use yrs::{Any, Text as _, Transact as _, Xml as _, XmlElementPrelim, XmlFragment as _, XmlTextPrelim};
        let frag = ydoc.get_or_insert_xml_fragment("document-store");
        let mut txn = ydoc.transact_mut();
        let group = frag.push_back(&mut txn, XmlElementPrelim::empty("blockGroup"));
        let container = group.push_back(&mut txn, XmlElementPrelim::empty("blockContainer"));
        container.insert_attribute(&mut txn, "id", "b-inline-code");
        let item = container.push_back(&mut txn, XmlElementPrelim::empty("bulletListItem"));
        let xt = item.push_back(&mut txn, XmlTextPrelim::new(""));
        let full = "Turn ended (stop) — undo via dreaming_undo(\"2026-12-19\")";
        xt.insert(&mut txn, 0, full);
        let mut code_attrs = Attrs::new();
        code_attrs.insert(
            "code".into(),
            Any::Map(std::sync::Arc::new(std::collections::HashMap::new())),
        );
        xt.format(&mut txn, 12, 4, code_attrs);
        let mut code_attrs2 = Attrs::new();
        code_attrs2.insert("code".into(), Any::Bool(true));
        let undo_offset = full.find("dreaming_undo").unwrap() as u32;
        let undo_len = "dreaming_undo(\"2026-12-19\")".len() as u32;
        xt.format(&mut txn, undo_offset, undo_len, code_attrs2);
    });
    if let Some(ch) = s.doc_sync.channels.get_mut("note-01") {
        ch.revision = ch.revision.wrapping_add(1);
    }
    crate::viewers::editor::blocks::invalidate_cache("note-01");

    let mut ui = NoteViewUi::default();
    ui.outline_open = true;
    ui.history_open = false;
    ui.chat_open = false;
    ui.wide_layout = false;
    ui.snapshots = vec![
        SnapshotInfo {
            at_ms: SCENE_NOW_I64 - 18 * MIN_MS as i64,
            bytes: 3_240,
            label: "Pre-verification snapshot".to_owned(),
            name: "snap-note-02".to_owned(),
        },
        SnapshotInfo {
            at_ms: SCENE_NOW_I64 - 4 * HOUR_MS as i64,
            bytes: 2_610,
            label: "Initial outline".to_owned(),
            name: "snap-note-01".to_owned(),
        },
    ];
    s.viewers.notes.by_id.insert("note-01".to_owned(), ui);

    // Seed Find bar open with active matches on "Yjs".
    s.viewers.editor.find.open = true;
    s.viewers.editor.find.replace_open = false;
    s.viewers.editor.find.query = "Yjs".to_owned();
    s.viewers.editor.find.active_index = 0;
    s.viewers.editor.find.dirty = false;
    s.viewers.editor.find.matches = vec![
        FindMatch {
            block_id: "b-p1".to_owned(),
            start: 43,
            end: 46,
        },
        FindMatch {
            block_id: "b-h2-2".to_owned(),
            start: 0,
            end: 3,
        },
    ];
}

pub fn scene_viewer_note(s: &mut State) {
    seed_viewer_note(s);
}

pub fn scene_viewer_note_dark(s: &mut State) {
    seed_viewer_note(s);
}

// ---------------------------------------------------------------------------
// 10. Board Reader (`/notes/board-01`, DocKind::Board)
// ---------------------------------------------------------------------------

fn seed_viewer_board(s: &mut State) {
    // Canonical router path: `LibraryRoute::NoteDetail` dispatches `DocKind::Board` to BoardReader.
    prepare_library_base(s, "/notes/board-01");
    seed_notes_catalog(s);

    let blocks = vec![
        blk(
            "b-brd-h1",
            DocBlockKind::Heading(1),
            "Engine Doc Sync Architecture",
        ),
        blk(
            "b-brd-p1",
            DocBlockKind::Paragraph,
            "Every collaborative Note, Board, and Whiteboard replicates through `code:crates/document/src/actor.rs#L118-L144` using base64-encoded yrs V1 updates.",
        ),
        blk(
            "b-brd-img",
            DocBlockKind::Image {
                url: "data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' width='640' height='220' viewBox='0 0 640 220'><rect width='640' height='220' rx='10' fill='#1b1f27'/><text x='24' y='34' fill='#e5e7eb' font-family='sans-serif' font-size='15' font-weight='600'>Replication Throughput (docs/sec)</text><line x1='24' y1='176' x2='616' y2='176' stroke='#374151' stroke-width='1'/><rect x='56' y='118' width='68' height='58' rx='4' fill='#60a5fa'/><rect x='168' y='92' width='68' height='84' rx='4' fill='#34d399'/><rect x='280' y='74' width='68' height='102' rx='4' fill='#fbbf24'/><rect x='392' y='56' width='68' height='120' rx='4' fill='#a78bfa'/><rect x='504' y='44' width='68' height='132' rx='4' fill='#38bdf8'/><text x='90' y='198' text-anchor='middle' fill='#9ca3af' font-family='sans-serif' font-size='11'>M1</text><text x='202' y='198' text-anchor='middle' fill='#9ca3af' font-family='sans-serif' font-size='11'>M2</text><text x='314' y='198' text-anchor='middle' fill='#9ca3af' font-family='sans-serif' font-size='11'>M3</text><text x='426' y='198' text-anchor='middle' fill='#9ca3af' font-family='sans-serif' font-size='11'>M4</text><text x='538' y='198' text-anchor='middle' fill='#9ca3af' font-family='sans-serif' font-size='11'>M5</text></svg>".to_owned(),
                caption: "Yjs V1 sync throughput across five milestones".to_owned(),
            },
            "",
        ),
        blk(
            "b-brd-h2-1",
            DocBlockKind::Heading(2),
            "Replication Pipeline",
        ),
        blk(
            "b-brd-mermaid",
            DocBlockKind::CodeBlock {
                language: "mermaid".to_owned(),
            },
            "flowchart LR\n  UI[Rune UI yrs::Doc] -->|doc_update| Actor[DocumentActor]\n  Actor -->|persist| SQLite[(SQLite WAL)]\n  Actor -->|broadcast| Peers[Subscribed Clients]",
        ),
        blk(
            "b-brd-h2-2",
            DocBlockKind::Heading(2),
            "Offline Queue & Merge Guarantees",
        ),
        blk(
            "b-brd-p2",
            DocBlockKind::Paragraph,
            "Pending local transactions buffer in `code:rune-ui/src/doc_sync/queue.rs#L1-L32` and flush monotonically once `ConnState::Open` resumes.",
        ),
        blk(
            "b-brd-code",
            DocBlockKind::CodeBlock {
                language: "rust".to_owned(),
            },
            "pub fn apply_v1(doc: &yrs::Doc, bytes: &[u8]) -> Result<(), String> {\n    let update = yrs::Update::decode_v1(bytes).map_err(|e| e.to_string())?;\n    let mut txn = doc.transact_mut();\n    txn.apply_update(update).map_err(|e| e.to_string())\n}",
        ),
        blk(
            "b-brd-h2-3",
            DocBlockKind::Heading(2),
            "Verification Checklist",
        ),
        blk(
            "b-brd-li-1",
            DocBlockKind::BulletListItem,
            "Zero lost edits across disconnect/reconnect cycles",
        ),
        blk(
            "b-brd-li-2",
            DocBlockKind::BulletListItem,
            "Remote awareness cursors expire automatically after 30 seconds",
        ),
    ];

    seed_yjs_document(
        s,
        "board-01",
        "Engine Doc Sync Architecture",
        "board",
        Some("theuth"),
        blocks,
        None,
        BTreeMap::new(),
    );
    crate::viewers::editor::note_images::prefetch_doc_images(s, "board-01");

    let mut note_ui = NoteViewUi::default();
    note_ui.editing_board = false;
    note_ui.outline_open = false;
    s.viewers.notes.by_id.insert("board-01".to_owned(), note_ui);

    // Side pane sized at 360px so sidebar (256) + TOC + prose + side pane fit cleanly in 1200px.
    let mut board_ui = BoardViewUi::default();
    board_ui.toc_open = true;
    board_ui.side_pane_open = true;
    board_ui.side_pane_width = 360.0;
    board_ui.active_section = Some("b-brd-h2-1".to_owned());
    board_ui.active_anchor = Some("crates/document/src/actor.rs#L118-L144".to_owned());
    board_ui.tour_step = Some(0);
    board_ui.ask_draft.clear();
    board_ui.ask_busy = false;
    s.viewers.board.by_doc.insert("board-01".to_owned(), board_ui);

    // Ensure find bar is closed when viewing the Board reader.
    s.viewers.editor.find.open = false;
}

pub fn scene_viewer_board(s: &mut State) {
    seed_viewer_board(s);
}

pub fn scene_viewer_board_dark(s: &mut State) {
    seed_viewer_board(s);
}

// ---------------------------------------------------------------------------
// 11. Knowledge Explorer (`/knowledge/architecture/doc-sync`)
// ---------------------------------------------------------------------------

fn make_concept(
    id: &str,
    title: &str,
    description: &str,
    kind: &str,
    tags: &[&str],
    status: RpcComposeStatus,
    cited_by: &[&str],
    links: &[(&str, bool)],
    text: &str,
) -> Concept {
    Concept {
        cited_by: cited_by.iter().map(|s| (*s).to_owned()).collect(),
        links: links.iter().map(|(p, ok)| ((*p).to_owned(), *ok)).collect(),
        meta: Meta {
            consolidated_at: Some("2025-10-14T12:00:00Z".to_owned()),
            description: description.to_owned(),
            evidence: vec!["crates/document/src/actor.rs".to_owned()],
            hint: true,
            id: id.to_owned(),
            merged_into: None,
            owner: "sky".to_owned(),
            scope: Some("theuth".to_owned()),
            source: Some(RpcComposeSource::User),
            status,
            superseded_by: None,
            tags: tags.iter().map(|s| (*s).to_owned()).collect(),
            timestamp: Some("2025-10-15T15:15:00Z".to_owned()),
            title: title.to_owned(),
            r#type: kind.to_owned(),
            valid_until: None,
            verified: Some("2025-10-15".to_owned()),
            visibility: Visibility::Team,
        },
        text: text.to_owned(),
    }
}

fn seed_viewer_knowledge(s: &mut State) {
    prepare_library_base(s, "/knowledge/architecture/doc-sync");

    let doc_sync = make_concept(
        "architecture/doc-sync",
        "Engine Yjs Doc Sync Protocol",
        "Wire contract and offline queue semantics for collaborative Notes, Boards, and Whiteboards.",
        "architecture",
        &["crdt", "yrs", "sync"],
        RpcComposeStatus::Tidy,
        &[
            "architecture/trellis-panes",
            "guides/scene-verification",
        ],
        &[
            ("architecture/vault-isolation", true),
            ("guides/mcp-policies", true),
        ],
        concat!(
            "---\n",
            "type: architecture\n",
            "title: Engine Yjs Doc Sync Protocol\n",
            "tags: [crdt, yrs, sync]\n",
            "---\n\n",
            "# Engine Yjs Doc Sync Protocol\n\n",
            "All collaborative documents share a single `doc_sync` provider backed by **yrs 0.28.2**.\n\n",
            "## Wire Lifecycle\n\n",
            "1. Client opens the channel via `doc_open(id)` and applies the initial V1 state vector.\n",
            "2. Client subscribes to live updates via `doc_subscribe(id)` (`RpcStream`).\n",
            "3. Local edits transact with origin `owner` or `local`, encode a V1 diff, and flush via `doc_update`.\n\n",
            "## Related Concepts\n\n",
            "- See [[architecture/vault-isolation]] for why Secrets bypass Yjs sync entirely.\n",
            "- See [[guides/mcp-policies]] for tool approval boundaries during agent document edits.\n"
        ),
    );

    let vault_iso = make_concept(
        "architecture/vault-isolation",
        "Secrets Vault Isolation Boundary",
        "Why credentials live exclusively on /secrets and never enter /library or Yjs documents.",
        "architecture",
        &["security", "vault"],
        RpcComposeStatus::Tidy,
        &["architecture/doc-sync"],
        &[],
        "# Secrets Vault Isolation\n\nSecrets are never indexed into `/library` rows or omnibox suggestions.",
    );

    let trellis = make_concept(
        "architecture/trellis-panes",
        "Trellis Split-Pane Architecture",
        "Standalone workspace layout engine shared by chat sessions and library tiles.",
        "architecture",
        &["layout", "trellis"],
        RpcComposeStatus::Fresh,
        &[],
        &[("architecture/doc-sync", true)],
        "# Trellis Split-Pane Architecture\n\nLibrary items drag-and-drop into Trellis panes as typed tiles.",
    );

    let scene_guide = make_concept(
        "guides/scene-verification",
        "Headless Scene Verification Guide",
        "Running deterministic light/dark snapshots and overflow checks across Rune surfaces.",
        "guide",
        &["testing", "rune"],
        RpcComposeStatus::Fresh,
        &[],
        &[("architecture/doc-sync", true)],
        "# Headless Scene Verification\n\nEvery scene must render cleanly with zero network I/O and 0 overflows.",
    );

    let mcp_guide = make_concept(
        "guides/mcp-policies",
        "MCP Tool Approval Policies",
        "Global, inherited, and per-session Always-Ask rules for MCP and built-in tools.",
        "guide",
        &["mcp", "policy"],
        RpcComposeStatus::Tidy,
        &["architecture/doc-sync"],
        &[],
        "# MCP Tool Approval Policies\n\nDestructive tools default to `ask` unless explicitly overridden.",
    );

    s.viewers.knowledge.list_loaded = true;
    s.viewers.knowledge.list_loading = false;
    s.viewers.knowledge.list_error = None;
    s.viewers.knowledge.docs = vec![doc_sync.clone(), vault_iso, trellis, scene_guide, mcp_guide];
    s.viewers.knowledge.expanded_dirs = BTreeSet::from([
        "architecture".to_owned(),
        "guides".to_owned(),
    ]);
    s.viewers.knowledge.selected_path = Some("architecture/doc-sync".to_owned());
    s.viewers.knowledge.current_doc = Some(doc_sync);
    s.viewers.knowledge.doc_loading = false;
    s.viewers.knowledge.editing = false;
    s.viewers.knowledge.dirty = false;
    s.viewers.knowledge.saving = false;
    s.viewers.knowledge.history_open = false;
    s.viewers.knowledge.backlinks_open = true;
    s.viewers.knowledge.history = vec![
        Revision {
            change: Change {
                commit: "a4f91c2".to_owned(),
                message: "Document offline queue retry backoff".to_owned(),
                time: "2025-10-15T15:15:00Z".to_owned(),
            },
            files: vec![ChangedFile {
                diff: "@@ -12,0 +13 @@\n+- Local edits queue cleanly while offline.".to_owned(),
                id: "architecture/doc-sync".to_owned(),
                status: ChangeStatus::Modified,
            }],
            parent: Some("7c31d8b".to_owned()),
        },
        Revision {
            change: Change {
                commit: "7c31d8b".to_owned(),
                message: "Initial doc-sync protocol specification".to_owned(),
                time: "2025-10-11T09:40:00Z".to_owned(),
            },
            files: vec![ChangedFile {
                diff: "@@ -0,0 +1,12 @@\n+# Engine Yjs Doc Sync Protocol".to_owned(),
                id: "architecture/doc-sync".to_owned(),
                status: ChangeStatus::Added,
            }],
            parent: None,
        },
    ];
}

pub fn scene_viewer_knowledge(s: &mut State) {
    seed_viewer_knowledge(s);
}

pub fn scene_viewer_knowledge_dark(s: &mut State) {
    seed_viewer_knowledge(s);
}

// ---------------------------------------------------------------------------
// 12. Notebook 3-Column Workbench (`/notebooks/nb-01`)
// ---------------------------------------------------------------------------

fn seed_viewer_notebook(s: &mut State) {
    prepare_library_base(s, "/notebooks/nb-01");

    let nb_doc_1 = make_doc_summary(
        "nb-01",
        "Rune Port Research",
        DocKind::Notebook,
        Binding::Notebook,
        Some("theuth"),
        6_400,
        SCENE_NOW_I64 - 40 * MIN_MS as i64,
    );
    let nb_doc_2 = make_doc_summary(
        "nb-02",
        "Security Audit Q4",
        DocKind::Notebook,
        Binding::Notebook,
        Some("theuth"),
        9_120,
        SCENE_NOW_I64 - 5 * DAY_MS as i64,
    );

    let nb_1 = Notebook {
        archived_ms: None,
        chats: 1,
        doc: nb_doc_1,
        notes: 2,
        project: Some("theuth".to_owned()),
        sources: 3,
    };
    let nb_2 = Notebook {
        archived_ms: None,
        chats: 2,
        doc: nb_doc_2,
        notes: 3,
        project: Some("theuth".to_owned()),
        sources: 5,
    };

    let items = vec![
        NotebookItem {
            added_by: "owner".to_owned(),
            added_ms: SCENE_NOW_I64 - 3 * DAY_MS as i64,
            item: "src-01".to_owned(),
            kind: ItemKind::Source,
            notebook: "nb-01".to_owned(),
            removed_ms: None,
        },
        NotebookItem {
            added_by: "owner".to_owned(),
            added_ms: SCENE_NOW_I64 - 2 * DAY_MS as i64,
            item: "src-02".to_owned(),
            kind: ItemKind::Source,
            notebook: "nb-01".to_owned(),
            removed_ms: None,
        },
        NotebookItem {
            added_by: "owner".to_owned(),
            added_ms: SCENE_NOW_I64 - 1 * DAY_MS as i64,
            item: "src-03".to_owned(),
            kind: ItemKind::Source,
            notebook: "nb-01".to_owned(),
            removed_ms: None,
        },
        NotebookItem {
            added_by: "owner".to_owned(),
            added_ms: SCENE_NOW_I64 - 6 * HOUR_MS as i64,
            item: "nb-note-01".to_owned(),
            kind: ItemKind::Note,
            notebook: "nb-01".to_owned(),
            removed_ms: None,
        },
        NotebookItem {
            added_by: "owner".to_owned(),
            added_ms: SCENE_NOW_I64 - 2 * HOUR_MS as i64,
            item: "nb-note-02".to_owned(),
            kind: ItemKind::Note,
            notebook: "nb-01".to_owned(),
            removed_ms: None,
        },
        NotebookItem {
            added_by: "owner".to_owned(),
            added_ms: SCENE_NOW_I64 - 45 * MIN_MS as i64,
            item: "sess-nb-01".to_owned(),
            kind: ItemKind::Session,
            notebook: "nb-01".to_owned(),
            removed_ms: None,
        },
    ];

    let sources_all = vec![
        AgentSource {
            attempts: 1,
            bytes: Some(18_400),
            changed_since: None,
            content_sha: Some("sha-src-01".to_owned()),
            doc: make_doc_summary(
                "src-01",
                "Local-First Software Paper",
                DocKind::Source,
                Binding::Source("src-01".to_owned()),
                Some("theuth"),
                18_400,
                SCENE_NOW_I64 - 3 * DAY_MS as i64,
            ),
            duration_ms: Some(1_120),
            error: None,
            fetched_ms: Some(SCENE_NOW_I64 - 3 * DAY_MS as i64),
            insights: 4,
            meta: json!({ "site": "inkandswitch.com" }),
            origin: SourceOrigin::Url {
                canonical: Some("https://www.inkandswitch.com/local-first/".to_owned()),
                url: "https://www.inkandswitch.com/local-first/".to_owned(),
            },
            pages: None,
            progress: Some(100),
            status: SourceStatus::Completed,
            words: Some(3_420),
        },
        AgentSource {
            attempts: 1,
            bytes: Some(42_800),
            changed_since: None,
            content_sha: Some("sha-src-02".to_owned()),
            doc: make_doc_summary(
                "src-02",
                "rune-layout-benchmarks.pdf",
                DocKind::Source,
                Binding::Source("src-02".to_owned()),
                Some("theuth"),
                42_800,
                SCENE_NOW_I64 - 2 * DAY_MS as i64,
            ),
            duration_ms: Some(840),
            error: None,
            fetched_ms: Some(SCENE_NOW_I64 - 2 * DAY_MS as i64),
            insights: 3,
            meta: json!({}),
            origin: SourceOrigin::File {
                ext: "pdf".to_owned(),
                name: "rune-layout-benchmarks.pdf".to_owned(),
                sha256: "9b2a1f4c".to_owned(),
            },
            pages: Some(12),
            progress: Some(100),
            status: SourceStatus::Completed,
            words: Some(2_180),
        },
        AgentSource {
            attempts: 1,
            bytes: Some(11_600),
            changed_since: None,
            content_sha: Some("sha-src-03".to_owned()),
            doc: make_doc_summary(
                "src-03",
                "Weekly Architecture Sync Transcript",
                DocKind::Source,
                Binding::Source("src-03".to_owned()),
                Some("theuth"),
                11_600,
                SCENE_NOW_I64 - 70 * MIN_MS as i64,
            ),
            duration_ms: Some(2_040_000),
            error: None,
            fetched_ms: Some(SCENE_NOW_I64 - 70 * MIN_MS as i64),
            insights: 5,
            meta: json!({}),
            origin: SourceOrigin::Meeting {
                meeting: "mtg-01".to_owned(),
            },
            pages: None,
            progress: Some(100),
            status: SourceStatus::Completed,
            words: Some(1_890),
        },
    ];

    let nb_notes = vec![
        make_doc_summary(
            "nb-note-01",
            "CRDT Integration Findings",
            DocKind::Note,
            Binding::Note,
            Some("theuth"),
            2_140,
            SCENE_NOW_I64 - 40 * MIN_MS as i64,
        ),
        make_doc_summary(
            "nb-note-02",
            "Open Questions for Integrator",
            DocKind::Note,
            Binding::Note,
            Some("theuth"),
            980,
            SCENE_NOW_I64 - 2 * HOUR_MS as i64,
        ),
    ];

    let nb_chat = SessionSummary {
        agent: Some("theuth".to_owned()),
        archived: false,
        context_size: Some(14_200),
        created_at: "2025-10-15T15:15:00Z".to_owned(),
        cwd: Some("/Users/sky/Develop/skymoore/theuth-rune-lib".to_owned()),
        desk: None,
        effort: Some("medium".to_owned()),
        environments: Vec::new(),
        epoch: 1,
        finished_at: None,
        harness_model: None,
        here: true,
        id: "sess-nb-01".to_owned(),
        kind: crate::wire::types::SessionKind::Chat,
        memory: MemoryMode::Endless,
        mesh_id: None,
        model: "claude-sonnet-4-5".to_owned(),
        name: None,
        notebook: Some("nb-01".to_owned()),
        observed: None,
        owner: "owner".to_owned(),
        parent: None,
        pinned: false,
        project: Some("theuth".to_owned()),
        remote_engine: None,
        remote_parent: None,
        remote_parent_engine: None,
        remote_session: None,
        retention: crate::wire::types::Retention::Durable,
        running: false,
        stream_fork_seq: None,
        stream_of: None,
        tags: vec!["research".to_owned()],
        title: "Synthesize CRDT & layout findings".to_owned(),
        updated_at: "2025-10-15T15:48:00Z".to_owned(),
    };

    // Populate NotebooksState via field assignment (forward-compatible with viewer-notebooks).
    s.viewers.notebooks.list_loaded = true;
    s.viewers.notebooks.list_loading = false;
    s.viewers.notebooks.list_error = None;
    s.viewers.notebooks.list = vec![nb_1.clone(), nb_2];
    s.viewers.notebooks.details.insert(
        "nb-01".to_owned(),
        NotebookDetail {
            items: items.clone(),
            notebook: nb_1,
        },
    );
    s.viewers.notebooks.active_note_id = Some("nb-note-01".to_owned());
    s.viewers.notebooks.active_notebook_id = Some("nb-01".to_owned());
    s.viewers.notebooks.active_note_by_notebook.insert("nb-01".to_owned(), "nb-note-01".to_owned());
    s.viewers.notebooks.items_by_notebook.insert("nb-01".to_owned(), items);
    let nb_estimate = ContextEstimate {
        empty: false,
        injected: true,
        items: vec![
            ContextItem2 {
                id: "src-01".to_owned(),
                kind: ItemKind::Source,
                level: ContextLevel::Full,
                pinned: true,
                status: ContextStatus::Available,
                title: "Local-First Software Paper".to_owned(),
                tokens: 4_850,
            },
            ContextItem2 {
                id: "src-02".to_owned(),
                kind: ItemKind::Source,
                level: ContextLevel::Summary,
                pinned: false,
                status: ContextStatus::Available,
                title: "rune-layout-benchmarks.pdf".to_owned(),
                tokens: 1_120,
            },
            ContextItem2 {
                id: "nb-note-01".to_owned(),
                kind: ItemKind::Note,
                level: ContextLevel::Full,
                pinned: false,
                status: ContextStatus::Available,
                title: "CRDT Integration Findings".to_owned(),
                tokens: 680,
            },
        ],
        omitted: 0,
        pending_changes: 0,
        total_tokens: 6_650,
    };

    s.viewers.notebooks.sources_all = sources_all.clone();
    s.viewers.notebooks.sources_all_loaded = true;
    s.viewers.notebooks.notes_catalog = nb_notes;
    s.viewers.notebooks.notes_catalog_loaded = true;
    s.viewers.notebooks.chats_by_notebook.insert("nb-01".to_owned(), vec![nb_chat]);
    s.viewers.notebooks.chats_loaded.insert("nb-01".to_owned());
    s.viewers.notebooks.open_thread.insert("nb-01".to_owned(), Some("sess-nb-01".to_owned()));
    s.viewers.notebooks.collapsed_sources = false;
    s.viewers.notebooks.collapsed_notes = false;
    s.viewers
        .notebooks
        .estimate_by_notebook
        .insert("nb-01".to_owned(), nb_estimate.clone());

    // Mirror sources & estimate into viewers::sources so SourcesColumn renders without RPC.
    for src in &sources_all {
        s.viewers
            .sources
            .sources
            .insert(src.doc.id.clone(), src.clone());
    }
    s.viewers
        .sources
        .sources_by_notebook
        .insert("nb-01".to_owned(), sources_all);
    s.viewers.sources.notebook_loaded.insert("nb-01".to_owned());
    s.viewers
        .sources
        .estimates
        .insert("nb-01".to_owned(), nb_estimate);
    s.viewers.notebooks.overviews_by_notebook.insert(
        "nb-01".to_owned(),
        vec![Overview {
            artifact: Some("art-call-01".to_owned()),
            created_ms: SCENE_NOW_I64 - 50 * MIN_MS as i64,
            error: None,
            kind: OverviewKind::Briefing,
            name: "Executive Briefing".to_owned(),
            note: Some("nb-note-01".to_owned()),
            session: "sess-nb-01".to_owned(),
            status: OverviewStatus::Ready,
            version: 1,
        }],
    );
    s.viewers.notebooks.overviews_loaded.insert("nb-01".to_owned());

    // Seed the active inline NotePane Yjs document.
    seed_yjs_document(
        s,
        "nb-note-01",
        "CRDT Integration Findings",
        "note",
        Some("theuth"),
        vec![
            blk("nb-b1", DocBlockKind::Heading(1), "CRDT Integration Findings"),
            blk(
                "nb-b2",
                DocBlockKind::Paragraph,
                "Synthesizes Local-First principles with yrs 0.28.2 measurements across Surface 4 viewers.",
            ),
            blk(
                "nb-b3",
                DocBlockKind::CheckListItem { checked: true },
                "Confirm XmlFragment round-trip fidelity with BlockNote schema",
            ),
            blk(
                "nb-b4",
                DocBlockKind::CheckListItem { checked: false },
                "Measure V1 update overhead on 50-card whiteboards",
            ),
        ],
        None,
        BTreeMap::new(),
    );
    s.viewers.editor.find.open = false;

    // Seed the active notebook chat session (`sess-nb-01`) with a multi-line user prompt
    // and structured assistant markdown so narrow center-column wrapping & clipping are verified.
    let nb_entries = vec![
        crate::session::Entry {
            id: "nb-e1".to_owned(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS.saturating_sub(28 * MIN_MS),
            removed: false,
            kind: crate::session::EntryKind::User {
                text: "Compare the Local-First CRDT tradeoffs against our rune-layout-benchmarks numbers and list the concrete next actions for Surface 4.".to_owned(),
                attachments: Vec::new(),
                channel: None,
                edited: false,
            },
        },
        crate::session::Entry {
            id: "nb-e2".to_owned(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS.saturating_sub(27 * MIN_MS),
            removed: false,
            kind: crate::session::EntryKind::Assistant {
                text: "Here is the synthesis across all three notebook sources:\n\n- **CRDT sync (`yrs 0.28.2`)**: V1 diff replay stays under `1.2ms` per document update even on 50-card whiteboards.\n- **Layout budget**: Measuring the center column via `cx.layout_size` keeps compact transcripts cleanly inside narrow notebook panes.\n- **Next step**: Pin `Local-First Software Paper` at `full` while keeping benchmark PDFs at `summary`.".to_owned(),
                streaming: false,
                model: Some("claude-sonnet-4-5".to_owned()),
                stop_reason: Some("end_turn".to_owned()),
                usage: None,
                stamp: Some("15:48".to_owned()),
            },
        },
    ];
    let nb_rows = nb_entries
        .iter()
        .enumerate()
        .map(|(i, e)| crate::session::Row::Entry {
            key: format!("entry:{}", e.id),
            entry_idx: i,
            prompts: Vec::new(),
        })
        .collect();
    s.session.slices.insert(
        "sess-nb-01".to_owned(),
        crate::session::SessionSlice {
            id: "sess-nb-01".to_owned(),
            title: "Synthesize CRDT & layout findings".to_owned(),
            entries: nb_entries,
            rows: nb_rows,
            rows_version: 1,
            prefix_version: 1,
            loaded: true,
            activity: crate::session::SessionActivity::Idle,
            scroll: crate::session::TranscriptScrollState::default(),
            ..Default::default()
        },
    );
}

pub fn scene_viewer_notebook(s: &mut State) {
    seed_viewer_notebook(s);
}

pub fn scene_viewer_notebook_dark(s: &mut State) {
    seed_viewer_notebook(s);
}

// ---------------------------------------------------------------------------
// 13. Terminals & ANSI History Viewer (`/terminals/01J9TERMHIST00000000000001`)
// ---------------------------------------------------------------------------

fn seed_viewer_terminals(s: &mut State) {
    let rec_id = "01J9TERMHIST00000000000001";
    prepare_library_base(s, &format!("/terminals/{rec_id}"));

    s.viewers.terminals.list_loaded = true;
    s.viewers.terminals.list_loading = false;
    s.viewers.terminals.history_list_loaded = true;
    s.viewers.terminals.history_list_loading = false;

    s.viewers.terminals.live_terminals = vec![
        TerminalInfo {
            cols: 120,
            command: "cargo watch -x 'check -p document'".to_owned(),
            cwd: "/Users/sky/Develop/skymoore/theuth-rune-lib".to_owned(),
            engine: "local".to_owned(),
            exit_code: None,
            id: "pty-01".to_owned(),
            last_line: "Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.42s".to_owned(),
            name: Some("cargo watch — engine".to_owned()),
            opener: TerminalOpener::Owner,
            revision: 14,
            rows: 36,
            secs: 412,
            state: "running".to_owned(),
        },
        TerminalInfo {
            cols: 120,
            command: "/bin/zsh -l".to_owned(),
            cwd: "/Users/sky/Develop/skymoore/theuth-rune-lib/rune-ui".to_owned(),
            engine: "local".to_owned(),
            exit_code: None,
            id: "pty-02".to_owned(),
            last_line: "sky@macbook rune-ui % ".to_owned(),
            name: Some("zsh — MacBook Pro".to_owned()),
            opener: TerminalOpener::Agent {
                session: "sess-01".to_owned(),
            },
            revision: 8,
            rows: 36,
            secs: 1_240,
            state: "running".to_owned(),
        },
    ];

    let rec_1 = TerminalRecord {
        agent_visible: true,
        call_id: Some("call-term-01".to_owned()),
        cols: Some(120),
        command: "cargo test -p document --lib".to_owned(),
        cwd: "/Users/sky/Develop/skymoore/theuth-rune-lib".to_owned(),
        disk_bytes: 18_420,
        ended_ms: Some(SCENE_NOW_I64 - 94 * MIN_MS as i64),
        engine: "local".to_owned(),
        exit: Some("exited 0".to_owned()),
        exit_code: Some(0),
        has_shell_integration: true,
        id: rec_id.to_owned(),
        job_id: Some("j7".to_owned()),
        kind: TerminalKind::AgentPty,
        last_cwd: Some("/Users/sky/Develop/skymoore/theuth-rune-lib".to_owned()),
        name: Some("document crate unit tests".to_owned()),
        opener: Actor::Session {
            engine: "local".to_owned(),
            id: "sess-01".to_owned(),
        },
        pinned: true,
        plain_summary: "test result: ok. 48 passed; 0 failed; 0 ignored; finished in 4.82s".to_owned(),
        raw_compressed: false,
        raw_head_bytes: 18_420,
        raw_truncated_bytes: 0,
        rows: Some(36),
        session_id: Some("sess-01".to_owned()),
        started_ms: SCENE_NOW_I64 - 95 * MIN_MS as i64,
        state: TerminalState::Settled,
        total_plain_bytes: 4_120,
        total_raw_bytes: 5_280,
        updated_ms: SCENE_NOW_I64 - 94 * MIN_MS as i64,
        visible_sessions: vec!["sess-01".to_owned()],
    };

    let rec_2 = TerminalRecord {
        agent_visible: true,
        call_id: Some("call-term-02".to_owned()),
        cols: Some(120),
        command: "python3 tools/overflow.py --all".to_owned(),
        cwd: "/Users/sky/Develop/skymoore/theuth-rune-lib/rune-ui".to_owned(),
        disk_bytes: 6_240,
        ended_ms: Some(SCENE_NOW_I64 - 25 * HOUR_MS as i64),
        engine: "local".to_owned(),
        exit: Some("exited 0".to_owned()),
        exit_code: Some(0),
        has_shell_integration: true,
        id: "01J9TERMHIST00000000000002".to_owned(),
        job_id: Some("j4".to_owned()),
        kind: TerminalKind::ShellJob,
        last_cwd: Some("/Users/sky/Develop/skymoore/theuth-rune-lib/rune-ui".to_owned()),
        name: Some("overflow verification".to_owned()),
        opener: Actor::Owner,
        pinned: false,
        plain_summary: "30/30 scenes passed with 0 text or container overflows.".to_owned(),
        raw_compressed: true,
        raw_head_bytes: 6_240,
        raw_truncated_bytes: 0,
        rows: Some(36),
        session_id: None,
        started_ms: SCENE_NOW_I64 - 25 * HOUR_MS as i64 - 12_100,
        state: TerminalState::Settled,
        total_plain_bytes: 1_940,
        total_raw_bytes: 2_310,
        updated_ms: SCENE_NOW_I64 - 25 * HOUR_MS as i64,
        visible_sessions: Vec::new(),
    };

    s.viewers.terminals.history_records = vec![rec_1.clone(), rec_2];

    let ansi_transcript = concat!(
        "\x1b[1;36m$\x1b[0m cargo test -p document --lib\n",
        "\x1b[1;32m   Compiling\x1b[0m document v0.4.0 (/Users/sky/Develop/skymoore/theuth-rune-lib/crates/document)\n",
        "\x1b[1;32m    Finished\x1b[0m `test` profile [unoptimized + debuginfo] target(s) in 2.14s\n",
        "\x1b[1;32m     Running\x1b[0m unittests src/lib.rs (target/debug/deps/document-9c41f2b0)\n\n",
        "running 48 tests\n",
        "test note_cells::tests::xml_fragment_roundtrip ... \x1b[32mok\x1b[0m\n",
        "test note_cells::tests::code_block_annotations ... \x1b[32mok\x1b[0m\n",
        "test wb::model::tests::seven_map_schema_v1     ... \x1b[32mok\x1b[0m\n",
        "test wb::pack::tests::stroke_delta_encoding    ... \x1b[32mok\x1b[0m\n",
        "test actor::tests::offline_queue_replay        ... \x1b[32mok\x1b[0m\n\n",
        "test result: \x1b[1;32mok\x1b[0m. 48 passed; 0 failed; 0 ignored; 0 measured; finished in 4.82s\n",
        "\x1b[2m[exited 0 · 18.4 KB recorded]\x1b[0m\n"
    );

    let mut open_hist = HistoryRecordState::default();
    open_hist.record = Some(rec_1);
    open_hist.active_tab = HistoryTab::Transcript;
    open_hist.transcript_text = ansi_transcript.to_owned();
    open_hist.stream = ReadStream::Raw;
    open_hist.now_ms = SCENE_NOW_I64;
    open_hist.read_page = Some(TerminalReadPage {
        end: ansi_transcript.len() as u64,
        eof: true,
        notice: None,
        partial_remote_offline: false,
        start: 0,
        text: ansi_transcript.to_owned(),
        total_bytes: ansi_transcript.len() as u64,
        truncated_middle_bytes: 0,
    });
    open_hist.selected_command_seq = Some(1);
    open_hist.commands = vec![
        TerminalCommand {
            command_text: Some("cargo test -p document --lib".to_owned()),
            cwd: Some("/Users/sky/Develop/skymoore/theuth-rune-lib".to_owned()),
            ended_ms: Some(SCENE_NOW_I64 - 94 * MIN_MS as i64),
            exit_code: Some(0),
            id: "cmd-1".to_owned(),
            output_preview: "test result: ok. 48 passed; 0 failed".to_owned(),
            plain_end: Some(612),
            plain_start: 0,
            raw_end: Some(748),
            raw_start: 0,
            seq: 1,
            started_ms: SCENE_NOW_I64 - 95 * MIN_MS as i64,
            terminal_id: rec_id.to_owned(),
        },
        TerminalCommand {
            command_text: Some("git status --short".to_owned()),
            cwd: Some("/Users/sky/Develop/skymoore/theuth-rune-lib".to_owned()),
            ended_ms: Some(SCENE_NOW_I64 - 94 * MIN_MS as i64 + 120),
            exit_code: Some(0),
            id: "cmd-2".to_owned(),
            output_preview: " M crates/document/src/wb/model.rs".to_owned(),
            plain_end: Some(680),
            plain_start: 612,
            raw_end: Some(820),
            raw_start: 748,
            seq: 2,
            started_ms: SCENE_NOW_I64 - 94 * MIN_MS as i64 + 40,
            terminal_id: rec_id.to_owned(),
        },
    ];
    open_hist.events = vec![
        TerminalEvent::Cwd {
            at_ms: SCENE_NOW_I64 - 95 * MIN_MS as i64,
            cwd: "/Users/sky/Develop/skymoore/theuth-rune-lib".to_owned(),
            raw_offset: 0,
        },
        TerminalEvent::Mark {
            at_ms: SCENE_NOW_I64 - 95 * MIN_MS as i64 + 10,
            exit_code: None,
            kind: OscMarkKind::Start,
            raw_offset: 32,
        },
        TerminalEvent::Mark {
            at_ms: SCENE_NOW_I64 - 94 * MIN_MS as i64,
            exit_code: Some(0),
            kind: OscMarkKind::End,
            raw_offset: 748,
        },
        TerminalEvent::Exit {
            at_ms: SCENE_NOW_I64 - 94 * MIN_MS as i64 + 150,
            exit: "exited 0".to_owned(),
            raw_offset: 820,
        },
    ];

    s.viewers
        .terminals
        .history_open
        .insert(rec_id.to_owned(), open_hist);
}

pub fn scene_viewer_terminals(s: &mut State) {
    seed_viewer_terminals(s);
}

pub fn scene_viewer_terminals_dark(s: &mut State) {
    seed_viewer_terminals(s);
}

// ---------------------------------------------------------------------------
// 14. Meetings Control Center / Review (`/meetings/mtg-01`)
// ---------------------------------------------------------------------------

fn seed_viewer_meetings(s: &mut State) {
    prepare_library_base(s, "/meetings/mtg-01");

    s.viewers.meetings.list_loaded = true;
    s.viewers.meetings.list_loading = false;
    s.viewers.meetings.brief_query.clear();
    s.viewers.meetings.editing_brief_id = None;
    s.viewers.meetings.enroll_open = false;

    s.viewers.meetings.meetings = vec![
        MeetingSummary {
            duration_ms: Some(2_040_000),
            ended_at: Some("2025-10-15T14:50:00Z".to_owned()),
            id: "mtg-01".to_owned(),
            process_name: "Zoom".to_owned(),
            project: Some("theuth".to_owned()),
            session: "sess-mtg-01".to_owned(),
            started_at: "2025-10-15T14:16:00Z".to_owned(),
            state: MeetingState::Review,
            title: Some("Weekly Architecture Sync".to_owned()),
        },
        MeetingSummary {
            duration_ms: Some(1_320_000),
            ended_at: Some("2025-10-12T17:22:00Z".to_owned()),
            id: "mtg-02".to_owned(),
            process_name: "Google Meet".to_owned(),
            project: Some("theuth".to_owned()),
            session: "sess-mtg-02".to_owned(),
            started_at: "2025-10-12T17:00:00Z".to_owned(),
            state: MeetingState::Done,
            title: Some("Design Review: Vault UX".to_owned()),
        },
    ];

    s.viewers.meetings.manifests.insert(
        "mtg-01".to_owned(),
        MeetingManifest {
            consent_at: "2025-10-15T14:16:02Z".to_owned(),
            context: Some("Surface 4 library & viewers integration sign-off".to_owned()),
            degraded: Vec::new(),
            duration_ms: Some(2_040_000),
            ended_at: Some("2025-10-15T14:50:00Z".to_owned()),
            event: None,
            failure: None,
            gaps: Vec::new(),
            id: "mtg-01".to_owned(),
            memory: MemoryMode::Endless,
            note: Some("note-01".to_owned()),
            process: ProcessInfo {
                active: false,
                bundle_id: Some("us.zoom.xos".to_owned()),
                name: "Zoom".to_owned(),
                pid: 4_821,
            },
            project: Some("theuth".to_owned()),
            project_source: Some("calendar".to_owned()),
            session: "sess-mtg-01".to_owned(),
            session_effort: Some("medium".to_owned()),
            session_model: Some("claude-sonnet-4-5".to_owned()),
            started_at: "2025-10-15T14:16:00Z".to_owned(),
            state: MeetingState::Review,
            stats: Some(MeetingStats {
                echo_dupes: 2,
                mic_segments: 18,
                speakers: Some(true),
            }),
            template: "architecture".to_owned(),
            title: Some("Weekly Architecture Sync".to_owned()),
            tracks: Vec::new(),
        },
    );

    let mtg_briefs = vec![
        Brief {
            at_ms: 8 * MIN_MS + 15_000,
            bullets: vec![
                "Confirmed yrs 0.28.2 V1 diff queue flushes deterministically after reconnect.".to_owned(),
                "Board documents reuse /notes/:id and switch cleanly between Reader and Block Editor.".to_owned(),
                "Whiteboard 7-map schema stays backward-compatible with React canvas.".to_owned(),
            ],
            cached: None,
            id: "brief-01".to_owned(),
            parent: None,
            source: BriefSource::Auto,
            title: "DocSync Offline Queue Design".to_owned(),
            topic: Some("topic-sync".to_owned()),
        },
        Brief {
            at_ms: 14 * MIN_MS + 20_000,
            bullets: vec![
                "Secrets Vault remains strictly isolated from /library rows, counts, and omnibox tokens.".to_owned(),
                "Revealed secrets hold an explicit auto-hide TTL and clear on route leave.".to_owned(),
                "Bitwarden Send links require owner confirmation before sharing.".to_owned(),
            ],
            cached: None,
            id: "brief-02".to_owned(),
            parent: None,
            source: BriefSource::Request,
            title: "Secrets Vault Isolation Guarantees".to_owned(),
            topic: Some("topic-vault".to_owned()),
        },
        Brief {
            at_ms: 19 * MIN_MS + 45_000,
            bullets: vec![
                "Sky: run overflow.py across all 30 Surface 4 light & dark scenes.".to_owned(),
                "Ada: review Deck live runtime (run_epoch, seq) monotonicity tests.".to_owned(),
            ],
            cached: None,
            id: "brief-03".to_owned(),
            parent: None,
            source: BriefSource::Tap,
            title: "Action Items & Owners".to_owned(),
            topic: Some("topic-actions".to_owned()),
        },
    ];
    s.viewers.meetings.briefs = mtg_briefs.clone();
    s.viewers
        .meetings
        .meeting_briefs
        .insert("mtg-01".to_owned(), mtg_briefs);

    s.viewers.meetings.speakers = vec![
        MeetingProfile {
            created_at: "2025-09-01T10:00:00Z".to_owned(),
            entity: Some("sky".to_owned()),
            id: "prof-sky".to_owned(),
            name: "Sky".to_owned(),
            samples: 14,
            updated_at: "2025-10-15T14:16:00Z".to_owned(),
        },
        MeetingProfile {
            created_at: "2025-09-04T12:00:00Z".to_owned(),
            entity: Some("ada".to_owned()),
            id: "prof-ada".to_owned(),
            name: "Ada".to_owned(),
            samples: 11,
            updated_at: "2025-10-15T14:16:00Z".to_owned(),
        },
    ];
    s.viewers.meetings.speakers_loaded = true;

    s.viewers.meetings.transcripts.insert(
        "mtg-01".to_owned(),
        MeetingTranscript {
            diarized: true,
            meeting: "mtg-01".to_owned(),
            note: Some("note-01".to_owned()),
            reviewed_at: None,
            segments: vec![
                Segment {
                    id: 1,
                    speaker: "spk-1".to_owned(),
                    t0_ms: 12_000,
                    t1_ms: 28_500,
                    text: "Let's walk through the Surface 4 integration checklist before freezing the seam types.".to_owned(),
                    track: Track::Mic,
                    words: Vec::new(),
                },
                Segment {
                    id: 2,
                    speaker: "spk-2".to_owned(),
                    t0_ms: 29_200,
                    t1_ms: 51_000,
                    text: "DocSync is now running on yrs 0.28.2 with the offline queue flushing cleanly when ConnState::Open returns.".to_owned(),
                    track: Track::System,
                    words: Vec::new(),
                },
                Segment {
                    id: 3,
                    speaker: "spk-1".to_owned(),
                    t0_ms: 52_400,
                    t1_ms: 74_800,
                    text: "Great. Let's double-check that Boards dispatch through /notes/:id and Secrets never leak into /library chips.".to_owned(),
                    track: Track::Mic,
                    words: Vec::new(),
                },
                Segment {
                    id: 4,
                    speaker: "spk-2".to_owned(),
                    t0_ms: 76_100,
                    t1_ms: 98_000,
                    text: "Verified — LibraryItemType strictly excludes secrets, and all 30 scenes cover both light and dark modes.".to_owned(),
                    track: Track::System,
                    words: Vec::new(),
                },
                Segment {
                    id: 5,
                    speaker: "spk-1".to_owned(),
                    t0_ms: 101_000,
                    t1_ms: 118_500,
                    text: "Awesome. Once the integrator runs overflow.py with zero violations, we are ready to tag the milestone.".to_owned(),
                    track: Track::Mic,
                    words: Vec::new(),
                },
            ],
            speakers: vec![
                SpeakerLabel {
                    id: "spk-1".to_owned(),
                    name: "Sky".to_owned(),
                    profile: Some("prof-sky".to_owned()),
                    proposed: None,
                },
                SpeakerLabel {
                    id: "spk-2".to_owned(),
                    name: "Ada".to_owned(),
                    profile: Some("prof-ada".to_owned()),
                    proposed: None,
                },
            ],
            summarized_at: Some("2025-10-15T14:51:12Z".to_owned()),
        },
    );

    s.viewers.meetings.summaries.insert(
        "mtg-01".to_owned(),
        concat!(
            "## Weekly Architecture Sync\n\n",
            "- Verified `doc_sync` offline queue replay over `yrs 0.28.2`.\n",
            "- Confirmed Boards share `/notes/:id` and Secrets stay isolated on `/secrets`.\n",
            "- Next step: run `tools/overflow.py` across all 30 Surface 4 verification scenes.\n"
        )
        .to_owned(),
    );

    // Seed the linked meeting Note (`note-01`) so the right pane renders real content.
    seed_yjs_document(
        s,
        "note-01",
        "Weekly Architecture Sync",
        "note",
        Some("theuth"),
        vec![
            blk("mtg-n1", DocBlockKind::Heading(1), "Weekly Architecture Sync"),
            blk("mtg-n2", DocBlockKind::Heading(2), "Summary"),
            blk(
                "mtg-n3",
                DocBlockKind::Paragraph,
                "Confirmed yrs 0.28.2 offline queue replay, unified /notes/:id board routing, and strict Secrets Vault isolation from /library.",
            ),
            blk("mtg-n4", DocBlockKind::Heading(2), "Action Items"),
            blk(
                "mtg-n5",
                DocBlockKind::BulletListItem,
                "Run overflow.py across all 30 Surface 4 light and dark verification scenes.",
            ),
            blk(
                "mtg-n6",
                DocBlockKind::BulletListItem,
                "Verify Deck live runtime (run_epoch, seq) monotonicity tests.",
            ),
        ],
        None,
        BTreeMap::new(),
    );

    // Seed the linked meeting session (`sess-mtg-01`) so the bottom dock renders real chat turns.
    let mtg_entries = vec![
        crate::session::Entry {
            id: "mtg-e1".to_owned(),
            seq: Some(1),
            ts_ms: SCENE_NOW_MS.saturating_sub(22 * MIN_MS),
            removed: false,
            kind: crate::session::EntryKind::User {
                text: "Capture the key Surface 4 decisions from this sync.".to_owned(),
                attachments: Vec::new(),
                channel: None,
                edited: false,
            },
        },
        crate::session::Entry {
            id: "mtg-e2".to_owned(),
            seq: Some(2),
            ts_ms: SCENE_NOW_MS.saturating_sub(21 * MIN_MS),
            removed: false,
            kind: crate::session::EntryKind::Assistant {
                text: "Recorded three decisions in the meeting note: `yrs 0.28.2` V1 diff replay, shared `/notes/:id` board routing, and Secrets Vault isolation.".to_owned(),
                streaming: false,
                model: Some("claude-sonnet-4-6".to_owned()),
                stop_reason: Some("end_turn".to_owned()),
                usage: None,
                stamp: Some("14:38".to_owned()),
            },
        },
    ];
    let mtg_rows = mtg_entries
        .iter()
        .enumerate()
        .map(|(i, e)| crate::session::Row::Entry {
            key: format!("entry:{}", e.id),
            entry_idx: i,
            prompts: Vec::new(),
        })
        .collect();
    s.session.slices.insert(
        "sess-mtg-01".to_owned(),
        crate::session::SessionSlice {
            id: "sess-mtg-01".to_owned(),
            title: "Weekly Architecture Sync".to_owned(),
            entries: mtg_entries,
            rows: mtg_rows,
            rows_version: 1,
            prefix_version: 1,
            loaded: true,
            activity: crate::session::SessionActivity::Idle,
            scroll: crate::session::TranscriptScrollState::default(),
            ..Default::default()
        },
    );
}

pub fn scene_viewer_meetings(s: &mut State) {
    seed_viewer_meetings(s);
}

pub fn scene_viewer_meetings_dark(s: &mut State) {
    seed_viewer_meetings(s);
}

// ---------------------------------------------------------------------------
// 15. Infinite Whiteboard Canvas (`/whiteboards/wb-01`)
// ---------------------------------------------------------------------------

fn frame_colour_str(c: FrameColour) -> &'static str {
    match c {
        FrameColour::Blue => "blue",
        FrameColour::Green => "green",
        FrameColour::Amber => "amber",
        FrameColour::Red => "red",
        FrameColour::Violet => "violet",
        FrameColour::Neutral => "neutral",
    }
}

fn port_str(p: Port) -> &'static str {
    match p {
        Port::North => "n",
        Port::East => "e",
        Port::South => "s",
        Port::West => "w",
    }
}

fn card_kind_str(k: &CardKind) -> &'static str {
    k.kind_name()
}

/// Seed both the real 7-map `yrs::Doc` in `s.doc_sync.channels[doc_id]` and the decoded
/// `OpenBoardState` in `s.whiteboard.open[doc_id]`.
fn seed_whiteboard_ydoc(s: &mut State, doc_id: &str, board: &Board) {
    let doc = Doc::new();
    {
        let meta = doc.get_or_insert_map("meta");
        let cards = doc.get_or_insert_map("cards");
        let links = doc.get_or_insert_map("links");
        let frames = doc.get_or_insert_map("frames");
        let ink = doc.get_or_insert_map("ink");
        let _marks = doc.get_or_insert_map("marks");
        let aliases = doc.get_or_insert_map("aliases");

        let mut txn = doc.transact_mut();
        meta.insert(&mut txn, "v", Any::from(board.schema as f64));
        meta.insert(&mut txn, "title", Any::from(board.title.as_str()));

        for fr in board.frames.values() {
            let fields: Vec<(&str, In)> = vec![
                ("title", In::Any(Any::from(fr.title.as_str()))),
                ("x", In::Any(Any::from(fr.x))),
                ("y", In::Any(Any::from(fr.y))),
                ("w", In::Any(Any::from(fr.w))),
                ("h", In::Any(Any::from(fr.h))),
                ("z", In::Any(Any::from(fr.z as f64))),
                ("colour", In::Any(Any::from(frame_colour_str(fr.colour)))),
                ("by", In::Any(Any::from("owner"))),
            ];
            let prelim: MapPrelim = fields.into_iter().collect();
            frames.insert(&mut txn, fr.id.as_str(), prelim);
        }

        for c in board.cards.values() {
            let mut fields: Vec<(&str, In)> = vec![
                ("kind", In::Any(Any::from(card_kind_str(&c.kind)))),
                ("x", In::Any(Any::from(c.x))),
                ("y", In::Any(Any::from(c.y))),
                ("w", In::Any(Any::from(c.w))),
                ("h", In::Any(Any::from(c.h))),
                ("z", In::Any(Any::from(c.z as f64))),
                ("title", In::Any(Any::from(c.title.as_str()))),
                ("body", In::Any(Any::from(c.body.as_str()))),
                ("state", In::Any(Any::from("idle"))),
                ("by", In::Any(Any::from("owner"))),
                ("versions", In::Array(ArrayPrelim::from(Vec::<In>::new()))),
            ];
            if let Some(col) = c.colour {
                fields.push(("colour", In::Any(Any::from(frame_colour_str(col)))));
            }
            if let Some(fid) = &c.frame_id {
                fields.push(("frame", In::Any(Any::from(fid.as_str()))));
            }
            let prelim: MapPrelim = fields.into_iter().collect();
            cards.insert(&mut txn, c.id.as_str(), prelim);
        }

        for l in board.links.values() {
            let mut fields: Vec<(&str, In)> = vec![
                ("from", In::Any(Any::from(l.from_id.as_str()))),
                ("to", In::Any(Any::from(l.to_id.as_str()))),
                ("from_port", In::Any(Any::from(port_str(l.from_port)))),
                ("to_port", In::Any(Any::from(port_str(l.to_port)))),
                ("by", In::Any(Any::from("owner"))),
            ];
            if let Some(lbl) = &l.label {
                fields.push(("label", In::Any(Any::from(lbl.as_str()))));
            }
            let prelim: MapPrelim = fields.into_iter().collect();
            links.insert(&mut txn, l.id.as_str(), prelim);
        }

        for st in board.ink.values() {
            let fields: Vec<(&str, In)> = vec![
                ("width", In::Any(Any::from(st.width))),
                ("n", In::Any(Any::from(st.points.len() as f64))),
                ("at", In::Any(Any::from(SCENE_NOW_MS as f64))),
            ];
            let prelim: MapPrelim = fields.into_iter().collect();
            ink.insert(&mut txn, st.id.as_str(), prelim);
        }

        for (id, alias) in &board.aliases {
            aliases.insert(&mut txn, id.as_str(), Any::from(alias.as_str()));
        }
    }

    let mut ch = DocChannel::new(doc_id.to_owned());
    ch.doc = doc;
    ch.conn = DocConnectionState::Synced;
    ch.save_status = SaveStatusKind::Saved;
    ch.revision = 1;
    ch.last_saved_ms = SCENE_NOW_MS as f64 - 10_000.0;
    ch.meta = Some(DocSnapshotMeta {
        id: doc_id.to_owned(),
        title: board.title.clone(),
        kind: "whiteboard".to_owned(),
        project: Some("theuth".to_owned()),
        updated_ms: SCENE_NOW_MS - 25 * MIN_MS,
        created_ms: SCENE_NOW_MS - 4 * DAY_MS,
        author_names: BTreeMap::from([("owner".to_owned(), "Sky".to_owned())]),
    });
    s.doc_sync.channels.insert(doc_id.to_owned(), ch);
    s.doc_sync.revision = s.doc_sync.revision.saturating_add(1);
}

fn seed_viewer_whiteboard(s: &mut State) {
    prepare_library_base(s, "/whiteboards/wb-01");

    s.whiteboard.list_loaded = true;
    s.whiteboard.list_loading = false;
    s.whiteboard.list = vec![
        make_doc_summary(
            "wb-01",
            "Surface 4 Spatial Map",
            DocKind::Whiteboard,
            Binding::Whiteboard,
            Some("theuth"),
            5_840,
            SCENE_NOW_I64 - 25 * MIN_MS as i64,
        ),
        make_doc_summary(
            "wb-02",
            "Mesh Sync Topology",
            DocKind::Whiteboard,
            Binding::Whiteboard,
            Some("theuth"),
            7_120,
            SCENE_NOW_I64 - 6 * DAY_MS as i64,
        ),
    ];

    let frames = BTreeMap::from([
        (
            "fr-arch".to_owned(),
            Frame {
                id: "fr-arch".to_owned(),
                title: "Core Engine & Sync".to_owned(),
                x: 40.0,
                y: 44.0,
                w: 500.0,
                h: 344.0,
                z: 0,
                colour: FrameColour::Blue,
            },
        ),
        (
            "fr-ui".to_owned(),
            Frame {
                id: "fr-ui".to_owned(),
                title: "Rune Viewers".to_owned(),
                x: 584.0,
                y: 44.0,
                w: 520.0,
                h: 368.0,
                z: 0,
                colour: FrameColour::Green,
            },
        ),
    ]);

    // 6 cards spanning Sticky (markdown), Note, Task, Web, Diagram (json-render), and Sticky.
    let cards = BTreeMap::from([
        (
            "card-1".to_owned(),
            Card {
                id: "card-1".to_owned(),
                kind: CardKind::Sticky,
                x: 64.0,
                y: 96.0,
                w: 204.0,
                h: 118.0,
                z: 1,
                title: "DocSync Invariant".to_owned(),
                body: "**All yrs mutations** emit V1 diffs over `doc_update` with offline queue retry.".to_owned(),
                colour: Some(FrameColour::Amber),
                frame_id: Some("fr-arch".to_owned()),
                state: CardState::Idle,
            },
        ),
        (
            "card-2".to_owned(),
            Card {
                id: "card-2".to_owned(),
                kind: CardKind::Note {
                    doc_id: "note-01".to_owned(),
                },
                x: 300.0,
                y: 96.0,
                w: 216.0,
                h: 132.0,
                z: 2,
                title: "Surface 4 Port Plan".to_owned(),
                body: "Note · 9 blocks · Synced 18m ago".to_owned(),
                colour: Some(FrameColour::Blue),
                frame_id: Some("fr-arch".to_owned()),
                state: CardState::Idle,
            },
        ),
        (
            "card-3".to_owned(),
            Card {
                id: "card-3".to_owned(),
                kind: CardKind::Task {
                    task_id: "T-248".to_owned(),
                },
                x: 152.0,
                y: 252.0,
                w: 244.0,
                h: 112.0,
                z: 3,
                title: "T-248 Verify 30 Scenes".to_owned(),
                body: "In Progress · P1 · zero overflow gate".to_owned(),
                colour: Some(FrameColour::Violet),
                frame_id: Some("fr-arch".to_owned()),
                state: CardState::Idle,
            },
        ),
        (
            "card-4".to_owned(),
            Card {
                id: "card-4".to_owned(),
                kind: CardKind::Web {
                    url: "https://www.inkandswitch.com/local-first/".to_owned(),
                    live: false,
                },
                x: 608.0,
                y: 92.0,
                w: 216.0,
                h: 122.0,
                z: 4,
                title: "Local-First Software".to_owned(),
                body: "inkandswitch.com · preserved snapshot".to_owned(),
                colour: Some(FrameColour::Green),
                frame_id: Some("fr-ui".to_owned()),
                state: CardState::Idle,
            },
        ),
        (
            "card-5".to_owned(),
            Card {
                id: "card-5".to_owned(),
                kind: CardKind::Sticky,
                x: 608.0,
                y: 236.0,
                w: 216.0,
                h: 120.0,
                z: 5,
                title: "Send to Chat Budget".to_owned(),
                body: "Pack selected cards and anchored ink strokes within context budget.".to_owned(),
                colour: Some(FrameColour::Neutral),
                frame_id: Some("fr-ui".to_owned()),
                state: CardState::Idle,
            },
        ),
        (
            "card-6".to_owned(),
            Card {
                id: "card-6".to_owned(),
                kind: CardKind::Diagram {
                    lang: "json-render".to_owned(),
                },
                x: 844.0,
                y: 92.0,
                w: 244.0,
                h: 264.0,
                z: 6,
                title: "Whiteboard Workflow".to_owned(),
                body: r#"{"root":"stack","elements":{"stack":{"type":"Stack","props":{"gap":"sm"},"children":["h","m1","m2"]},"h":{"type":"Heading","props":{"text":"Sync Pipeline","level":"h4"}},"m1":{"type":"Metric","props":{"label":"Cards","value":"6 active","trend":"up"}},"m2":{"type":"Badge","props":{"text":"CRDT Live","variant":"success"}}}}"#.to_owned(),
                colour: Some(FrameColour::Blue),
                frame_id: Some("fr-ui".to_owned()),
                state: CardState::Idle,
            },
        ),
    ]);

    // 3 Bezier links.
    let links = BTreeMap::from([
        (
            "lnk-1".to_owned(),
            Link {
                id: "lnk-1".to_owned(),
                from_id: "card-1".to_owned(),
                from_port: Port::East,
                to_id: "card-2".to_owned(),
                to_port: Port::West,
                label: Some("specifies".to_owned()),
            },
        ),
        (
            "lnk-2".to_owned(),
            Link {
                id: "lnk-2".to_owned(),
                from_id: "card-2".to_owned(),
                from_port: Port::East,
                to_id: "card-4".to_owned(),
                to_port: Port::West,
                label: Some("references".to_owned()),
            },
        ),
        (
            "lnk-3".to_owned(),
            Link {
                id: "lnk-3".to_owned(),
                from_id: "card-3".to_owned(),
                from_port: Port::East,
                to_id: "card-5".to_owned(),
                to_port: Port::West,
                label: Some("verifies".to_owned()),
            },
        ),
    ]);

    // 2 ink strokes (pen underline + highlighter accent).
    let ink = BTreeMap::from([
        (
            "ink-1".to_owned(),
            InkStroke {
                id: "ink-1".to_owned(),
                tool: InkTool::Pen,
                colour: InkColour::Red,
                width: 2.5,
                points: vec![
                    [72.0, 224.0, 0.55],
                    [110.0, 228.0, 0.72],
                    [156.0, 225.0, 0.80],
                    [204.0, 222.0, 0.74],
                    [248.0, 224.0, 0.60],
                    [262.0, 220.0, 0.45],
                ],
            },
        ),
        (
            "ink-2".to_owned(),
            InkStroke {
                id: "ink-2".to_owned(),
                tool: InkTool::Highlighter,
                colour: InkColour::Amber,
                width: 10.0,
                points: vec![
                    [620.0, 236.0, 0.65],
                    [668.0, 234.0, 0.70],
                    [722.0, 235.0, 0.72],
                    [776.0, 234.0, 0.68],
                    [824.0, 236.0, 0.55],
                ],
            },
        ),
    ]);

    let board = Board {
        schema: WB_SCHEMA,
        title: "Surface 4 Spatial Map".to_owned(),
        cards,
        frames,
        links,
        ink,
        marks: BTreeMap::new(),
        aliases: BTreeMap::from([
            ("card-1".to_owned(), "c1".to_owned()),
            ("card-2".to_owned(), "c2".to_owned()),
            ("card-3".to_owned(), "c3".to_owned()),
            ("card-4".to_owned(), "c4".to_owned()),
            ("card-5".to_owned(), "c5".to_owned()),
        ]),
    };

    seed_whiteboard_ydoc(s, "wb-01", &board);

    let mut open = OpenBoardState::default();
    open.doc_id = "wb-01".to_owned();
    open.board = board;
    open.yjs_revision = 1;
    open.viewport = Viewport {
        x: 24.0,
        y: 110.0,
        zoom: 0.82,
    };
    open.tool = WhiteboardTool::Select;
    open.ink_colour = InkColour::Ink;
    open.ink_size = 2.5;
    open.selected_cards = BTreeSet::from(["card-2".to_owned()]);
    open.composer_open = true;
    open.composer_draft = "Summarize the DocSync link between card-1 and card-2".to_owned();
    open.bound_sessions = vec![WhiteboardSession {
        bound_ms: SCENE_NOW_I64 - 40 * MIN_MS as i64,
        session: "sess-01".to_owned(),
        title: "Surface 4 Integration".to_owned(),
    }];
    open.active_session = Some("sess-01".to_owned());

    s.whiteboard.open.insert("wb-01".to_owned(), open);
}

pub fn scene_viewer_whiteboard(s: &mut State) {
    seed_viewer_whiteboard(s);
}

pub fn scene_viewer_whiteboard_dark(s: &mut State) {
    seed_viewer_whiteboard(s);
}

// ---------------------------------------------------------------------------
// 16. Deck Editor & Live Runtime (`/decks/deck-01`)
// ---------------------------------------------------------------------------

fn seed_viewer_deck(s: &mut State) {
    prepare_library_base(s, "/decks/deck-01");

    s.deck.list_loaded = true;
    s.deck.list_loading = false;
    s.deck.list = vec![
        DeckSummary {
            active_rev: Some(3),
            description: "Real-time RPC latency, doc_sync health, and cluster status.".to_owned(),
            home_engine_id: Some("local".to_owned()),
            id: "deck-01".to_owned(),
            pending_rev: None,
            pin: None,
            project: Some("theuth".to_owned()),
            section_count: 4,
            session_id: "sess-deck-01".to_owned(),
            stale: false,
            state: DecksRuntimeState::Streaming,
            title: "Engine Ops Telemetry".to_owned(),
            trusted: true,
            updated_ms: SCENE_NOW_I64 - 6 * MIN_MS as i64,
        },
        DeckSummary {
            active_rev: Some(1),
            description: "Surface 4 parity gates and headless scene regression checks.".to_owned(),
            home_engine_id: Some("local".to_owned()),
            id: "deck-02".to_owned(),
            pending_rev: None,
            pin: None,
            project: Some("rune-port".to_owned()),
            section_count: 3,
            session_id: "sess-deck-02".to_owned(),
            stale: false,
            state: DecksRuntimeState::ScheduledIdle,
            title: "Release Readiness Deck".to_owned(),
            trusted: true,
            updated_ms: SCENE_NOW_I64 - 31 * HOUR_MS as i64,
        },
    ];

    // 1. Surface (json-render catalog-strict)
    let surface_spec = json!({
        "root": "root",
        "elements": {
            "root": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "sm" },
                "children": ["metrics", "spark"]
            },
            "metrics": {
                "type": "MetricGrid",
                "props": {
                    "items": [
                        { "label": "RPC p50", "value": "3.1 ms", "trend": "down", "delta": "-0.4 ms" },
                        { "label": "RPC p99", "value": "11.4 ms", "trend": "down", "delta": "-1.2 ms" },
                        { "label": "Active Docs", "value": "14", "trend": "flat", "delta": "synced" }
                    ]
                }
            },
            "spark": {
                "type": "Sparkline",
                "props": { "values": [4.2, 3.8, 3.5, 3.9, 3.2, 3.1, 2.9, 3.1], "label": "Latency (ms)" }
            }
        }
    });

    // 2. Markdown section
    let markdown_body = concat!(
        "### On-Call Runbook\n\n",
        "- **Status**: All mesh peers healthy (`0.02%` error rate).\n",
        "- **DocSync WAL**: 18.2 MB / 256 MB budget.\n",
        "- **Next Checkpoint**: Automated snapshot in `15s`.\n"
    );

    // 3. OpenUI section
    let openui_body = concat!(
        "root = Card([\n",
        "  CardHeader(\"Cluster Health\", \"3 engines connected · zero retries\"),\n",
        "  TextContent(\"All yrs channels and MCP stdio servers are streaming within SLA.\"),\n",
        "  TagBlock([Tag(\"Streaming\", \"success\"), Tag(\"Trusted\", \"info\")])\n",
        "])"
    );

    // 4. HTML preview section
    let html_body = concat!(
        "<!doctype html><html><body style=\"font-family:system-ui;margin:12px;color:#1e293b\">",
        "<h4 style=\"margin:0 0 8px\">Latency Distribution</h4>",
        "<div style=\"display:flex;gap:6px;align-items:flex-end;height:48px\">",
        "<div style=\"width:18px;height:18px;background:#2e7694;border-radius:3px\"></div>",
        "<div style=\"width:18px;height:36px;background:#2e7694;border-radius:3px\"></div>",
        "<div style=\"width:18px;height:46px;background:#ba8030;border-radius:3px\"></div>",
        "<div style=\"width:18px;height:28px;background:#2e7694;border-radius:3px\"></div>",
        "<div style=\"width:18px;height:14px;background:#2e7694;border-radius:3px\"></div>",
        "</div></body></html>"
    );

    let sections = vec![
        DeckSection {
            alias: "metrics".to_owned(),
            archived: false,
            col_span: 6,
            content: serde_json::to_string_pretty(&surface_spec).unwrap_or_default(),
            created_at: SCENE_NOW_I64 - 3 * DAY_MS as i64,
            created_by: "owner".to_owned(),
            data_key: Some("metrics".to_owned()),
            height: Some(220),
            id: "sec-surface".to_owned(),
            kind: SectionKind::JsonRender,
            rank: 1.0,
            rev: 3,
            title: "Live Engine Metrics".to_owned(),
            updated_at: SCENE_NOW_I64 - 6 * MIN_MS as i64,
            updated_by: "owner".to_owned(),
        },
        DeckSection {
            alias: "runbook".to_owned(),
            archived: false,
            col_span: 6,
            content: markdown_body.to_owned(),
            created_at: SCENE_NOW_I64 - 3 * DAY_MS as i64,
            created_by: "owner".to_owned(),
            data_key: None,
            height: Some(220),
            id: "sec-markdown".to_owned(),
            kind: SectionKind::Note,
            rank: 2.0,
            rev: 2,
            title: "Runbook & Alerts".to_owned(),
            updated_at: SCENE_NOW_I64 - 14 * MIN_MS as i64,
            updated_by: "owner".to_owned(),
        },
        DeckSection {
            alias: "health".to_owned(),
            archived: false,
            col_span: 6,
            content: openui_body.to_owned(),
            created_at: SCENE_NOW_I64 - 2 * DAY_MS as i64,
            created_by: "owner".to_owned(),
            data_key: Some("cluster".to_owned()),
            height: Some(200),
            id: "sec-openui".to_owned(),
            kind: SectionKind::Openui,
            rank: 3.0,
            rev: 3,
            title: "Cluster Health Card".to_owned(),
            updated_at: SCENE_NOW_I64 - 6 * MIN_MS as i64,
            updated_by: "owner".to_owned(),
        },
        DeckSection {
            alias: "histogram".to_owned(),
            archived: false,
            col_span: 6,
            content: html_body.to_owned(),
            created_at: SCENE_NOW_I64 - 2 * DAY_MS as i64,
            created_by: "owner".to_owned(),
            data_key: Some("metrics".to_owned()),
            height: Some(200),
            id: "sec-html".to_owned(),
            kind: SectionKind::Html,
            rank: 4.0,
            rev: 1,
            title: "Latency Histogram Preview".to_owned(),
            updated_at: SCENE_NOW_I64 - 25 * MIN_MS as i64,
            updated_by: "owner".to_owned(),
        },
    ];

    let bind_report = vec![
        SectionBindReport {
            bind: Some("metrics".to_owned()),
            binds: Some(vec![ElementBindEntry {
                element: "metrics".to_owned(),
                path: "$.metrics".to_owned(),
                status: BindStatus::Bound,
            }]),
            detail: Some("Live frame #128".to_owned()),
            kind: SectionKind::JsonRender,
            last_frame_at: Some("2025-10-15T15:59:45Z".to_owned()),
            section_id: "sec-surface".to_owned(),
            status: BindStatus::Bound,
            title: "Live Engine Metrics".to_owned(),
        },
        SectionBindReport {
            bind: None,
            binds: None,
            detail: Some("Static note".to_owned()),
            kind: SectionKind::Note,
            last_frame_at: None,
            section_id: "sec-markdown".to_owned(),
            status: BindStatus::Static,
            title: "Runbook & Alerts".to_owned(),
        },
        SectionBindReport {
            bind: Some("cluster".to_owned()),
            binds: None,
            detail: Some("Live frame #128".to_owned()),
            kind: SectionKind::Openui,
            last_frame_at: Some("2025-10-15T15:59:45Z".to_owned()),
            section_id: "sec-openui".to_owned(),
            status: BindStatus::Bound,
            title: "Cluster Health Card".to_owned(),
        },
        SectionBindReport {
            bind: Some("metrics".to_owned()),
            binds: None,
            detail: Some("Live frame #128".to_owned()),
            kind: SectionKind::Html,
            last_frame_at: Some("2025-10-15T15:59:45Z".to_owned()),
            section_id: "sec-html".to_owned(),
            status: BindStatus::Bound,
            title: "Latency Histogram Preview".to_owned(),
        },
    ];

    let live_data = json!({
        "metrics": {
            "p50_ms": 3.1,
            "p99_ms": 11.4,
            "active_docs": 14,
            "error_rate": "0.02%"
        },
        "cluster": {
            "status": "healthy",
            "engines": 3
        }
    });

    let detail = DeckDetail {
        active_script: Some(ScriptRevision {
            approved_at: Some("2025-10-14T10:00:00Z".to_owned()),
            approved_by: Some("owner".to_owned()),
            auto_approved: false,
            change_summary: "Emit RPC latency percentiles and cluster health every 30s".to_owned(),
            code: "import json, time\nprint(json.dumps({'metrics': {'p50_ms': 3.1, 'p99_ms': 11.4}}))\n".to_owned(),
            code_sha256: "f1a2b3c4d5e6".to_owned(),
            created_at: "2025-10-14T09:55:00Z".to_owned(),
            deck_id: "deck-01".to_owned(),
            declared_actions: Vec::new(),
            interval_secs: Some(30),
            limits: None,
            mode: ScriptMode::Streaming,
            proposed_by: "owner".to_owned(),
            rejected_reason: None,
            rev: 3,
            revision_sha256: "9e8d7c6b5a4f".to_owned(),
            schedule_cron: None,
            status: ScriptStatus::Approved,
            triggers: Vec::new(),
        }),
        bind_report,
        doc: DeckDocSnapshot {
            archived_sections: Vec::new(),
            columns: 12,
            description: "Real-time RPC latency, doc_sync health, and cluster status.".to_owned(),
            doc_id: "deck-01".to_owned(),
            focus: None,
            layout: "grid".to_owned(),
            script_ref: DeckScriptRef {
                active_rev: Some(3),
                mode: Some("streaming".to_owned()),
                pending_rev: None,
                schedule: Some("30s".to_owned()),
                updated_at: SCENE_NOW_I64 - 6 * MIN_MS as i64,
            },
            sections,
            title: "Engine Ops Telemetry".to_owned(),
        },
        last_snapshot: Some(DeckSnapshot {
            created_at: "2025-10-15T15:59:45Z".to_owned(),
            data: live_data.clone(),
            deck_id: "deck-01".to_owned(),
            run_epoch: 4,
            script_rev: 3,
            section: None,
            seq: 128,
            snapshot_id: "snap-deck-128".to_owned(),
        }),
        live_frame: Some(LiveFrame {
            data: live_data.clone(),
            deck_id: "deck-01".to_owned(),
            emitted_at: "2025-10-15T15:59:45Z".to_owned(),
            run_epoch: 4,
            script_rev: 3,
            section: None,
            seq: 128,
        }),
        pending_script: None,
        runtime: DeckRuntimeStatus {
            active_rev: Some(3),
            checkout_alive: true,
            consecutive_failures: 0,
            deck_id: "deck-01".to_owned(),
            last_error: None,
            last_error_at: None,
            last_ok_at: Some("2025-10-15T15:59:45Z".to_owned()),
            last_ok_snapshot_id: Some("snap-deck-128".to_owned()),
            mesh: None,
            pending_approval: None,
            pending_rev: None,
            run_epoch: 4,
            session_id: "sess-deck-01".to_owned(),
            stale: false,
            state: DecksRuntimeState::Streaming,
            step_count: 128,
            trusted: true,
        },
        runtime_summary: RuntimeSummary {
            cron: None,
            interval_secs: Some(30),
            last_error: None,
            last_frame_at: Some("2025-10-15T15:59:45Z".to_owned()),
            next_run_at: Some("2025-10-15T16:00:15Z".to_owned()),
            state: RuntimeSummaryState::Live,
        },
        trust: DeckTrustState {
            granted_at: Some("2025-10-14T10:00:00Z".to_owned()),
            granted_by: Some("owner".to_owned()),
            reason: Some("Local telemetry script verified".to_owned()),
            revoked_at: None,
            revoked_by: None,
            trusted: true,
        },
        trust_audit: Vec::new(),
    };

    let mut entry = crate::deck::DeckLiveEntry::default();
    entry.deck_id = "deck-01".to_owned();
    entry.detail = Some(detail);
    entry.loading = false;
    entry.error = None;
    entry.run_epoch = 4;
    entry.last_seq = 128;
    entry.live_data = Some(live_data);
    entry.edit_mode = false;

    s.deck.open.insert("deck-01".to_owned(), entry);
}

pub fn scene_viewer_deck(s: &mut State) {
    seed_viewer_deck(s);
}

pub fn scene_viewer_deck_dark(s: &mut State) {
    seed_viewer_deck(s);
}
