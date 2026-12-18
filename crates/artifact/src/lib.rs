//! Artifact plugin (design doc 35): files the agent makes for the user, shown
//! in chat. One tool, `show` ([`tools::ShowTool`]); a content-addressed blob
//! store with a sqlite index ([`store::State`]); Typst PDF compile ([`pdf`])
//! and SVG raster ([`svg`]).
//!
//! Public surface consumed by other plugins:
//! - commands on the [`ARTIFACT_ACTOR`] actor ([`ArtifactActor`]): [`Show`],
//!   [`List`], [`Export`], [`search::SearchArtifacts`], [`search::Get`],
//!   [`search::ReadSearchMatch`], [`search::RefreshSearch`]; for the app
//!   plugin (46 §3): [`Commit`], [`GetRecord`], [`ClaimInvocation`],
//!   [`CompleteInvocation`], [`MarkInvocationUnknown`], [`GetInvocation`],
//!   [`ListInvocations`]
//! - events: [`ArtifactShown`]; [`snapshot`]'s fence pictures for chat channels (164)

/// Artifacts RPC methods and typed clients.
pub mod rpc_artifacts;
/// Hub RPC methods and typed clients.
pub mod rpc_hub;
/// Typst display-surface RPC (250 §2), owner `typst`.
pub mod rpc_typst;
/// Web archive store, RPC methods, and agent tools (252 Phase 1).
pub mod webarchive;

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([
        rpc_artifacts::rpc_module(server.clone()),
        rpc_hub::rpc_module(server.clone()),
        rpc_typst::rpc_module(server.clone()),
        webarchive::rpc::rpc_module(server),
    ])
    .expect("artifact RPC composition")
}

pub mod archive;
#[cfg(not(target_os = "ios"))]
pub mod blobs;
pub mod codeview;
pub mod export;
mod export_bundle;
pub mod inline;
pub mod kind;
pub mod layout;
pub mod media;
pub mod media_control;
pub mod media_notes;
pub mod mesh;
pub mod oauth_tile;
pub mod pdf;
pub mod preview;
pub mod render_tool;
pub mod rpc_support;
pub mod search;
pub mod show_time;
pub mod snapshot;
pub mod sniff;
pub mod store;
pub mod svg;
pub mod tileview;
pub mod tools;
pub mod webview;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use kameo::actor::Spawn;
use kameo::message::{Context, Message};
use kameo::reply::DelegatedReply;
use runtime::{Runtime, SessionId};
use serde::{Deserialize, Serialize};

pub use codeview::{
    DiffFileStat, DiffMode, DiffSpec, DiffViewOpened, DiffViewText, FileViewChange, FileViewOpened,
    FileViewText, ShowDiffArgs, ShowDiffTool, ShowFileArgs, ShowFileTool,
};
pub use export::{EXPORT_SESSION, ExportAsset, ExportDoc, ExportFormat, ExportResult};
pub use layout::{
    LayoutCallId, LayoutCommandAnswer, LayoutCommandRequested, LayoutCommandResolved, LayoutOp,
    PaneEdge, PanePlacement,
};
pub use media::{MediaCaption, MediaGalleryItem, MediaMeta, WaveformPeaks};
pub use media_control::{
    MediaControlArgs, MediaControlReply, MediaControlRequestId, MediaControlRequested,
    MediaControlResolved, MediaControlTool,
};
pub use media_notes::{
    MediaNote, MediaNoteAuthor, MediaNoteBody, MediaNoteTarget, MediaNotesAddArgs,
    MediaNotesAddTool, MediaNotesArgs, MediaNotesTool, MediaNotesUpdated, NewMediaNote,
};
pub use pdf::{Diag, Source};
pub use show_time::{SHOW_TIME_PROMPT, ShowTimeArgs, ShowTimeTool, TimeArg};
pub use store::{
    Claim, CommitError, Invocation, InvocationStatus, ListPage, MAX_INVOCATION_RESULT,
    MAX_LIST_INVOCATIONS, State, Stores, args_hash,
};
pub use svg::Raster;
pub use tileview::{
    NoteViewOpened, PtyViewOpened, ShowNoteArgs, ShowNoteTool, ShowWhiteboardArgs,
    ShowWhiteboardTool, WhiteboardViewOpened,
};
#[cfg(not(target_os = "ios"))]
pub use tileview::{ShowPtyArgs, ShowPtyTool};
pub use tools::ShowArgs;
pub use webview::{
    ShowWebArgs, ShowWebTool, WebViewCallAnswer, WebViewCallId, WebViewCallRequested,
    WebViewCallResolved, WebViewOp, WebViewOpened, WebViewState, WebViewStateReply, WebViewsTool,
};

/// Registry name of the [`ArtifactActor`].
pub const ARTIFACT_ACTOR: &str = "artifact";
/// Largest non-media artifact (35 §9). Video, audio, and image artifacts are streamed without a size cap.
pub const MAX_BYTES: u64 = 32 * 1024 * 1024;
/// Largest 3D model artifact (236 contract §6).
pub const MAX_MODEL_BYTES: u64 = 100 * 1024 * 1024;
/// Largest preview PNG sidecar (236 contract §6).
pub const MAX_PNG_BYTES: u64 = 4 * 1024 * 1024;

/// Optional preview renderer hook registered by `theuth-3d` so `show{path: "*.glb"}`
/// can synthesize `<id>.preview.png` without creating a crate cycle.
pub type ModelPreviewFn = Arc<dyn Fn(&[u8], &str) -> Result<Vec<u8>, String> + Send + Sync>;

static MODEL_PREVIEW: OnceLock<ModelPreviewFn> = OnceLock::new();

/// Install the process-wide 3D model preview callback (idempotent; first wins).
pub fn install_model_preview(f: ModelPreviewFn) {
    let _ = MODEL_PREVIEW.set(f);
}

pub(crate) fn model_preview_hook() -> Option<ModelPreviewFn> {
    MODEL_PREVIEW.get().cloned()
}

/// `artifact:` config section (35 §10).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtifactConfig {
    /// `false`: no `show` tool, no prompt block; blobs and index kept.
    pub enabled: bool,
    /// Extra directories searched for PDF fonts, besides system and embedded fonts.
    pub fonts: Vec<PathBuf>,
}

impl Default for ArtifactConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            fonts: Vec::new(),
        }
    }
}

/// How an artifact renders; derived from the extension at show time (35 §3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// `md`, `markdown`.
    Markdown,
    /// `txt`, `log`, code.
    Text,
    /// `csv`, `tsv`.
    Csv,
    /// `png`, `jpg`, `jpeg`, `gif`, `webp`.
    Image,
    /// `mp4`, `webm`, `mov`, `m4v`.
    Video,
    /// `mp3`, `wav`, `ogg`, `m4a`, `flac`, `aac`.
    Audio,
    /// `svg`.
    Svg,
    /// `pdf`.
    Pdf,
    /// `html`, `htm`.
    Html,
    /// A validated OpenUI app (`.openui`, 46 §3.2). Never derived from an
    /// extension: only [`Commit`] creates one.
    App,
    /// `zip`, `tar`, `tgz`, `tar.gz` (and `tar.bz2`/`tbz2`): a listing without
    /// extraction as a `<blob>.listing.json` sidecar ([`archive`]).
    Archive,
    /// `mmd`, `mermaid`: a standalone diagram source.
    Mermaid,
    /// `glb`, `gltf`, `stl`, `3mf`: a 3D model artifact (design doc 236 §8.1).
    Model,
    /// `scene3d`: a 3D data visualization scene spec (design doc 236 §8.1).
    Scene,
    /// `typ`: a Typst document, compiled to SVG pages in the app (design doc 250 §3).
    Typst,
    /// An offline web archive manifest (`<site>-<slug>.webarchive.json`, design doc 252 §6.1).
    /// Never derived from an extension: only the webarchive pipeline creates one.
    WebArchive,
    /// Anything else: download only.
    File,
}

impl Kind {
    /// The wire / index spelling (`"markdown"`, …).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Text => "text",
            Self::Csv => "csv",
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Svg => "svg",
            Self::Pdf => "pdf",
            Self::Html => "html",
            Self::App => "app",
            Self::Archive => "archive",
            Self::Mermaid => "mermaid",
            Self::Model => "model",
            Self::Scene => "scene",
            Self::Typst => "typst",
            Self::WebArchive => "webarchive",
            Self::File => "file",
        }
    }

    /// Inverse of [`Kind::as_str`].
    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Markdown,
            Self::Text,
            Self::Csv,
            Self::Image,
            Self::Video,
            Self::Audio,
            Self::Svg,
            Self::Pdf,
            Self::Html,
            Self::App,
            Self::Archive,
            Self::Mermaid,
            Self::Model,
            Self::Scene,
            Self::Typst,
            Self::WebArchive,
            Self::File,
        ]
        .into_iter()
        .find(|k| k.as_str() == s)
    }
}

/// Keyset pagination cursor for [`List`] / `list_artifacts`: identifies a row in the
/// total order `ORDER BY created_at DESC, rowid DESC`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Cursor {
    /// Unix seconds (`artifacts.created_at`).
    pub created_at: i64,
    /// SQLite row id (`artifacts.rowid`).
    pub rowid: i64,
}

/// One shown file: an immutable snapshot with a name and a version (35 §3.3).
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Artifact {
    /// `sha256[..16]` of the bytes, hex; also the blob file stem.
    pub id: String,
    /// Owning session.
    pub session: SessionId,
    /// The `show` tool call this record belongs to.
    pub call_id: String,
    /// `report.pdf`.
    pub name: String,
    /// Card title.
    pub title: String,
    /// Rendering kind.
    pub kind: Kind,
    /// Mime type.
    pub mime: String,
    /// Blob size.
    pub bytes: u64,
    /// Per `(session, name)`, 1-based.
    pub version: u32,
    /// `<data_dir>/artifacts/<id>.<ext>`.
    pub path: PathBuf,
    /// `<data_dir>/artifacts/<sha16>.md|.typ` for compiled PDFs.
    pub source: Option<PathBuf>,
    /// `<data_dir>/artifacts/<id>.preview.png` for compiled PDFs and SVGs.
    pub preview: Option<PathBuf>,
    /// Page count of a compiled PDF.
    pub pages: Option<u32>,
    /// The `path` argument when the model showed an existing file.
    pub origin: Option<PathBuf>,
    /// Structured media metadata for `video`, `audio`, and `image` cards (media-kit contract §1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaMeta>,
    /// Unix seconds.
    pub created_at: i64,
    /// SQLite `rowid` of this record, paired with `created_at` to form a [`Cursor`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rowid: Option<i64>,
    /// Resolved project label (design 233 §10): live root session's project, else
    /// `source_doc`'s project, else `notebook`'s project, else `project_snapshot`.
    #[serde(default)]
    pub project: Option<String>,
}

impl Artifact {
    /// Keyset pagination cursor for this record, when backed by a SQLite row.
    pub fn cursor(&self) -> Option<Cursor> {
        self.rowid.map(|rowid| Cursor {
            created_at: self.created_at,
            rowid,
        })
    }
}

/// Event: a `show` call completed (35 §3.3). Wire shape `{ "type": "ArtifactShown", … }`.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct ArtifactShown {
    /// Owning session.
    pub session: SessionId,
    /// The tool call (joins the card).
    pub call_id: String,
    /// The record.
    pub artifact: Artifact,
}

impl wire::WireEvent for ArtifactShown {
    const TOPIC: &'static str = "artifact.shown";
}

/// `ask` → `Result<Artifact, String>`: snapshot, render, record, publish
/// [`ArtifactShown`]. Runs off the mailbox: a compile takes seconds.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Show {
    /// Owning session.
    pub session: SessionId,
    /// Tool call id.
    pub call_id: String,
    /// Tool arguments.
    pub args: ShowArgs,
}

/// `ask` → `Vec<Artifact>`, newest first. `session: Some` → that session;
/// `descendants` widens to its subtree (asked from the agent supervisor).
/// `None` → every session (the explorer). Optional `limit`, `after` (newer-than),
/// and `before` (older-than) page by `(created_at DESC, rowid DESC)`.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct List {
    /// Root session; `None` = every session.
    pub session: Option<SessionId>,
    /// Include every session under it.
    pub descendants: bool,
    /// Maximum number of rows to return; `None` = all rows.
    pub limit: Option<u32>,
    /// Return only rows strictly newer than this cursor.
    pub after: Option<Cursor>,
    /// Return only rows strictly older than this cursor.
    pub before: Option<Cursor>,
}

/// `ask` → `Result<PathBuf, String>`: copy the blob to `dest` (parent created;
/// refuses to overwrite). A private blob only through its tree's authorized
/// `session`, as [`search::Get`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Export {
    /// Artifact id.
    pub id: String,
    /// Destination file.
    pub dest: PathBuf,
    /// An authorized session whose private tree may hold the artifact.
    pub session: Option<SessionId>,
}

/// `ask` → `Result<Artifact, CommitError>`: publish already-validated bytes as
/// a record of any [`Kind`], including [`Kind::App`], with an optional opaque
/// source blob (46 §3.2–§3.3). The blob and source are written first; the row
/// is inserted with its version in one statement that also checks
/// `expected_base`; [`ArtifactShown`] publishes only after both. Records are
/// immutable: a `call_id` already recorded returns that record when session,
/// name, kind, title, bytes and source sidecar all match, and
/// `CommitError::Other` otherwise. Runs off the mailbox like [`Show`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Commit {
    /// Owning session.
    pub session: SessionId,
    /// Record key: the publishing tool call.
    pub call_id: String,
    /// `panel.openui`; needs an extension.
    pub name: String,
    /// Card title.
    pub title: String,
    /// Rendering kind; the caller vouches for validation.
    pub kind: Kind,
    /// The artifact bytes.
    pub bytes: Vec<u8>,
    /// `(suffix, bytes)` of a sidecar stored as `<sha16(bytes)>.<suffix>`
    /// (its own hash, not the artifact's), e.g. `("app.json", metadata)`.
    pub source: Option<(String, Vec<u8>)>,
    /// Compare-and-swap: insert only while this `call_id` is the latest
    /// version of `(session, name)`; `None` inserts unconditionally.
    pub expected_base: Option<String>,
}

/// `ask` → `Result<Artifact, CommitError>`: sibling of [`Commit`] for artifacts
/// that also carry a `<id>.preview.png` sidecar and a stem-matched source sidecar
/// such as `<id>.source.forma` (design doc 236 §4.1, contract §6).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommitWithSidecars {
    /// Owning session.
    pub session: SessionId,
    /// Record key: the publishing tool call.
    pub call_id: String,
    /// Artifact filename with extension (e.g. `flange.glb`).
    pub name: String,
    /// Card title.
    pub title: String,
    /// Rendering kind; the caller vouches for validation.
    pub kind: Kind,
    /// The artifact bytes.
    pub bytes: Vec<u8>,
    /// Optional `(suffix, bytes)` stored as `<id>.<suffix>` (e.g. `("source.forma", script)`).
    pub source: Option<(String, Vec<u8>)>,
    /// Optional PNG preview bytes stored as `<id>.preview.png`.
    pub preview: Option<Vec<u8>>,
}

/// `ask` → `Result<Artifact, String>`: the record of one tool call.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetRecord {
    /// Record key.
    pub call_id: String,
}

/// `ask` → `Result<Claim, String>`: atomically insert a `running` app
/// invocation keyed by `request_id` (46 §6.4), only while `record_call_id`
/// is a [`Kind::App`] record of `session` (`Err` otherwise). `args` are
/// hashed canonically ([`args_hash`]); a repeat with the same identity and
/// hash returns the stored row, a repeat with different input is a conflict.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClaimInvocation {
    /// Client-chosen, stable across transport retries of one activation.
    pub request_id: String,
    /// Owning session (purged with it).
    pub session: SessionId,
    /// The app record (`Artifact::call_id`).
    pub record_call_id: String,
    /// The bound Query/Mutation statement.
    pub statement_id: String,
    /// The press this invocation belongs to, if any.
    pub action_id: Option<String>,
    /// Resolved tool name.
    pub tool: String,
    /// Concrete arguments; only their hash is stored.
    pub args: serde_json::Value,
}

/// `ask` → `Result<(), String>`: finish a `running` invocation. `result` is
/// the caller-redacted display value, stored up to [`MAX_INVOCATION_RESULT`]
/// serialized bytes (larger → an `{"omitted": …}` marker). `Err` when the row
/// is missing or no longer running.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompleteInvocation {
    /// Row key.
    pub request_id: String,
    /// `true` → `succeeded`, `false` → `failed`.
    pub ok: bool,
    /// Redacted, bounded result.
    pub result: Option<serde_json::Value>,
}

/// `ask` → `Result<Option<Invocation>, String>`: current status and stored
/// result; `Ok(None)` is "no such request", `Err` an unreadable index.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetInvocation {
    /// Row key.
    pub request_id: String,
}

/// `ask` → `Result<(), String>`: a `running` invocation whose dispatch
/// outcome cannot be proven (the registry call failed after the durable
/// claim, the reply never arrived) becomes `unknown`, never `failed`: the
/// tool may have run. `reason` is caller-redacted like
/// [`CompleteInvocation::result`] and stored as `{"unknown": reason}`,
/// bounded the same way. `Err` when the row is missing or no longer running.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarkInvocationUnknown {
    /// Row key.
    pub request_id: String,
    /// Redacted, short: why the outcome is unknowable.
    pub reason: Option<String>,
}

/// `ask` → `Result<Vec<Invocation>, String>`: the invocations of one app
/// record, newest first, at most `min(limit, MAX_LIST_INVOCATIONS)`. Rows
/// exist only while the record does (claims require it, session deletion
/// purges both), so reopening an app after a restart can still find its
/// request ids and their final statuses.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ListInvocations {
    /// The app record.
    pub record_call_id: String,
    /// Newest rows wanted; capped at [`MAX_LIST_INVOCATIONS`].
    pub limit: usize,
}

/// Per-kind artifact storage usage returned by `artifacts.storage_stats`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ArtifactKindStorage {
    /// Artifact kind string (`"video"`, `"audio"`, `"image"`, `"pdf"`, …).
    pub kind: String,
    /// Deduplicated stored blob bytes for this kind.
    pub bytes: u64,
    /// Number of artifact records of this kind.
    pub count: u64,
}

/// Total artifact storage usage grouped by kind, returned by `artifacts.storage_stats`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ArtifactStorageStats {
    /// Per-kind totals, ordered by `bytes DESC, kind ASC`.
    pub kinds: Vec<ArtifactKindStorage>,
    /// Sum of deduplicated stored bytes across all kinds.
    pub total_bytes: u64,
}

/// `ask` → `Arc<Stores>`: internal accessor for `webarchive::rpc` handlers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GetStores;

/// `ask` → `Result<ArtifactStorageStats, String>`: aggregate artifact storage totals by kind.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct StorageStats;

/// `ask` → `Result<Vec<MediaNote>, String>`: read persisted W3C Web Annotation notes from
/// `<artifact>.notes.json` for `card` (`call_id` or `id`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetMediaNotes {
    /// Target artifact `call_id` or content `id`.
    pub card: String,
    /// Optional owning session (required for private-tree artifacts).
    pub session: Option<SessionId>,
}

/// `ask` → `Result<Vec<MediaNote>, String>`: replace persisted notes in `<artifact>.notes.json`
/// for `card` and broadcast [`MediaNotesUpdated`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PutMediaNotes {
    /// Target artifact `call_id` or content `id`.
    pub card: String,
    /// Full replacement note list.
    pub notes: Vec<MediaNote>,
    /// Optional owning session (required for private-tree artifacts).
    pub session: Option<SessionId>,
}

/// `ask` → `Result<Vec<MediaNote>, String>`: append (or update by id) notes in
/// `<artifact>.notes.json` for `card` and broadcast [`MediaNotesUpdated`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddMediaNotes {
    /// Target artifact `call_id` or content `id`.
    pub card: String,
    /// New or updated notes.
    pub notes: Vec<NewMediaNote>,
    /// Default author when a note omits `author`.
    pub default_author: MediaNoteAuthor,
    /// Optional owning session (required for private-tree artifacts).
    pub session: Option<SessionId>,
}

/// The [`ARTIFACT_ACTOR`] actor.
#[derive(kameo::Actor)]
pub struct ArtifactActor {
    stores: Arc<Stores>,
}

impl ArtifactActor {
    /// The actor over `stores`; the caller spawns, registers and subscribes it.
    pub fn new(stores: Arc<Stores>) -> Self {
        Self { stores }
    }
}

/// Id-keyed lookups carry no session: ask the durable store first, then every
/// open private tree; the first answer `found` accepts wins, else the durable
/// one.
async fn any<T, E, Fut>(
    states: Vec<Arc<State>>,
    found: impl Fn(&Result<T, E>) -> bool,
    f: impl Fn(Arc<State>) -> Fut,
) -> Result<T, E>
where
    Fut: Future<Output = Result<T, E>>,
{
    let mut first = None;
    for s in states {
        let r = f(s).await;
        if found(&r) {
            return r;
        }
        first.get_or_insert(r);
    }
    first.expect("the durable store is always present")
}

impl Message<Show> for ArtifactActor {
    type Reply = DelegatedReply<Result<Artifact, String>>;

    async fn handle(&mut self, m: Show, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let state = match self.stores.state_for(m.session) {
            Ok(s) => s,
            Err(e) => {
                tx.send(Err(e));
                return reply;
            }
        };
        tokio::spawn(async move {
            tx.send(
                state
                    .show(m.session, m.call_id, m.args)
                    .await
                    .map(|s| s.artifact),
            );
        });
        reply
    }
}

impl Message<List> for ArtifactActor {
    type Reply = DelegatedReply<Vec<Artifact>>;

    async fn handle(&mut self, m: List, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        // `None` is the explorer: durable rows only; a private tree is never listed.
        let state = match m.session.map_or(Ok(self.stores.durable().clone()), |s| {
            self.stores.state_for(s)
        }) {
            Ok(s) => s,
            Err(_) => {
                tx.send(Vec::new());
                return reply;
            }
        };
        // Leaves the mailbox: `descendants` asks the agent supervisor.
        tokio::spawn(async move {
            let page = ListPage {
                limit: m.limit,
                after: m.after,
                before: m.before,
            };
            let list = state
                .list_page(m.session, m.descendants, page)
                .await
                .unwrap_or_else(|e| {
                    tracing::error!(session = ?m.session, "artifacts unreadable: {e:#}");
                    Vec::new()
                });
            tx.send(list);
        });
        reply
    }
}

impl Message<Export> for ArtifactActor {
    type Reply = Result<PathBuf, String>;

    async fn handle(&mut self, m: Export, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        any(self.stores.visible(m.session)?, Result::is_ok, |s| {
            let (id, dest) = (m.id.clone(), m.dest.clone());
            async move { s.export(&id, &dest).await }
        })
        .await
    }
}

impl Message<ExportDoc> for ArtifactActor {
    type Reply = DelegatedReply<Result<ExportResult, String>>;

    async fn handle(&mut self, m: ExportDoc, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let state = self.stores.durable().clone();
        tokio::spawn(async move { tx.send(state.export_doc(m).await) });
        reply
    }
}

impl Message<Commit> for ArtifactActor {
    type Reply = DelegatedReply<Result<Artifact, CommitError>>;

    async fn handle(&mut self, m: Commit, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let state = match self.stores.state_for(m.session) {
            Ok(s) => s,
            Err(e) => {
                tx.send(Err(CommitError::Other(e)));
                return reply;
            }
        };
        tokio::spawn(async move {
            tx.send(state.commit(m).await);
        });
        reply
    }
}

impl Message<CommitWithSidecars> for ArtifactActor {
    type Reply = DelegatedReply<Result<Artifact, CommitError>>;

    async fn handle(
        &mut self,
        m: CommitWithSidecars,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let state = match self.stores.state_for(m.session) {
            Ok(s) => s,
            Err(e) => {
                tx.send(Err(CommitError::Other(e)));
                return reply;
            }
        };
        tokio::spawn(async move {
            tx.send(state.commit_with_sidecars(m).await);
        });
        reply
    }
}

impl Message<search::SearchArtifacts> for ArtifactActor {
    type Reply = DelegatedReply<Result<::search::SearchPage<search::ArtifactSearchHit>, String>>;

    async fn handle(
        &mut self,
        m: search::SearchArtifacts,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        // Durable rows only: a private tree is never indexed (51 §4.5).
        let state = self.stores.durable().clone();
        // Leaves the mailbox: asks the agent for live sessions, matches on the blocking pool.
        tokio::spawn(async move {
            tx.send(state.search_artifacts(m.query, m.limit).await);
        });
        reply
    }
}

impl Message<search::SearchArtifactsScoped> for ArtifactActor {
    type Reply = DelegatedReply<Result<::search::SearchPage<search::ArtifactSearchHit>, String>>;

    async fn handle(
        &mut self,
        m: search::SearchArtifactsScoped,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        // Durable rows only: a private tree is never indexed (51 §4.5).
        let state = self.stores.durable().clone();
        tokio::spawn(async move {
            tx.send(
                state
                    .search_artifacts_scoped(m.query, m.limit, m.scope)
                    .await,
            );
        });
        reply
    }
}

impl Message<GetRecord> for ArtifactActor {
    type Reply = DelegatedReply<Result<Artifact, String>>;

    async fn handle(
        &mut self,
        m: GetRecord,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let states = self.stores.all();
        // Leaves the mailbox: `State::record` hydrates projects via `Agents::ListSessions`
        // and `DocumentActor`, avoiding a two-actor deadlock with `CloseTree` (joint review #7).
        tokio::spawn(async move {
            tx.send(
                any(states, Result::is_ok, |s| {
                    let call_id = m.call_id.clone();
                    async move { s.record(&call_id).await }
                })
                .await,
            );
        });
        reply
    }
}

impl Message<ClaimInvocation> for ArtifactActor {
    type Reply = Result<Claim, String>;

    async fn handle(
        &mut self,
        m: ClaimInvocation,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stores.state_for(m.session)?.claim(m).await
    }
}

impl Message<CompleteInvocation> for ArtifactActor {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: CompleteInvocation,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        any(self.stores.all(), Result::is_ok, |s| {
            let m = m.clone();
            async move { s.complete(m).await }
        })
        .await
    }
}

impl Message<GetInvocation> for ArtifactActor {
    type Reply = Result<Option<Invocation>, String>;

    async fn handle(
        &mut self,
        m: GetInvocation,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        any(
            self.stores.all(),
            |r| matches!(r, Ok(Some(_))),
            |s| {
                let request_id = m.request_id.clone();
                async move { s.invocation(&request_id).await }
            },
        )
        .await
    }
}

impl Message<MarkInvocationUnknown> for ArtifactActor {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: MarkInvocationUnknown,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        any(self.stores.all(), Result::is_ok, |s| {
            let m = m.clone();
            async move { s.mark_unknown(m).await }
        })
        .await
    }
}

impl Message<ListInvocations> for ArtifactActor {
    type Reply = Result<Vec<Invocation>, String>;

    async fn handle(
        &mut self,
        m: ListInvocations,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        any(
            self.stores.all(),
            |r: &Result<Vec<Invocation>, String>| matches!(r, Ok(v) if !v.is_empty()),
            |s| {
                let record = m.record_call_id.clone();
                async move { s.list_invocations(&record, m.limit).await }
            },
        )
        .await
    }
}

impl Message<search::Get> for ArtifactActor {
    type Reply = DelegatedReply<Result<Artifact, String>>;

    async fn handle(
        &mut self,
        m: search::Get,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let states = match self.stores.visible(m.session) {
            Ok(s) => s,
            Err(e) => {
                tx.send(Err(e));
                return reply;
            }
        };
        // Leaves the mailbox: asks the agent whether the owning session exists.
        tokio::spawn(async move {
            tx.send(
                any(states, Result::is_ok, |s| {
                    let call_id = m.call_id.clone();
                    async move { s.get(&call_id).await }
                })
                .await,
            );
        });
        reply
    }
}

impl Message<search::ReadSearchMatch> for ArtifactActor {
    type Reply = DelegatedReply<Result<search::ArtifactMatchContext, String>>;

    async fn handle(
        &mut self,
        m: search::ReadSearchMatch,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        // Durable only: a private tree is never indexed (51 §4.5), nor served here.
        let state = self.stores.durable().clone();
        tokio::spawn(async move {
            tx.send(state.read_search_match(m.call_id, m.query).await);
        });
        reply
    }
}

impl Message<GetStores> for ArtifactActor {
    type Reply = Arc<Stores>;

    async fn handle(&mut self, _: GetStores, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.stores.clone()
    }
}

impl Message<StorageStats> for ArtifactActor {
    type Reply = DelegatedReply<Result<ArtifactStorageStats, String>>;

    async fn handle(
        &mut self,
        _: StorageStats,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let state = self.stores.durable().clone();
        tokio::spawn(async move {
            tx.send(state.storage_stats().await);
        });
        reply
    }
}

impl Message<GetMediaNotes> for ArtifactActor {
    type Reply = DelegatedReply<Result<Vec<MediaNote>, String>>;

    async fn handle(
        &mut self,
        m: GetMediaNotes,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let stores = self.stores.clone();
        tokio::spawn(async move {
            let res = match media_notes::resolve_card(&stores, m.session, &m.card).await {
                Ok(art) => media_notes::read_notes(&art.path).await,
                Err(e) => Err(e),
            };
            tx.send(res);
        });
        reply
    }
}

impl Message<PutMediaNotes> for ArtifactActor {
    type Reply = DelegatedReply<Result<Vec<MediaNote>, String>>;

    async fn handle(
        &mut self,
        m: PutMediaNotes,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let stores = self.stores.clone();
        let rt = self.stores.durable().rt.clone();
        tokio::spawn(async move {
            let res = match media_notes::resolve_card(&stores, m.session, &m.card).await {
                Ok(art) => {
                    let mut notes = m.notes;
                    for n in &mut notes {
                        if n.card.trim().is_empty() {
                            n.card = art.call_id.clone();
                        }
                    }
                    match media_notes::write_notes(&art.path, &notes).await {
                        Ok(()) => {
                            rt.publish(MediaNotesUpdated {
                                session: art.session,
                                card: art.call_id,
                                notes: notes.clone(),
                            })
                            .await;
                            Ok(notes)
                        }
                        Err(e) => Err(e),
                    }
                }
                Err(e) => Err(e),
            };
            tx.send(res);
        });
        reply
    }
}

impl Message<AddMediaNotes> for ArtifactActor {
    type Reply = DelegatedReply<Result<Vec<MediaNote>, String>>;

    async fn handle(
        &mut self,
        m: AddMediaNotes,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let stores = self.stores.clone();
        let rt = self.stores.durable().rt.clone();
        tokio::spawn(async move {
            let res = match media_notes::resolve_card(&stores, m.session, &m.card).await {
                Ok(art) => {
                    match media_notes::append_notes(
                        &art.path,
                        &art.call_id,
                        m.notes,
                        m.default_author,
                    )
                    .await
                    {
                        Ok((_, all)) => {
                            rt.publish(MediaNotesUpdated {
                                session: art.session,
                                card: art.call_id,
                                notes: all.clone(),
                            })
                            .await;
                            Ok(all)
                        }
                        Err(e) => Err(e),
                    }
                }
                Err(e) => Err(e),
            };
            tx.send(res);
        });
        reply
    }
}

impl Message<search::RefreshSearch> for ArtifactActor {
    type Reply = ();

    async fn handle(&mut self, _: search::RefreshSearch, _: &mut Context<Self, Self::Reply>) {
        for s in self.stores.all() {
            s.refresh_search();
        }
    }
}

impl Message<agent::AgentEvent> for ArtifactActor {
    type Reply = ();

    async fn handle(&mut self, ev: agent::AgentEvent, _: &mut Context<Self, Self::Reply>) {
        let agent::AgentEvent::SessionDeleted { session } = ev else {
            return;
        };
        // 209 D9: what clients reported of the session's web view tiles goes with it.
        webview::forget(&[session]);
        // 212 §2: what the session showed in a file or diff tile.
        codeview::forget(&[session]);
        // A member of a closed private tree has nothing left; `state_for`
        // says so. Unknown ids are durable no-ops: the delete matches no rows.
        let Ok(state) = self.stores.state_for(session) else {
            return;
        };
        if let Err(e) = state.delete_session(session).await {
            tracing::warn!(%session, "artifact rows not deleted: {e:#}");
        }
    }
}

impl Message<document::Exported> for ArtifactActor {
    type Reply = ();

    /// 59 §7.2: a settled user edit of a markdown artifact's document — the
    /// export landed — becomes the next version of its `(session, name)`
    /// lineage and an `artifact-v<N>` snapshot. Off the mailbox: a blob write
    /// and a helper snapshot.
    async fn handle(&mut self, m: document::Exported, _: &mut Context<Self, Self::Reply>) {
        let document::Binding::Artifact { session, name } = m.binding else {
            return;
        };
        let Ok(session) = session.parse::<SessionId>() else {
            return;
        };
        let state = self.stores.durable().clone();
        tokio::spawn(async move {
            let bytes = match tokio::fs::read(&m.path).await {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!(%name, "artifact export unreadable: {e}");
                    return;
                }
            };
            match state.edit_version(session, &name, bytes).await {
                Ok(Some(a)) => {
                    if let Some(docs) = document::Handle::lookup()
                        && let Err(e) = docs
                            .actor()
                            .ask(document::Snapshot {
                                doc: m.doc,
                                label: format!("artifact-v{}", a.version),
                            })
                            .await
                    {
                        tracing::warn!(%name, "artifact edit snapshot: {e}");
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(%name, "artifact edit version: {e}"),
            }
        });
    }
}

impl Message<::tools::TreeOpened> for ArtifactActor {
    type Reply = ();

    async fn handle(&mut self, m: ::tools::TreeOpened, _: &mut Context<Self, Self::Reply>) {
        // In the mailbox on purpose: the next message for a member must find
        // its store. Migrating an empty in-memory index takes milliseconds.
        if let Err(e) = self
            .stores
            .open_tree(m.root, &m.sessions, &m.resources)
            .await
        {
            tracing::error!(root = %m.root, "private artifact store not opened: {e:#}");
        }
    }
}

impl Message<::tools::CloseTree> for ArtifactActor {
    type Reply = DelegatedReply<::tools::CloseAck>;

    async fn handle(
        &mut self,
        m: ::tools::CloseTree,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        webview::forget(&m.subtree);
        codeview::forget(&m.subtree);
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let stores = self.stores.clone();
        // Leaves the mailbox: waits for admitted writers (a PDF compile takes
        // seconds) and removes the blobs. Members are unmapped synchronously
        // inside `close_tree` before the first await, so nothing new is admitted.
        tokio::spawn(async move {
            let (ok, detail) = match stores.close_tree(&m.subtree).await {
                Ok(()) => (true, None),
                Err(e) => (false, Some(e)),
            };
            tx.send(::tools::CloseAck {
                owner: "artifact".into(),
                ok,
                detail,
            });
        });
        reply
    }
}

/// Declare artifact wire contracts even when rendering is disabled.
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<ArtifactShown>().await?;
    rt.register_wire_event::<WebViewOpened>().await?;
    rt.register_wire_event::<oauth_tile::OauthTile>().await?;
    rt.register_wire_event::<PtyViewOpened>().await?;
    rt.register_wire_event::<NoteViewOpened>().await?;
    rt.register_wire_event::<WhiteboardViewOpened>().await?;
    rt.register_wire_event::<FileViewOpened>().await?;
    rt.register_wire_event::<DiffViewOpened>().await?;
    rt.register_wire_event::<preview::PagePreviewRequested>()
        .await?;
    rt.register_wire_event::<preview::PagePreviewResolved>()
        .await?;
    rt.register_wire_event::<snapshot::FenceSnapshotRequested>()
        .await?;
    rt.register_wire_event::<snapshot::FenceSnapshotResolved>()
        .await?;
    rt.register_wire_event::<webview::WebViewCallRequested>()
        .await?;
    rt.register_wire_event::<webview::WebViewCallResolved>()
        .await?;
    rt.register_wire_event::<layout::LayoutCommandRequested>()
        .await?;
    rt.register_wire_event::<layout::LayoutCommandResolved>()
        .await?;
    rt.register_wire_event::<media_control::MediaControlRequested>()
        .await?;
    rt.register_wire_event::<media_control::MediaControlResolved>()
        .await?;
    rt.register_wire_event::<media_notes::MediaNotesUpdated>()
        .await?;
    Ok(())
}

/// The plugin (35 §0.10): reads `artifact`, opens the store, spawns
/// [`ArtifactActor`] as [`ARTIFACT_ACTOR`], subscribes it to
/// [`agent::AgentEvent`], sweeps orphan blobs, and registers `show`, the
/// prompt block and the private-tree lifecycle (51 §4.5) once the registry
/// is up.
pub struct ArtifactPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for ArtifactPlugin {
    fn name(&self) -> &'static str {
        "artifact"
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        use wire::RuntimeWire as _;
        let feed_rt = rt.clone();
        preview::watch_feed(std::sync::Arc::new(move || {
            feed_rt.wire_external_stream_count()
        }));
        // 209 D8: answers to tile calls relayed from another engine find their owner.
        webview::watch_calls(rt);
        let cfg: ArtifactConfig = rt.section("artifact").unwrap_or_else(|e| {
            tracing::debug!("no [artifact] config section, using defaults: {e}");
            ArtifactConfig::default()
        });
        if !cfg.enabled {
            tracing::info!("artifact disabled by config");
            return Ok(());
        }
        // 250: typeset's packages/templates live under the data dir; fonts as for PDFs.
        typeset::configure(typeset::Config {
            data_dir: Some(rt.data_dir.clone()),
            font_dirs: cfg.fonts.clone(),
            network: true,
        });
        let state = match State::open(&rt.data_dir, rt.clone(), cfg.fonts).await {
            Ok(s) => Arc::new(s),
            Err(e) => {
                tracing::warn!("artifact unavailable: {e:#}");
                return Ok(());
            }
        };
        let stores = Arc::new(Stores::new(state.clone()));
        {
            let feedback_stores = stores.clone();
            agent::attach::install_media_feedback_resolver(Arc::new(move |card: String| {
                let stores = feedback_stores.clone();
                Box::pin(async move {
                    let art = media_notes::resolve_card(&stores, None, &card).await.ok()?;
                    let notes = media_notes::read_notes(&art.path).await.ok()?;
                    if notes.is_empty() {
                        return None;
                    }
                    Some(media_notes::format_notes_inline(&art.call_id, &notes))
                })
            }));
        }
        let actor = ArtifactActor::spawn_with_mailbox(
            ArtifactActor {
                stores: stores.clone(),
            },
            runtime::subscriber_mailbox(),
        );
        actor.register(ARTIFACT_ACTOR)?;
        rt.subscribe::<ArtifactActor, agent::AgentEvent>(&actor)
            .await;
        rt.subscribe::<ArtifactActor, document::Exported>(&actor)
            .await;
        // 68 §7: blobs and spill files for replicas, on `theuth/artifacts/1`.
        tokio::spawn(mesh::serve(rt.clone(), stores.clone()));

        // 252 §6.4: attach the replicated web archive index tables once the replica plugin is up.
        {
            let rep_pool = state.pool().clone();
            let rep_rt = rt.clone();
            tokio::spawn(async move {
                if rep_rt
                    .lookup_when::<replica::Replica>(replica::REPLICA_ACTOR)
                    .await
                    .is_some()
                {
                    match replica::attach(&rep_pool, webarchive::REPLICATED_TABLES).await {
                        Ok(_handle) => {
                            tracing::debug!(
                                "attached web archive tables {:?} to replica",
                                webarchive::REPLICATED_TABLES
                            );
                        }
                        Err(e) => {
                            tracing::warn!("web archive replica attach failed: {e:#}");
                        }
                    }
                }
            });
        }

        tokio::spawn(async move {
            match state.sweep().await {
                Ok(0) => {}
                Ok(n) => tracing::info!("artifact sweep removed {n} orphan blobs"),
                Err(e) => tracing::warn!("artifact sweep failed: {e:#}"),
            }
        });

        let rt = rt.clone();
        tokio::spawn(async move {
            if let Some(reg) = rt
                .lookup_when::<::tools::ToolRegistry>(::tools::REGISTRY_ACTOR)
                .await
            {
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(tools::ReadTool {
                        stores: stores.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(tools::DocExportTool {
                        state: stores.durable().clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(tools::DocAttachTool {
                        data_dir: rt.data_dir.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(
                        tools::DocReadAttachmentTool {
                            data_dir: rt.data_dir.clone(),
                        },
                    )))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(tools::ShowTool {
                        stores: stores.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(rpc_typst::tool()))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(webview::ShowWebTool {
                        rt: rt.clone(),
                    })))
                    .await;
                oauth_tile::install(&rt);
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(show_time::ShowTimeTool)))
                    .await;
                #[cfg(not(target_os = "ios"))]
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(tileview::ShowPtyTool {
                        rt: rt.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(tileview::ShowNoteTool {
                        rt: rt.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(
                        tileview::ShowWhiteboardTool { rt: rt.clone() },
                    )))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(codeview::ShowFileTool {
                        rt: rt.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(codeview::ShowDiffTool {
                        rt: rt.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(webview::WebViewsTool)))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(preview::PagePreviewTool {
                        rt: rt.clone(),
                        stores: stores.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(
                        media_control::MediaControlTool {
                            rt: rt.clone(),
                            stores: stores.clone(),
                        },
                    )))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(media_notes::MediaNotesTool {
                        stores: stores.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(
                        webarchive::tools::ArchivePageTool {
                            stores: stores.clone(),
                        },
                    )))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(
                        webarchive::tools::ArchiveListTool {
                            stores: stores.clone(),
                        },
                    )))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(
                        webarchive::tools::ArchiveReadTool {
                            stores: stores.clone(),
                        },
                    )))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(
                        media_notes::MediaNotesAddTool {
                            stores,
                            rt: rt.clone(),
                        },
                    )))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(
                        render_tool::RenderVisualTool { rt: rt.clone() },
                    )))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(layout::ShowViewTool {
                        rt: rt.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(layout::PaneManageTool {
                        rt: rt.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterTool(Arc::new(layout::PaneListTool {
                        rt: rt.clone(),
                    })))
                    .await;
                let _ = reg
                    .ask(::tools::RegisterPrompt {
                        plugin: "artifact",
                        text: tools::PROMPT.to_owned(),
                    })
                    .await;
                let _ = reg
                    .ask(::tools::RegisterPrompt {
                        plugin: "show_time",
                        text: show_time::SHOW_TIME_PROMPT.to_owned(),
                    })
                    .await;
                let _ = reg
                    .tell(::tools::RegisterLifecycle {
                        owner: "artifact",
                        opened: Some(actor.clone().recipient()),
                        close: actor.reply_recipient(),
                    })
                    .await;
            }
        });
        Ok(())
    }
}

#[cfg(test)]
pub(crate) static GLOBAL_ACTOR_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

#[cfg(test)]
pub(crate) async fn evict_actor<A: kameo::Actor>(name: &str) {
    if let Ok(Some(actor)) = kameo::actor::ActorRef::<A>::lookup(name) {
        actor.kill();
        actor.wait_for_shutdown().await;
    }
    kameo::registry::ACTOR_REGISTRY
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(name);
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::Plugin as _;

    #[tokio::test]
    async fn artifact_plugin_registers_doc_attachment_tools() {
        let _lock = GLOBAL_ACTOR_TEST_LOCK.lock().await;
        evict_actor::<::tools::ToolRegistry>(::tools::REGISTRY_ACTOR).await;
        evict_actor::<::tools::Approval>(::tools::APPROVAL_ACTOR).await;
        evict_actor::<::tools::AskUser>(::tools::ASK_ACTOR).await;
        evict_actor::<::tools::Jobs>(::tools::JOBS_ACTOR).await;
        evict_actor::<ArtifactActor>(ARTIFACT_ACTOR).await;

        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        Box::new(::tools::ToolsPlugin).start(&rt).await.unwrap();
        Box::new(ArtifactPlugin).start(&rt).await.unwrap();

        let reg = rt
            .lookup_when::<::tools::ToolRegistry>(::tools::REGISTRY_ACTOR)
            .await
            .expect("tool registry registered");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let names = loop {
            let specs = reg.ask(::tools::ListTools(None)).await.unwrap();
            let names: Vec<String> = specs.into_iter().map(|s| s.name).collect();
            if names.iter().any(|n| n == "doc_attach")
                && names.iter().any(|n| n == "doc_read_attachment")
                && names.iter().any(|n| n == "render_visual")
                && names.iter().any(|n| n == "media_control")
                && names.iter().any(|n| n == "media_notes")
                && names.iter().any(|n| n == "media_notes_add")
                && names.iter().any(|n| n == "archive_page")
                && names.iter().any(|n| n == "archive_list")
                && names.iter().any(|n| n == "archive_read")
            {
                break names;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for doc_attach and doc_read_attachment in registry; saw: {names:?}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };

        assert!(names.iter().any(|n| n == "doc_export"));
        assert!(names.iter().any(|n| n == "doc_attach"));
        assert!(names.iter().any(|n| n == "doc_read_attachment"));
        assert!(names.iter().any(|n| n == "render_visual"));
        assert!(names.iter().any(|n| n == "media_control"));
        assert!(names.iter().any(|n| n == "media_notes"));
        assert!(names.iter().any(|n| n == "media_notes_add"));
        assert!(names.iter().any(|n| n == "show_time"));

        rt.shutdown.cancel();
        evict_actor::<ArtifactActor>(ARTIFACT_ACTOR).await;
        evict_actor::<::tools::ToolRegistry>(::tools::REGISTRY_ACTOR).await;
        evict_actor::<::tools::Approval>(::tools::APPROVAL_ACTOR).await;
        evict_actor::<::tools::AskUser>(::tools::ASK_ACTOR).await;
        evict_actor::<::tools::Jobs>(::tools::JOBS_ACTOR).await;
    }
}
