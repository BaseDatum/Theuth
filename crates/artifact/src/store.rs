//! The store: `<data_dir>/artifacts/` blobs by content hash plus the
//! `<data_dir>/artifacts.sqlite` index beside it (35 §3.3–§3.4; the
//! `knowledge/` + `knowledge.sqlite` layout) and `<data_dir>/artifacts.owners/`,
//! one OS-locked file per live opener ([`OWNERS`]). Truth is the index; blobs
//! without a row are swept at start.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use kameo::actor::ActorRef;
use runtime::{Runtime, SessionId};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tools::SessionResources;

use crate::archive;
use crate::kind::{self, Check, Receipt};
use crate::media::{self, MediaCaption, MediaGalleryItem, MediaMeta};
use crate::pdf::{self, Source};
use crate::search;
use crate::tools::ShowArgs;
use crate::{
    Artifact, ArtifactKindStorage, ArtifactShown, ArtifactStorageStats, ClaimInvocation, Commit,
    CommitWithSidecars, CompleteInvocation, Cursor, Kind, MAX_BYTES, MAX_MODEL_BYTES,
    MAX_PNG_BYTES, MarkInvocationUnknown, svg,
};
use crate::{inline, sniff};

/// Directory under `data_dir`.
pub const DIR: &str = "artifacts";
/// Index file name, beside [`DIR`] in `data_dir`.
pub const DB: &str = "artifacts.sqlite";
/// Largest serialized [`Invocation::result`] kept; larger results are
/// replaced by an `{"omitted": …}` marker (46 §6.4).
pub const MAX_INVOCATION_RESULT: usize = 64 * 1024;
/// Most rows one [`crate::ListInvocations`] answers.
pub const MAX_LIST_INVOCATIONS: usize = 64;

/// Why a [`Commit`] did not insert a row. Nothing is published on `Err`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommitError {
    /// `expected_base` is no longer the latest version of `(session, name)`;
    /// `latest` is the record that is (`None` when the name has no rows).
    Conflict {
        /// `call_id` of the current latest version; `None` when the name has no rows.
        latest: Option<String>,
    },
    /// Invalid input or a store failure; what the model may read.
    Other(String),
}

impl std::fmt::Display for CommitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict { latest: Some(l) } => {
                write!(f, "conflict: base is not latest ({l} is)")
            }
            Self::Conflict { latest: None } => f.write_str("conflict: base no longer exists"),
            Self::Other(e) => f.write_str(e),
        }
    }
}

impl From<CommitError> for String {
    fn from(e: CommitError) -> Self {
        e.to_string()
    }
}

/// Lifecycle of one app invocation row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum InvocationStatus {
    /// Claimed, dispatch in progress.
    Running,
    /// Completed with `ok: true`.
    Succeeded,
    /// Completed with `ok: false`.
    Failed,
    /// Was `running` when its owning harness stopped: outcome unknowable.
    Unknown,
}

impl InvocationStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [Self::Running, Self::Succeeded, Self::Failed, Self::Unknown]
            .into_iter()
            .find(|k| k.as_str() == s)
    }
}

/// One durable pressed invocation (46 §6.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Invocation {
    /// Row key.
    pub request_id: String,
    /// Owning session.
    pub session: SessionId,
    /// The app record.
    pub record_call_id: String,
    /// The bound statement.
    pub statement_id: String,
    /// The press, if any.
    pub action_id: Option<String>,
    /// Resolved tool name.
    pub tool: String,
    /// [`args_hash`] of the arguments.
    pub args_hash: String,
    /// Current status.
    pub status: InvocationStatus,
    /// Stored (redacted, bounded) result once completed.
    pub result: Option<serde_json::Value>,
    /// Unix seconds.
    pub started_at: i64,
    /// Unix seconds, once completed.
    pub finished_at: Option<i64>,
}

/// Outcome of [`ClaimInvocation`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Claim {
    /// Inserted as `running`; the caller dispatches.
    New,
    /// Same request id, same identity and arguments: do not dispatch again.
    Existing(Box<Invocation>),
    /// Same request id, different identity or arguments.
    Conflict,
}

/// `sha256[..16]` of the canonical (sorted-key) JSON of `args`.
pub fn args_hash(args: &serde_json::Value) -> String {
    let mut s = String::new();
    canonical(args, &mut s);
    sha16(s.as_bytes())
}

fn canonical(v: &serde_json::Value, out: &mut String) {
    match v {
        serde_json::Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort_unstable();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                canonical(&m[k], out);
            }
            out.push('}');
        }
        serde_json::Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(x, out);
            }
            out.push(']');
        }
        _ => out.push_str(&v.to_string()),
    }
}

/// What one `show` produced: the record plus the numbers its receipt needs.
#[derive(Clone, Debug)]
pub struct Shown {
    /// The stored record.
    pub artifact: Artifact,
    /// Receipt extras (lines, table dims, picture dims, warnings).
    pub receipt: Receipt,
}

/// Blob directory + index + the runtime that publishes [`ArtifactShown`].
pub struct State {
    /// `<data_dir>/artifacts/`, or `<scratch>/artifacts/` for a private tree.
    pub dir: PathBuf,
    pool: SqlitePool,
    pub(crate) rt: Runtime,
    /// Extra font directories for PDF compiles (`artifact.fonts`).
    pub fonts: Vec<PathBuf>,
    /// Writers (`show`, `commit`) hold it shared from first blob write to row
    /// insert; [`State::sweep`] and [`State::close`] hold it exclusively, so
    /// neither collects a blob whose row is about to exist.
    gate: tokio::sync::RwLock<()>,
    /// Set by [`State::close`] before it waits on the gate: a writer that
    /// gets the gate afterwards writes nothing (51 §4.4).
    closing: AtomicBool,
    /// Name of this opener's file in [`OWNERS`]; stamped on the invocations
    /// it claims.
    owner: String,
    /// The OS lock on that file, held for the process lifetime: released by
    /// the kernel when the process dies, so liveness is never guessed from a
    /// pid. `None` for a private tree, whose rows die with the process anyway —
    /// which is also why only a store holding one binds documents (59 §7.2).
    owner_lock: Option<std::fs::File>,
    /// Derived search index (design doc 49 §3.2); invalidated by
    /// [`State::show`], [`State::commit`], [`State::edit_version`] and
    /// [`State::delete_session`], the only writers.
    search: Arc<search::Cache>,
}

/// Directory beside [`DB`]: one empty file per live opener of the index,
/// held under an exclusive OS lock ([`std::fs::File::try_lock`]).
/// `app_invocations.owner` names it; [`State::open`] recovers a `running`
/// row as `unknown` only when its owner's lock is free (46 §6.4), so a second
/// harness on one data dir never voids the first one's in-flight calls.
const OWNERS: &str = "artifacts.owners";

/// Create and lock this opener's owner file. Locked under a dot-name first
/// and renamed in, so no scan ever sees it unlocked under its real name.
fn lock_owner(owners: &Path) -> anyhow::Result<(String, std::fs::File)> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let owner = format!(
        "{}-{nanos:x}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let tmp = owners.join(format!(".{owner}"));
    let file =
        std::fs::File::create_new(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    file.try_lock()
        .with_context(|| format!("lock {}", tmp.display()))?;
    let path = owners.join(&owner);
    std::fs::rename(&tmp, &path).with_context(|| format!("rename {}", path.display()))?;
    Ok((owner, file))
}

/// Take a dead owner's lock: `Some(file)` holding it, `None` when the file is
/// gone (created before its owner's first claim and removed only once its
/// lock was taken, so missing is dead too), `Err(None)` when its owner is alive.
fn lock_dead(path: &Path) -> anyhow::Result<Result<Option<std::fs::File>, ()>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Ok(None)),
        Err(e) => return Err(e).with_context(|| format!("open {}", path.display())),
    };
    match file.try_lock() {
        Ok(()) => Ok(Ok(Some(file))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(Err(())),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("probe {}", path.display()))
        }
    }
}

/// A row still `running` whose owner no longer holds its lock never
/// completed: that harness died mid-dispatch. Its outcome is unknowable,
/// never retried (46 §6.4). Only owners proven dead are recovered, one at a
/// time with their lock held through the update, so an opener that claims
/// between this scan and the update is never mistaken for one; rows of live
/// owners (another harness on this data dir) are theirs to finish. Legacy
/// rows without an owner are recovered. Files of dead openers are removed.
async fn recover_abandoned(pool: &SqlitePool, owners: &Path) -> anyhow::Result<()> {
    let names: Vec<(Option<String>,)> =
        sqlx::query_as("SELECT DISTINCT owner FROM app_invocations WHERE status = 'running'")
            .fetch_all(pool)
            .await
            .context("list running app invocations")?;
    for (name,) in names {
        let _held = match &name {
            None => None,
            Some(name) => match lock_dead(&owners.join(name))? {
                Ok(held) => held,
                Err(()) => continue,
            },
        };
        sqlx::query(
            "UPDATE app_invocations SET status = 'unknown' \
             WHERE status = 'running' AND owner IS ?",
        )
        .bind(&name)
        .execute(pool)
        .await
        .context("recover abandoned app invocations")?;
        if let Some(name) = &name {
            let _ = std::fs::remove_file(owners.join(name));
        }
    }
    // Dead openers that left nothing running. Dot-names are being created:
    // locked, not yet renamed in.
    for entry in std::fs::read_dir(owners)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if let Ok(Some(_dead)) = lock_dead(&entry.path())? {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

const COLS: &str = "call_id, id, session, name, title, kind, mime, bytes, version, \
                    source, preview, pages, origin, created_at, media_meta, source_doc, notebook, project_snapshot";

/// Optional keyset pagination window for [`State::list_page`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListPage {
    /// Maximum number of rows to return; `None` = all rows.
    pub limit: Option<u32>,
    /// Return only rows strictly newer than this `(created_at, rowid)` cursor.
    pub after: Option<Cursor>,
    /// Return only rows strictly older than this `(created_at, rowid)` cursor.
    pub before: Option<Cursor>,
}

#[derive(sqlx::FromRow)]
struct ArtifactDbRow {
    rowid: i64,
    call_id: String,
    id: String,
    session: String,
    name: String,
    title: String,
    kind: String,
    mime: String,
    bytes: i64,
    version: i64,
    source: Option<String>,
    preview: Option<String>,
    pages: Option<i64>,
    origin: Option<String>,
    created_at: i64,
    media_meta: Option<String>,
    source_doc: Option<String>,
    notebook: Option<String>,
    project_snapshot: Option<String>,
}

/// Optional provenance passed when creating an artifact (`source_doc` for exports,
/// `notebook` for notebook overview runs).
#[derive(Clone, Debug, Default)]
pub(crate) struct Provenance {
    pub source_doc: Option<String>,
    pub notebook: Option<String>,
}

const INV_COLS: &str = "request_id, session, record_call_id, statement_id, action_id, tool, \
                        args_hash, status, result, started_at, finished_at";

type InvRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    String,
    Option<String>,
    i64,
    Option<i64>,
);

/// `Err` when the row is corrupt, so a status lookup never mistakes an
/// unreadable outcome for a missing one.
fn invocation_from_row(r: InvRow) -> Result<Invocation, String> {
    let (
        request_id,
        session,
        record_call_id,
        statement_id,
        action_id,
        tool,
        args_hash,
        status,
        result,
        started_at,
        finished_at,
    ) = r;
    Ok(Invocation {
        session: session
            .parse()
            .map_err(|e| format!("{request_id}: app_invocations.session {session:?}: {e}"))?,
        status: InvocationStatus::parse(&status)
            .ok_or_else(|| format!("{request_id}: app_invocations.status {status:?}"))?,
        result: result
            .map(|r| serde_json::from_str(&r))
            .transpose()
            .map_err(|e| format!("{request_id}: app_invocations.result: {e}"))?,
        request_id,
        record_call_id,
        statement_id,
        action_id,
        tool,
        args_hash,
        started_at,
        finished_at,
    })
}

pub(crate) fn sha16(bytes: &[u8]) -> String {
    let mut hex = platform::sha256::hex(bytes);
    hex.truncate(16);
    hex
}

fn blob_name(id: &str, name: &str) -> String {
    match kind::ext(name) {
        Some(e) => format!("{id}.{e}"),
        None => id.to_owned(),
    }
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

async fn read_model_preview_sidecar(origin: &Path) -> Option<Vec<u8>> {
    let candidates = [
        append_suffix(origin, ".preview.png"),
        origin.with_extension("preview.png"),
    ];
    for candidate in candidates {
        let Ok(meta) = tokio::fs::metadata(&candidate).await else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_PNG_BYTES {
            continue;
        }
        if let Ok(bytes) = tokio::fs::read(&candidate).await
            && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        {
            return Some(bytes);
        }
    }
    None
}

/// Largest source file [`foreign_preview`] decodes.
const FOREIGN_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Long edge of a decoded raster's preview.
const FOREIGN_PREVIEW_EDGE: u32 = 4096;

/// The PNG preview of a picture no web view draws (`kind` from [`tools::images::decodable`]: HEIC/RAW, JPEG XL,
/// AVIF, PSD, textures, TIFF, BMP, EXR, ...; `None` for an svgz) and its source size: decoded under the codecs'
/// limits (HDR tone-mapped, first frame), scaled to [`FOREIGN_PREVIEW_EDGE`] and halved until within
/// [`MAX_PNG_BYTES`]; an svgz is gunzipped and rasterised. Blocking.
fn foreign_preview(
    path: &Path,
    kind: Option<tools::images::Decodable>,
) -> Result<(Vec<u8>, (u32, u32)), String> {
    use imagecodecs::image::GenericImageView as _;
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > FOREIGN_MAX_BYTES {
        return Err(format!(
            "{len} bytes is over the {} MB preview limit",
            FOREIGN_MAX_BYTES >> 20
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let Some(kind) = kind else {
        let svg = imagecodecs::gunzip_svg(&bytes)?;
        let r = svg::rasterize(&svg).map_err(|e| format!("{e:#}"))?;
        return Ok((r.png, (r.width, r.height)));
    };
    let (mut img, dims) = tools::images::decode_image(&bytes, kind, Some(FOREIGN_PREVIEW_EDGE))
        .map_err(|e| format!("{e:#}"))?;
    let edge = FOREIGN_PREVIEW_EDGE;
    if img.width().max(img.height()) > edge {
        img = img.resize(
            edge,
            edge,
            imagecodecs::image::imageops::FilterType::Triangle,
        );
    }
    loop {
        let png = imagecodecs::to_png(&img)?;
        if png.len() as u64 <= MAX_PNG_BYTES || img.width().min(img.height()) <= 64 {
            return Ok((png, dims));
        }
        let (w, h) = img.dimensions();
        img = img.resize(
            w / 2,
            h / 2,
            imagecodecs::image::imageops::FilterType::Triangle,
        );
    }
}

async fn read_model_source_sidecar(origin: &Path) -> Option<Vec<u8>> {
    let candidates = [
        append_suffix(origin, ".source.forma"),
        origin.with_extension("source.forma"),
        origin.with_extension("forma"),
    ];
    for candidate in candidates {
        let Ok(meta) = tokio::fs::metadata(&candidate).await else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_BYTES {
            continue;
        }
        if let Ok(bytes) = tokio::fs::read(&candidate).await {
            return Some(bytes);
        }
    }
    None
}

/// Payload of a resolved `show` input: non-media kinds stay in memory (capped by [`MAX_BYTES`]),
/// whereas media files (`video`, `audio`, `image`) stream directly from disk with incremental
/// SHA-256 hashing and no size cap.
enum InputBody {
    InMemory(Vec<u8>),
    StreamFile {
        src: PathBuf,
        len: u64,
        /// First ≤ 64 KiB for magic-byte sniffing and image MIME detection.
        head: Vec<u8>,
    },
}

impl InputBody {
    fn len_bytes(&self) -> u64 {
        match self {
            Self::InMemory(b) => b.len() as u64,
            Self::StreamFile { len, .. } => *len,
        }
    }

    fn sniff_bytes(&self) -> &[u8] {
        match self {
            Self::InMemory(b) => b,
            Self::StreamFile { head, .. } => head,
        }
    }
}

/// Read at most `limit` leading bytes from `path` for header/magic sniffing.
async fn read_head(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = Vec::with_capacity(limit.min(65_536));
    file.take(limit as u64)
        .read_to_end(&mut buf)
        .await
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(buf)
}

/// One `show` after its arguments are resolved and its draft saved (150 §D1).
struct Input {
    name: String,
    /// What is shown: in-memory bytes for non-media kinds, or a stream handle for media kinds.
    body: InputBody,
    /// The text, when bytes came from `content`, `edits` or a `.md`/`.typ` file under a `.pdf` name.
    content: Option<String>,
    /// The `path` argument.
    origin: Option<PathBuf>,
    /// The draft this call wrote (content / edits).
    draft: Option<PathBuf>,
    /// PDF source language.
    source: Source,
    title: Option<String>,
    height: Option<u32>,
    /// Run the page check (150 §D4).
    check: bool,
    /// `show{edits}`: how many.
    edits: Option<usize>,
    /// `show{edits}` started from a published HTML blob.
    base_inlined: bool,
    /// Additional paths from `show{paths: [...]}` after the primary item.
    extra_paths: Vec<PathBuf>,
    /// Companion image path from `show{path, compare_to}`.
    compare_to: Option<PathBuf>,
    /// Gallery group id for images shown together.
    group: Option<String>,
}

/// A failure inside [`State::publish`]; `refused` = the page check said no (150 §D4).
struct ShowError {
    msg: String,
    refused: bool,
}

impl ShowError {
    fn refused(msg: String) -> Self {
        Self { msg, refused: true }
    }
}

impl From<String> for ShowError {
    fn from(msg: String) -> Self {
        Self {
            msg,
            refused: false,
        }
    }
}

fn src_ext(source: Source) -> &'static str {
    match source {
        Source::Typst => "typ",
        Source::Markdown => "md",
    }
}

/// `name` as a draft file name, or `None` when it could not be a plain basename
/// on every platform (150 §D1): empty, over 200 bytes, a leading `.` (covers
/// `..`), a trailing `.` or space, a separator or any of `: < > " | ? *` (on
/// Windows `C:x` escapes the directory and `x:stream` is an NTFS stream),
/// control characters, or a reserved device stem (`CON`, `nul.html`, `Com1.txt`).
fn safe_draft_name(name: &str) -> Option<&str> {
    const DEVICES: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    let device = DEVICES.contains(&stem.as_str())
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    let ok = !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && !name.ends_with(['.', ' '])
        && !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        && !name.chars().any(|c| c.is_control())
        && !device;
    ok.then_some(name)
}

/// The draft file for `name`: the name itself when safe and it has an extension,
/// else `draft-<sha8>.<ext|txt>`; a `.pdf` name gets `.md`/`.typ` appended.
fn draft_file(name: Option<&str>, source: Source, content: &[u8]) -> String {
    let safe = name
        .and_then(safe_draft_name)
        .filter(|n| kind::ext(n).is_some());
    let mut file = match safe {
        Some(n) => n.to_owned(),
        None => {
            let ext = name
                .and_then(kind::ext)
                .filter(|e| !e.is_empty() && e.bytes().all(|b| b.is_ascii_alphanumeric()))
                .unwrap_or_else(|| "txt".to_owned());
            format!("draft-{}.{ext}", &sha16(content)[..8])
        }
    };
    if name.is_some_and(|n| kind::of(n) == Kind::Pdf) {
        file.push('.');
        file.push_str(src_ext(source));
    }
    file
}

/// 150 §D5: exact replacements in order, each seeing the previous result;
/// all or nothing. `old` must occur exactly once unless `all`.
fn apply_edits(mut text: String, edits: &[crate::tools::ShowEdit]) -> Result<String, String> {
    let n = edits.len();
    for (i, e) in edits.iter().enumerate() {
        let label = format!("edit {} of {n}", i + 1);
        if e.old.is_empty() {
            return Err(format!("{label}: old is empty"));
        }
        let found = text.matches(&*e.old).count();
        match (found, e.all.unwrap_or(false)) {
            (0, _) => return Err(format!("{label}: old not found")),
            (1, _) | (_, true) => text = text.replace(&*e.old, &e.new),
            (k, false) => {
                return Err(format!(
                    "{label}: old found {k} times — add context or pass all: true"
                ));
            }
        }
    }
    Ok(text)
}

/// Document title for a markdown body: the front matter `title:` when there is
/// one (the same key the PDF template prints), else the first `#` heading.
fn doc_title(text: &str) -> Option<String> {
    front_matter_title(text).or_else(|| first_heading(text))
}

fn front_matter_title(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    lines
        .take_while(|l| l.trim_end() != "---")
        .find_map(|l| l.strip_prefix("title:"))
        .map(|t| t.trim().trim_matches(['"', '\'']).to_owned())
        .filter(|t| !t.is_empty())
}

fn first_heading(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let l = l.trim_start();
        let rest = l.trim_start_matches('#');
        let hashes = l.len() - rest.len();
        ((1..=6).contains(&hashes) && rest.starts_with(' '))
            .then(|| rest.trim())
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
    })
}

fn count_lines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

fn row_to_record(dir: &Path, r: ArtifactDbRow) -> anyhow::Result<search::ArtifactRecord> {
    let media = r
        .media_meta
        .as_deref()
        .and_then(|s| serde_json::from_str::<MediaMeta>(s).ok());
    let artifact = Artifact {
        path: dir.join(blob_name(&r.id, &r.name)),
        id: r.id,
        session: r
            .session
            .parse()
            .with_context(|| format!("artifacts.session {:?}", r.session))?,
        call_id: r.call_id,
        kind: Kind::parse(&r.kind).with_context(|| format!("artifacts.kind {:?}", r.kind))?,
        name: r.name,
        title: r.title,
        mime: r.mime,
        bytes: u64::try_from(r.bytes).unwrap_or_default(),
        version: u32::try_from(r.version).unwrap_or_default(),
        source: r.source.map(|s| dir.join(s)),
        preview: r.preview.map(|p| dir.join(p)),
        pages: r.pages.and_then(|p| u32::try_from(p).ok()),
        origin: r.origin.map(PathBuf::from),
        media,
        created_at: r.created_at,
        rowid: Some(r.rowid),
        project: r.project_snapshot.clone(),
    };
    Ok(search::ArtifactRecord {
        artifact,
        source_doc: r.source_doc,
        notebook: r.notebook,
        project_snapshot: r.project_snapshot,
    })
}

/// Resolve `(source_doc, notebook, project_snapshot)` at artifact creation time.
async fn capture_provenance(
    session: SessionId,
    mut prov: Provenance,
) -> (Option<String>, Option<String>, Option<String>) {
    let mut session_project: Option<String> = None;
    let mut session_notebook: Option<String> = None;
    if session != crate::EXPORT_SESSION {
        if let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            && let Ok(store) = agents.ask(agent::DurableStore).await
            && let Ok(Some(summary)) = store.session(session).await
        {
            session_project = summary.project;
            session_notebook = summary.notebook;
        } else {
            session_project = tools::project_gate::session_project(session).await;
        }
    }
    let source_doc = prov
        .source_doc
        .take()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let notebook = prov
        .notebook
        .take()
        .or(session_notebook)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let mut project_snapshot = session_project
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    if project_snapshot.is_none()
        && let Some(ref doc_id) = source_doc
        && let Some(docs) = document::Handle::lookup()
        && let Ok(list) = docs
            .actor()
            .ask(document::ListDocs {
                kind: None,
                limit: Some(10_000),
            })
            .await
        && let Some(found) = list.into_iter().find(|d| d.id.as_str() == doc_id.as_str())
    {
        project_snapshot = found
            .project
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
    }

    if project_snapshot.is_none()
        && let Some(ref nb_id) = notebook
        && let Some(docs) = document::Handle::lookup()
        && let Ok(list) = docs
            .actor()
            .ask(document::NotebookList { archived: true })
            .await
        && let Some(found) = list
            .into_iter()
            .find(|nb| nb.doc.id.as_str() == nb_id.as_str())
    {
        project_snapshot = found
            .project
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
    }

    (source_doc, notebook, project_snapshot)
}

async fn hydrate_records(records: Vec<search::ArtifactRecord>) -> Vec<Artifact> {
    if records.is_empty() {
        return Vec::new();
    }
    let need_docs = records.iter().any(|r| r.source_doc.is_some());
    let need_notebooks = records.iter().any(|r| r.notebook.is_some());
    let lookup = search::ProjectLookup::fetch_live(
        records.iter().map(|r| r.artifact.session),
        need_docs,
        need_notebooks,
    )
    .await;
    records
        .into_iter()
        .map(|mut r| {
            r.artifact.project = lookup.resolve(
                r.artifact.session,
                r.source_doc.as_deref(),
                r.notebook.as_deref(),
                r.project_snapshot.as_deref(),
            );
            r.artifact
        })
        .collect()
}

/// `None` → every row; `Some(&[])` → none. Newest first (`created_at DESC, rowid DESC`),
/// optionally bounded by `page` (`before`, `after`, `limit`).
async fn select_records(
    pool: &SqlitePool,
    dir: &Path,
    sessions: Option<&[SessionId]>,
    page: ListPage,
) -> anyhow::Result<Vec<search::ArtifactRecord>> {
    if sessions.is_some_and(<[_]>::is_empty) || page.limit == Some(0) {
        return Ok(Vec::new());
    }
    // Only `COLS` (a const), fixed SQL fragments, and a `?` list sized to `sessions` are
    // interpolated; every value is bound.
    let mut clauses = Vec::new();
    if let Some(s) = sessions {
        clauses.push(format!("session IN ({})", vec!["?"; s.len()].join(",")));
    }
    if page.before.is_some() {
        clauses.push("(created_at, rowid) < (?, ?)".to_owned());
    }
    if page.after.is_some() {
        clauses.push("(created_at, rowid) > (?, ?)".to_owned());
    }
    let where_ = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let limit_clause = if page.limit.is_some() { " LIMIT ?" } else { "" };
    let sql = format!(
        "SELECT rowid, {COLS} FROM artifacts {where_} ORDER BY created_at DESC, rowid DESC{limit_clause}"
    );
    let mut q = sqlx::query_as::<_, ArtifactDbRow>(sqlx::AssertSqlSafe(sql));
    for s in sessions.unwrap_or_default() {
        q = q.bind(s.to_string());
    }
    if let Some(before) = page.before {
        q = q.bind(before.created_at).bind(before.rowid);
    }
    if let Some(after) = page.after {
        q = q.bind(after.created_at).bind(after.rowid);
    }
    if let Some(limit) = page.limit {
        q = q.bind(i64::from(limit));
    }
    q.fetch_all(pool)
        .await?
        .into_iter()
        .map(|r| row_to_record(dir, r))
        .collect()
}

/// `None` → every row; `Some(&[])` → none. Newest first, with live resolved `project`
/// hydrated only for the returned page.
async fn select(
    pool: &SqlitePool,
    dir: &Path,
    sessions: Option<&[SessionId]>,
    page: ListPage,
) -> anyhow::Result<Vec<Artifact>> {
    let records = select_records(pool, dir, sessions, page).await?;
    Ok(hydrate_records(records).await)
}

impl State {
    /// Create `<data_dir>/artifacts/`, take this opener's [`OWNERS`] lock,
    /// open `<data_dir>/artifacts.sqlite`, run migrations, recover the
    /// invocations of dead openers.
    pub async fn open(data_dir: &Path, rt: Runtime, fonts: Vec<PathBuf>) -> anyhow::Result<Self> {
        let dir = data_dir.join(DIR);
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let owners = data_dir.join(OWNERS);
        std::fs::create_dir_all(&owners).with_context(|| format!("create {}", owners.display()))?;
        let (owner, owner_lock) = lock_owner(&owners)?;
        let db = data_dir.join(DB);
        let opts = SqliteConnectOptions::new()
            .filename(&db)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", db.display()))?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("run migrations")?;
        recover_abandoned(&pool, &owners).await?;
        Ok(Self {
            dir,
            pool,
            rt,
            fonts,
            gate: tokio::sync::RwLock::new(()),
            closing: AtomicBool::new(false),
            owner,
            owner_lock: Some(owner_lock),
            search: Arc::default(),
        })
    }

    /// A private tree's store (51 §4.5): the same schema in a single-connection
    /// `:memory:` database (every SQLite memory connection is its own database),
    /// no journal, `temp_store=MEMORY`, blobs under `<root>/artifacts/` created
    /// mode 0700. No owner lock and no recovery: nothing outlives the process.
    pub async fn open_private(
        root: &Path,
        rt: Runtime,
        fonts: Vec<PathBuf>,
    ) -> anyhow::Result<Self> {
        let dir = root.join(DIR);
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&dir)
            .with_context(|| format!("create {}", dir.display()))?;
        let opts = SqliteConnectOptions::new()
            .in_memory(true)
            .journal_mode(SqliteJournalMode::Memory)
            .pragma("temp_store", "MEMORY");
        // One `:memory:` connection is the whole database: sqlx's default
        // idle/lifetime reaper would replace it with an empty, unmigrated one.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .context("open in-memory artifact index")?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("run migrations")?;
        Ok(Self {
            dir,
            pool,
            rt,
            fonts,
            gate: tokio::sync::RwLock::new(()),
            closing: AtomicBool::new(false),
            owner: "private".to_owned(),
            owner_lock: None,
            search: Arc::default(),
        })
    }

    /// SQLite pool backing this store (used by `webarchive::store` and `replica::attach`).
    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// True for the durable engine store, false for an ephemeral private-tree store.
    pub(crate) fn is_durable(&self) -> bool {
        self.owner_lock.is_some()
    }

    /// Name of this store opener (fallback engine label).
    pub(crate) fn owner_name(&self) -> &str {
        &self.owner
    }

    /// Write an auxiliary content-addressed blob under `self.dir` while holding `self.gate`.
    pub(crate) async fn put_blob_bytes(&self, filename: &str, bytes: &[u8]) -> anyhow::Result<()> {
        let _writing = self.gate.read().await;
        self.admit().map_err(|e| anyhow::anyhow!(e))?;
        self.put_blob(filename, bytes).await?;
        Ok(())
    }

    /// Commit (or update an in-flight `pending`) `Kind::WebArchive` manifest record and publish
    /// [`ArtifactShown`] (design doc 252 §6.1, §9.5).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn commit_webarchive_record(
        &self,
        session: SessionId,
        call_id: String,
        name: String,
        title: String,
        manifest_bytes: Vec<u8>,
        thumb_blob: Option<String>,
        project_override: Option<String>,
    ) -> Result<Artifact, CommitError> {
        let id = sha16(&manifest_bytes);
        let blob = format!("{id}.json");
        let (source_doc, notebook, project_snapshot) =
            capture_provenance(session, Provenance::default()).await;
        let project = project_override.or(project_snapshot);
        let preview_path = thumb_blob.as_deref().map(|t| self.dir.join(t));

        let mut artifact = Artifact {
            mime: kind::mime(Kind::WebArchive, &name),
            path: self.dir.join(&blob),
            source: None,
            preview: preview_path,
            id,
            session,
            call_id,
            name,
            title,
            kind: Kind::WebArchive,
            bytes: manifest_bytes.len() as u64,
            version: 0,
            pages: None,
            origin: None,
            media: None,
            created_at: chrono::Utc::now().timestamp(),
            rowid: None,
            project: project.clone(),
        };

        let _writing = self.gate.read().await;
        self.admit()
            .map_err(|e| CommitError::Other(format!("{}: {e}", artifact.name)))?;
        self.put_blob(&blob, &manifest_bytes)
            .await
            .map_err(|e| CommitError::Other(format!("{}: {e:#}", artifact.name)))?;

        let session_str = artifact.session.to_string();
        let inserted = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(format!(
            "INSERT INTO artifacts ({COLS}) VALUES (?,?,?,?,?,?,?,?,\
             (SELECT COUNT(*) + 1 FROM artifacts WHERE session = ? AND name = ?),\
             NULL,?,NULL,NULL,?,NULL,?,?,?) \
             ON CONFLICT(call_id) DO UPDATE SET \
               id = excluded.id, title = excluded.title, bytes = excluded.bytes, \
               preview = excluded.preview, created_at = excluded.created_at \
             RETURNING version, rowid"
        )))
        .bind(&artifact.call_id)
        .bind(&artifact.id)
        .bind(&session_str)
        .bind(&artifact.name)
        .bind(&artifact.title)
        .bind(artifact.kind.as_str())
        .bind(&artifact.mime)
        .bind(i64::try_from(artifact.bytes).unwrap_or(i64::MAX))
        .bind(&session_str)
        .bind(&artifact.name)
        .bind(&thumb_blob)
        .bind(artifact.created_at)
        .bind(&source_doc)
        .bind(&notebook)
        .bind(&project)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CommitError::Other(format!("{}: index: {e}", artifact.name)))?;

        artifact.version = u32::try_from(inserted.0).unwrap_or_default();
        artifact.rowid = Some(inserted.1);
        self.search.invalidate();
        drop(_writing);

        self.rt
            .publish(ArtifactShown {
                session: artifact.session,
                call_id: artifact.call_id.clone(),
                artifact: artifact.clone(),
            })
            .await;
        Ok(artifact)
    }

    /// Close barrier of a private tree (51 §4.4): refuse every writer from
    /// now on, wait for the admitted ones, drop the database, remove the
    /// blobs. Idempotent; a missing blob directory is already clean.
    pub async fn close(&self) -> anyhow::Result<()> {
        self.closing.store(true, Ordering::Release);
        let _exclusive = self.gate.write().await;
        self.pool.close().await;
        match tokio::fs::remove_dir_all(&self.dir).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("remove {}", self.dir.display())),
        }
    }

    /// `Err` once [`State::close`] began: checked under the shared gate, so a
    /// writer either finishes before the close or writes nothing.
    fn admit(&self) -> Result<(), String> {
        if self.closing.load(Ordering::Acquire) {
            return Err("session is closing".into());
        }
        Ok(())
    }

    /// Write `<dir>/<file>` unless it already exists (same hash = same bytes).
    /// The temp name is unique per call: two writers of one blob (same bytes
    /// in two sessions) each rename their own file; the second rename is an
    /// atomic replace with identical content.
    async fn put_blob(&self, file: &str, bytes: &[u8]) -> anyhow::Result<PathBuf> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = self.dir.join(file);
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Ok(path);
        }
        let part = self.dir.join(format!(
            "{file}.{}.{}.part",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        tokio::fs::write(&part, bytes)
            .await
            .with_context(|| format!("write {}", part.display()))?;
        if let Err(e) = tokio::fs::rename(&part, &path).await {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e).with_context(|| format!("rename {}", path.display()));
        }
        Ok(path)
    }

    /// Stream-copy `src` into `<dir>/<sha16>.<ext>` while computing its incremental SHA-256 hash
    /// in 64 KiB chunks. Never allocates a whole-file `Vec<u8>`. Returns `(id, blob_path, bytes)`.
    async fn stream_put_blob_from_path(
        &self,
        src: &Path,
        name: &str,
    ) -> anyhow::Result<(String, PathBuf, u64)> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let part = self.dir.join(format!(
            "stream.{}.{}.part",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let copied = async {
            let mut reader = tokio::fs::File::open(src)
                .await
                .with_context(|| format!("open {}", src.display()))?;
            let mut writer = tokio::fs::File::create(&part)
                .await
                .with_context(|| format!("create {}", part.display()))?;
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let n = reader
                    .read(&mut buf)
                    .await
                    .with_context(|| format!("read {}", src.display()))?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                writer
                    .write_all(&buf[..n])
                    .await
                    .with_context(|| format!("write {}", part.display()))?;
                total = total.saturating_add(n as u64);
            }
            writer
                .flush()
                .await
                .with_context(|| format!("flush {}", part.display()))?;
            let mut id = hex::encode(hasher.finalize());
            id.truncate(16);
            Ok::<_, anyhow::Error>((id, total))
        }
        .await;
        let (id, total) = match copied {
            Ok(v) => v,
            Err(e) => {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(e);
            }
        };
        let dest = self.dir.join(blob_name(&id, name));
        if tokio::fs::try_exists(&dest).await.unwrap_or(false) {
            let _ = tokio::fs::remove_file(&part).await;
            return Ok((id, dest, total));
        }
        if let Err(e) = tokio::fs::rename(&part, &dest).await {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e).with_context(|| format!("rename {}", dest.display()));
        }
        Ok((id, dest, total))
    }

    /// Stream-copy a sidecar file (gallery image, compare image, poster, caption) into
    /// `<dir>/<file>` in 64 KiB chunks without loading the file into memory.
    async fn stream_copy_sidecar(&self, src: &Path, file: &str) -> anyhow::Result<(PathBuf, u64)> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dest = self.dir.join(file);
        if tokio::fs::try_exists(&dest).await.unwrap_or(false) {
            let len = tokio::fs::metadata(&dest)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            return Ok((dest, len));
        }
        let part = self.dir.join(format!(
            "{file}.{}.{}.part",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let copied = async {
            let mut reader = tokio::fs::File::open(src)
                .await
                .with_context(|| format!("open {}", src.display()))?;
            let mut writer = tokio::fs::File::create(&part)
                .await
                .with_context(|| format!("create {}", part.display()))?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let n = reader
                    .read(&mut buf)
                    .await
                    .with_context(|| format!("read {}", src.display()))?;
                if n == 0 {
                    break;
                }
                writer
                    .write_all(&buf[..n])
                    .await
                    .with_context(|| format!("write {}", part.display()))?;
                total = total.saturating_add(n as u64);
            }
            writer
                .flush()
                .await
                .with_context(|| format!("flush {}", part.display()))?;
            Ok::<_, anyhow::Error>(total)
        }
        .await;
        let total = match copied {
            Ok(v) => v,
            Err(e) => {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(e);
            }
        };
        if let Err(e) = tokio::fs::rename(&part, &dest).await {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e).with_context(|| format!("rename {}", dest.display()));
        }
        Ok((dest, total))
    }

    /// 35 §3.3 `Show`: validate → kind → compile/rasterise → blob → version →
    /// insert → publish. `Err` is what the model reads.
    pub async fn show(
        &self,
        session: SessionId,
        call_id: String,
        args: ShowArgs,
    ) -> Result<Shown, String> {
        self.show_as(session, call_id, args, true).await
    }

    /// [`Self::show`] with `bind` = whether a markdown record becomes a document (59 §7.2);
    /// exports (72) are copies of a document and must not.
    ///
    /// 150 §D1: text sent as `content` or made by `edits` is saved as a draft
    /// under `drafts/<session>/` before anything can fail, and every later
    /// failure ends with the line that says how to fix that file instead of
    /// resending it.
    pub(crate) async fn show_as(
        &self,
        session: SessionId,
        call_id: String,
        args: ShowArgs,
        bind: bool,
    ) -> Result<Shown, String> {
        let prov = Provenance {
            source_doc: None,
            notebook: args.notebook.clone(),
        };
        self.show_with_provenance(session, call_id, args, bind, prov)
            .await
    }

    pub(crate) async fn show_with_provenance(
        &self,
        session: SessionId,
        call_id: String,
        args: ShowArgs,
        bind: bool,
        prov: Provenance,
    ) -> Result<Shown, String> {
        let input = self.resolve(session, args).await?;
        let fix = input.draft.as_ref().map(|d| {
            let publish = match kind::of(&input.name) {
                Kind::Pdf => format!(
                    "show{{path: \"{}\", name: \"{}\"}}",
                    d.display(),
                    input.name
                ),
                _ => format!("show{{path: \"{}\"}}", d.display()),
            };
            format!(
                "saved at {} — fix it with show{{name: \"{}\", edits: [{{old, new}}]}}, or \
                 edit() that file and {publish}; do not resend the {}",
                d.display(),
                input.name,
                if kind::of(&input.name) == Kind::Html {
                    "page"
                } else {
                    "content"
                }
            )
        });
        match self.publish(session, call_id, input, bind, prov).await {
            Ok(shown) => Ok(shown),
            Err(ShowError { mut msg, refused }) => {
                if let Some(f) = &fix {
                    msg.push('\n');
                    msg.push_str(f);
                }
                if refused {
                    msg.push_str(if fix.is_some() {
                        ", or pass check: false to publish anyway"
                    } else {
                        " — pass check: false to publish anyway"
                    });
                }
                Err(msg)
            }
        }
    }

    /// `<dir>/drafts/<session>/` (150 §D1): the working copies of this session's text artifacts.
    pub fn drafts_dir(&self, session: SessionId) -> PathBuf {
        self.dir.join("drafts").join(session.to_string())
    }

    /// Save `text` as the draft for `name` (`None` or no extension → `draft-<sha8>.txt`; a
    /// `.pdf` name → `<name>.md|.typ` per `source`). Temp + rename: last writer wins.
    pub(crate) async fn save_draft(
        &self,
        session: SessionId,
        name: Option<&str>,
        source: Source,
        text: &str,
    ) -> Result<PathBuf, String> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let file = draft_file(name, source, text.as_bytes());
        let dir = self.drafts_dir(session);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("draft dir {}: {e}", dir.display()))?;
        let path = dir.join(&file);
        let part = dir.join(format!(
            ".{file}.{}.{}.part",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let written = async {
            tokio::fs::write(&part, text).await?;
            tokio::fs::rename(&part, &path).await
        }
        .await;
        if let Err(e) = written {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(format!("draft {}: {e}", path.display()));
        }
        Ok(path)
    }

    /// The text `show{name, edits}` starts from (150 §D5): the draft, else the
    /// latest version's blob (HTML: images already inlined) or PDF source.
    async fn edit_base(
        &self,
        session: SessionId,
        name: &str,
        source: Option<Source>,
    ) -> Result<(String, Source, bool), String> {
        if let Some(file) = safe_draft_name(name) {
            let dir = self.drafts_dir(session);
            let candidates: Vec<(String, Source)> = if kind::of(name) == Kind::Pdf {
                source
                    .map_or(vec![Source::Markdown, Source::Typst], |s| vec![s])
                    .into_iter()
                    .map(|s| (format!("{file}.{}", src_ext(s)), s))
                    .collect()
            } else {
                vec![(file.to_owned(), source.unwrap_or_default())]
            };
            for (f, s) in candidates {
                let p = dir.join(f);
                match tokio::fs::read_to_string(&p).await {
                    Ok(text) => return Ok((text, s, false)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("{name}: draft {}: {e}", p.display())),
                }
            }
        }
        let Some(latest) = self.latest(session, name).await? else {
            return Err(format!(
                "{name}: no draft or version of {name} in this session"
            ));
        };
        let (path, s) = match latest.kind {
            Kind::Html
            | Kind::Markdown
            | Kind::Text
            | Kind::Mermaid
            | Kind::Csv
            | Kind::Svg
            | Kind::Typst => (latest.path, Source::Markdown),
            Kind::Pdf => match latest.source {
                Some(src) => {
                    let s = match kind::ext(&src.to_string_lossy()).as_deref() {
                        Some("typ") => Source::Typst,
                        _ => Source::Markdown,
                    };
                    (src, s)
                }
                None => return Err(format!("{name}: edits apply to text artifacts only")),
            },
            _ => return Err(format!("{name}: edits apply to text artifacts only")),
        };
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|e| format!("{name}: {}: {e}", path.display()))?;
        let text = String::from_utf8(bytes).map_err(|_| format!("{name}: not UTF-8 text"))?;
        Ok((text, s, latest.kind == Kind::Html))
    }

    /// Turn the arguments into one [`Input`], saving the draft first (150 §D1).
    async fn resolve(&self, session: SessionId, args: ShowArgs) -> Result<Input, String> {
        let base = Input {
            name: String::new(),
            body: InputBody::InMemory(Vec::new()),
            content: None,
            origin: None,
            draft: None,
            source: args.source.unwrap_or_default(),
            title: args.title,
            height: args.height,
            check: args.check.unwrap_or(true),
            edits: None,
            base_inlined: false,
            extra_paths: Vec::new(),
            compare_to: None,
            group: args.group,
        };
        let too_big = |name: &str, len: usize| {
            format!(
                "{name}: {} exceeds {} (not saved as a draft)",
                platform::fmt::bytes(len as u64),
                platform::fmt::bytes(MAX_BYTES)
            )
        };
        let (path_arg, extra_paths, auto_group) = match (args.path, args.paths) {
            (Some(_), Some(_)) => return Err("pass either path or paths, not both".into()),
            (Some(p), None) => (Some(p), Vec::new(), None),
            (None, Some(mut ps)) => {
                if ps.is_empty() {
                    return Err("paths must not be empty".into());
                }
                if args.compare_to.is_some() {
                    return Err("compare_to cannot be combined with paths".into());
                }
                let first = ps.remove(0);
                let grp = (!ps.is_empty()).then(|| format!("gallery-{}", uuid::Uuid::now_v7()));
                (Some(first), ps, grp)
            }
            (None, None) => (None, Vec::new(), None),
        };
        if args.compare_to.is_some() && path_arg.is_none() {
            return Err("compare_to requires path".into());
        }
        match (path_arg, args.content, args.edits) {
            (Some(_), Some(_), _) | (Some(_), _, Some(_)) | (_, Some(_), Some(_)) => {
                Err("pass one of path, paths, content or edits".into())
            }
            (None, None, None) => {
                Err("pass path (an existing file), paths, content + name, or name + edits".into())
            }
            (None, Some(content), None) => {
                let name = args.name.filter(|n| kind::ext(n).is_some());
                if content.len() as u64 > MAX_BYTES {
                    return Err(too_big(name.as_deref().unwrap_or("content"), content.len()));
                }
                let draft = self
                    .save_draft(session, name.as_deref(), base.source, &content)
                    .await?;
                let Some(name) = name else {
                    return Err(format!(
                        "content requires name with an extension — saved at {d}; publish it \
                         with show{{path: \"{d}\", name: \"<name with extension>\"}}",
                        d = draft.display()
                    ));
                };
                Ok(Input {
                    name,
                    body: InputBody::InMemory(content.clone().into_bytes()),
                    content: Some(content),
                    draft: Some(draft),
                    ..base
                })
            }
            (None, None, Some(edits)) => {
                let name = args.name.ok_or("edits require name")?;
                if kind::ext(&name).is_none() {
                    return Err(format!("{name}: name needs an extension"));
                }
                let (text, source, base_inlined) =
                    self.edit_base(session, &name, args.source).await?;
                let content = apply_edits(text, &edits).map_err(|e| format!("{name}: {e}"))?;
                if content.len() as u64 > MAX_BYTES {
                    return Err(too_big(&name, content.len()));
                }
                let draft = self
                    .save_draft(session, Some(&name), source, &content)
                    .await?;
                Ok(Input {
                    name,
                    body: InputBody::InMemory(content.clone().into_bytes()),
                    content: Some(content),
                    draft: Some(draft),
                    source,
                    edits: Some(edits.len()),
                    base_inlined,
                    ..base
                })
            }
            (Some(path), None, None) => {
                let meta = tokio::fs::metadata(&path)
                    .await
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                if !meta.is_file() {
                    return Err(format!("{}: not a regular file", path.display()));
                }
                let name = args
                    .name
                    .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .ok_or_else(|| format!("{}: no file name", path.display()))?;
                let group = base.group.or(auto_group);
                let kind_hint = kind::of(&name);
                // Media kinds (video, audio, image) have NO size cap and stream directly from disk.
                if matches!(kind_hint, Kind::Video | Kind::Audio | Kind::Image) {
                    let head = read_head(&path, 65_536).await?;
                    return Ok(Input {
                        name,
                        body: InputBody::StreamFile {
                            src: path.clone(),
                            len: meta.len(),
                            head,
                        },
                        content: None,
                        origin: Some(path),
                        extra_paths,
                        compare_to: args.compare_to,
                        group,
                        ..base
                    });
                }
                let is_model = kind_hint == Kind::Model;
                let max_bytes = if is_model { MAX_MODEL_BYTES } else { MAX_BYTES };
                if meta.len() > max_bytes {
                    return Err(if is_model {
                        format!(
                            "{name}: reduce faces: {} > {}",
                            platform::fmt::bytes(meta.len()),
                            platform::fmt::bytes(MAX_MODEL_BYTES)
                        )
                    } else {
                        format!(
                            "{}: {} exceeds {}",
                            path.display(),
                            platform::fmt::bytes(meta.len()),
                            platform::fmt::bytes(MAX_BYTES)
                        )
                    });
                }
                let bytes = tokio::fs::read(&path)
                    .await
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                // 150 §D1b: a markdown/Typst file under a `.pdf` name is compiled like `content`.
                let pdf_source = match kind::ext(&path.to_string_lossy()).as_deref() {
                    Some("md" | "markdown") if kind::of(&name) == Kind::Pdf => {
                        Some(Source::Markdown)
                    }
                    Some("typ") if kind::of(&name) == Kind::Pdf => Some(Source::Typst),
                    _ => None,
                };
                let (content, source) = match pdf_source {
                    Some(s) => {
                        let text = String::from_utf8(bytes.clone())
                            .map_err(|_| format!("{}: not UTF-8 text", path.display()))?;
                        (Some(text), s)
                    }
                    None => (None, base.source),
                };
                Ok(Input {
                    name,
                    body: InputBody::InMemory(bytes),
                    content,
                    origin: Some(path),
                    source,
                    extra_paths,
                    compare_to: args.compare_to,
                    group,
                    ..base
                })
            }
        }
    }

    /// 150 §D4: render the inlined page hidden in the connected app. `Err` =
    /// the console logged errors (the refusal text); `Ok` = what the receipt says.
    async fn check_page(
        &self,
        session: SessionId,
        name: &str,
        html: &[u8],
    ) -> Result<Check, String> {
        use crate::preview::{self, Outcome};
        if !preview::feed_live() {
            return Ok(Check::Skipped("no renderer connected".into()));
        }
        let Ok(text) = std::str::from_utf8(html) else {
            return Ok(Check::Skipped("page is not UTF-8".into()));
        };
        if text.chars().count() > preview::MAX_HTML {
            return Ok(Check::Skipped(format!(
                "page over {} chars",
                preview::MAX_HTML
            )));
        }
        let outcome = preview::render(
            &self.rt,
            session,
            text.to_owned(),
            preview::DEFAULT_WIDTH,
            None,
        )
        .await;
        Ok(match outcome {
            Outcome::Done { loaded: false, .. } => {
                Check::Skipped("the page did not finish loading".into())
            }
            Outcome::Done {
                content_height,
                console,
                client,
                ..
            } => {
                let errors: Vec<&str> = console
                    .iter()
                    .filter(|l| l.level == preview::ConsoleLevel::Error)
                    .map(|l| l.text.as_str())
                    .collect();
                if !errors.is_empty() {
                    let mut msg = format!(
                        "{name}: not published — the page logged {} error(s):",
                        errors.len()
                    );
                    for e in errors.iter().take(3) {
                        msg.push_str("\n[error] ");
                        msg.extend(e.chars().take(300));
                    }
                    return Err(msg);
                }
                let warnings = console
                    .iter()
                    .filter(|l| l.level == preview::ConsoleLevel::Warning)
                    .count();
                // The web client reports 80 for a frame it could not measure.
                let measured =
                    !(client == preview::Client::Web && content_height == 80 && console.is_empty());
                Check::Ok {
                    client: client.as_str(),
                    height: measured.then_some(content_height),
                    warnings,
                }
            }
            Outcome::NoRenderer => Check::Skipped("no renderer connected".into()),
            Outcome::Failed(reason) => Check::Skipped(format!("client failed: {reason}")),
            Outcome::TimedOut => Check::Skipped("timed out after 15 s".into()),
            Outcome::Cancelled => Check::Skipped("cancelled".into()),
        })
    }

    /// Validate → kind → compile/rasterise/inline → page check → blob → version → insert → publish.
    async fn publish(
        &self,
        session: SessionId,
        call_id: String,
        input: Input,
        bind: bool,
        prov: Provenance,
    ) -> Result<Shown, ShowError> {
        let t0 = Instant::now();
        let Input {
            name,
            body,
            content,
            origin,
            draft,
            source,
            title,
            height,
            check,
            edits,
            base_inlined,
            extra_paths,
            compare_to,
            group,
        } = input;
        // 120 §9a: a compiled `.pdf` is sniffed by its compiler; everything else by its bytes/header.
        // An archive, PDF, or image whose name lies or omits an extension (`blob.bin`, `report.txt`
        // holding a PDF or zip) is promoted by content identification when showing a file from disk.
        let (kind, demoted) = match (kind::of(&name), &content) {
            (Kind::Pdf, Some(_)) => (Kind::Pdf, None),
            (Kind::File | Kind::Text, None) => {
                let sniffed = body.sniff_bytes();
                let id = filetype::identify_bytes(sniffed, Some(Path::new(&name)));
                if id.is_pdf() && sniffed.starts_with(b"%PDF-") {
                    (Kind::Pdf, None)
                } else if archive::by_content(&name, sniffed) || id.is_archive() {
                    (Kind::Archive, None)
                } else if id.is_image() && inline::raster_mime(sniffed).is_some() {
                    (Kind::Image, None)
                } else {
                    sniff::demote(kind::of(&name), sniffed, kind::ext(&name).as_deref())
                }
            }
            (Kind::File, _) if archive::by_content(&name, body.sniff_bytes()) => {
                (Kind::Archive, None)
            }
            (k, _) => sniff::demote(k, body.sniff_bytes(), kind::ext(&name).as_deref()),
        };
        let is_media = matches!(kind, Kind::Video | Kind::Audio | Kind::Image);
        if !is_media {
            let max_bytes = if kind == Kind::Model {
                MAX_MODEL_BYTES
            } else {
                MAX_BYTES
            };
            if body.len_bytes() > max_bytes {
                return Err(if kind == Kind::Model {
                    format!(
                        "{name}: reduce faces: {} > {}",
                        platform::fmt::bytes(body.len_bytes()),
                        platform::fmt::bytes(MAX_MODEL_BYTES)
                    )
                } else {
                    format!(
                        "{name}: {} exceeds {}",
                        platform::fmt::bytes(body.len_bytes()),
                        platform::fmt::bytes(MAX_BYTES)
                    )
                }
                .into());
            }
        }
        let text_kind = matches!(
            kind,
            Kind::Html
                | Kind::Markdown
                | Kind::Text
                | Kind::Mermaid
                | Kind::Csv
                | Kind::Svg
                | Kind::Typst
        ) || (kind == Kind::Pdf && content.is_some());
        // 150 §D1: a shown file refreshes the draft for its name once it is published,
        // unless the file shown is that draft.
        let refresh = match (&origin, text_kind, &body) {
            (Some(o), true, InputBody::InMemory(bytes))
                if *o
                    != self
                        .drafts_dir(session)
                        .join(draft_file(Some(&name), source, bytes)) =>
            {
                Some(match &content {
                    Some(c) => c.clone().into_bytes(),
                    None => bytes.clone(),
                })
            }
            _ => None,
        };
        let mut receipt = Receipt {
            demoted,
            height: height.map(|h| (h, h.clamp(80, 2000))),
            edits,
            base_inlined,
            file: text_kind
                .then(|| draft.clone().or_else(|| origin.clone()))
                .flatten(),
            ..Receipt::default()
        };
        let mut source_file = None;
        let mut pages = None;
        let mut preview_png = None;
        let mut heading_src: Option<&str> = None;
        let mut compiled = false;
        let mut listing = None;
        let _writing = self.gate.read().await;
        self.admit().map_err(|e| format!("{name}: {e}"))?;

        let (id, path, byte_len, sniff_head, markdown_bytes) = match body {
            InputBody::StreamFile { src, head, .. } => {
                let (id, path, total) = self
                    .stream_put_blob_from_path(&src, &name)
                    .await
                    .map_err(|e| format!("{name}: {e:#}"))?;
                (id, path, total, head, None)
            }
            InputBody::InMemory(bytes) => {
                let bytes = match (kind, &content) {
                    (Kind::Pdf, Some(content)) => {
                        let src_ext = src_ext(source);
                        if src_ext == "md" {
                            heading_src = Some(content.as_str());
                        }
                        let src_name = format!("{}.{src_ext}", sha16(content.as_bytes()));
                        self.put_blob(&src_name, content.as_bytes())
                            .await
                            .map_err(|e| format!("{name}: {e:#}"))?;
                        source_file = Some(src_name);
                        let out = pdf::compile(content, source, &self.fonts)
                            .await
                            .map_err(|e| format!("{name}: {e:#}"))?
                            .map_err(|d| {
                                format!("{name}: compile failed\n{}", pdf::format_diags(&d))
                            })?;
                        compiled = true;
                        pages = Some(out.pages);
                        receipt.warnings = out.warnings;
                        preview_png = Some(out.preview_png);
                        out.pdf
                    }
                    (Kind::Svg, _) => {
                        let r = svg::rasterize(&bytes).map_err(|e| format!("{name}: {e:#}"))?;
                        receipt.dims = Some((r.width, r.height));
                        preview_png = Some(r.png);
                        bytes
                    }
                    // 120 §8: local images travel inside the page; nothing is written on failure.
                    (Kind::Html, _) => {
                        let n = name.clone();
                        let (bytes, images) = tokio::task::spawn_blocking(move || {
                            let r = inline::inline_images(
                                &bytes,
                                |p| std::fs::metadata(p).map(|m| m.len()),
                                |p| std::fs::read(p),
                            )
                            .map_err(|e| format!("{n}: {e}"))?;
                            let images = r.images;
                            Ok::<_, String>((r.html.into_owned(), images))
                        })
                        .await
                        .map_err(|e| format!("{name}: {e}"))??;
                        receipt.images = Some(images);
                        receipt.lines = Some(count_lines(&bytes));
                        // 150 §D4: the page as it would be published, checked before it is.
                        if check {
                            receipt.check = Some(
                                self.check_page(session, &name, &bytes)
                                    .await
                                    .map_err(ShowError::refused)?,
                            );
                        }
                        bytes
                    }
                    (Kind::Markdown | Kind::Text | Kind::Mermaid, _) => {
                        receipt.lines = Some(count_lines(&bytes));
                        bytes
                    }
                    // 250 §3: stored even when it does not compile; the receipt carries the
                    // diagnostics, the picture is page 1. A `path` sets the root for siblings.
                    (Kind::Typst, _) => {
                        receipt.lines = Some(count_lines(&bytes));
                        let text = String::from_utf8(bytes.clone())
                            .map_err(|_| format!("{name}: not UTF-8 text"))?;
                        let root = origin
                            .as_deref()
                            .and_then(Path::parent)
                            .map(Path::to_path_buf);
                        let n = name.clone();
                        let shown = tokio::task::spawn_blocking(move || {
                            crate::rpc_typst::show_preview(&n, text, root)
                        })
                        .await
                        .map_err(|e| format!("{name}: typst compiler panicked: {e}"))?;
                        compiled = shown.pages > 0;
                        pages = compiled.then_some(shown.pages);
                        preview_png = shown.png;
                        receipt.typst = Some(shown.diagnostics);
                        bytes
                    }
                    // Headers only, never extracted (35 §3.2); a corrupt archive is
                    // still shown as an Archive, just without a listing.
                    (Kind::Archive, _) => {
                        let n = name.clone();
                        let (bytes, listed) = tokio::task::spawn_blocking(move || {
                            let listed = archive::list(&bytes, &n);
                            (bytes, listed)
                        })
                        .await
                        .map_err(|e| format!("{name}: {e}"))?;
                        match listed {
                            Ok(l) => {
                                receipt.files = Some(l.total_entries);
                                listing = Some(l);
                            }
                            Err(e) => {
                                tracing::warn!(target: "artifact", name, "archive listing: {e:#}")
                            }
                        }
                        bytes
                    }
                    (Kind::Csv, _) => {
                        let tsv = kind::ext(&name).as_deref() == Some("tsv");
                        if let Ok((h, _, rows)) = kind::csv_table(&bytes, tsv, 0) {
                            receipt.table = Some((rows, h.len()));
                        }
                        bytes
                    }
                    (Kind::Model, _) => {
                        let blob_id = sha16(&bytes);
                        if let Some(orig) = &origin {
                            if let Some(png) = read_model_preview_sidecar(orig).await {
                                preview_png = Some(png);
                            }
                            if let Some(src) = read_model_source_sidecar(orig).await {
                                let src_name = format!("{blob_id}.source.forma");
                                self.put_blob(&src_name, &src)
                                    .await
                                    .map_err(|e| format!("{name}: {e:#}"))?;
                                source_file = Some(src_name);
                            }
                        }
                        if preview_png.is_none()
                            && let Some(hook) = crate::model_preview_hook()
                        {
                            let ext = kind::ext(&name).unwrap_or_else(|| "glb".to_owned());
                            let raw = bytes.clone();
                            match tokio::task::spawn_blocking(move || hook(&raw, &ext)).await {
                                Ok(Ok(png)) if png.len() as u64 <= MAX_PNG_BYTES => {
                                    preview_png = Some(png);
                                }
                                Ok(Ok(_)) => {
                                    tracing::warn!(target: "artifact", name, "model preview exceeded PNG cap");
                                }
                                Ok(Err(e)) => {
                                    tracing::warn!(target: "artifact", name, "model preview render: {e}");
                                }
                                Err(e) => {
                                    tracing::warn!(target: "artifact", name, "model preview join: {e}");
                                }
                            }
                        }
                        bytes
                    }
                    _ => bytes,
                };
                let id = sha16(&bytes);
                let blob = blob_name(&id, &name);
                let path = self
                    .put_blob(&blob, &bytes)
                    .await
                    .map_err(|e| format!("{name}: {e:#}"))?;
                let total = bytes.len() as u64;
                let head_len = bytes.len().min(65_536);
                let head = bytes[..head_len].to_vec();
                let md = (kind == Kind::Markdown).then_some(bytes);
                (id, path, total, head, md)
            }
        };
        let blob = blob_name(&id, &name);
        let text_for_title = match kind {
            Kind::Markdown => markdown_bytes
                .as_deref()
                .and_then(|b| std::str::from_utf8(b).ok()),
            _ => heading_src,
        };
        let title = title
            .or_else(|| text_for_title.and_then(doc_title))
            .unwrap_or_else(|| name.clone());

        if let Some(l) = &listing {
            let json = serde_json::to_vec(l).map_err(|e| format!("{name}: {e}"))?;
            self.put_blob(&format!("{blob}.listing.json"), &json)
                .await
                .map_err(|e| format!("{name}: {e:#}"))?;
        }
        // A picture no web view draws (HEIC, JPEG XL, TIFF, BMP, EXR, ...): the card shows its PNG preview.
        let mut foreign_dims = None;
        let ext = kind::ext(&name);
        let foreign = tools::images::decodable(&sniff_head, ext.as_deref())
            .map(Some)
            .or_else(|| {
                (imagecodecs::detect(&sniff_head, ext.as_deref()) == Some(imagecodecs::Kind::Svgz))
                    .then_some(None)
            });
        if kind == Kind::Image
            && preview_png.is_none()
            && let Some(fk) = foreign
        {
            let src = path.clone();
            match tokio::task::spawn_blocking(move || foreign_preview(&src, fk)).await {
                Ok(Ok((png, dims))) => {
                    preview_png = Some(png);
                    foreign_dims = Some(dims);
                }
                Ok(Err(e)) => tracing::warn!(target: "artifact", name, "image preview: {e}"),
                Err(e) => tracing::warn!(target: "artifact", name, "image preview join: {e}"),
            }
        }
        let mut preview_path = None;
        let preview_file = match preview_png {
            Some(png) => {
                let f = format!("{id}.preview.png");
                preview_path = Some(
                    self.put_blob(&f, &png)
                        .await
                        .map_err(|e| format!("{name}: {e:#}"))?,
                );
                Some(f)
            }
            None => None,
        };

        if let Some(orig) = &origin {
            let prov_src = crate::media_notes::provenance_sidecar_path(orig);
            if let Ok(pmeta) = tokio::fs::metadata(&prov_src).await
                && pmeta.is_file()
                && pmeta.len() <= media::MAX_CAPTION_BYTES
                && let Err(e) = self
                    .stream_copy_sidecar(&prov_src, &format!("{blob}.provenance.json"))
                    .await
            {
                tracing::warn!(
                    target: "artifact",
                    name = %name,
                    "provenance sidecar copy skipped: {e:#}"
                );
            }
        }

        let mime = match kind {
            Kind::Image => inline::raster_mime(&sniff_head)
                .map_or_else(|| kind::mime(kind, &name), str::to_owned),
            Kind::File if demoted.is_some() => "application/octet-stream".to_owned(),
            Kind::Archive | Kind::File => {
                let ext_mime = kind::mime(kind, &name);
                if ext_mime == "application/octet-stream" {
                    let id = filetype::identify_bytes(&sniff_head, Some(Path::new(&name)));
                    if id.is_known()
                        && id.mime != "application/octet-stream"
                        && id.mime != "inode/x-empty"
                    {
                        id.mime
                    } else {
                        ext_mime
                    }
                } else {
                    ext_mime
                }
            }
            _ => kind::mime(kind, &name),
        };

        let mut media_meta: Option<MediaMeta> = None;
        if matches!(kind, Kind::Video | Kind::Audio | Kind::Image) {
            let ext = kind::ext(&name).unwrap_or_default();
            let no_play = media::no_inline_playback(&ext);
            let probe_path = path.clone();
            let probe = tokio::task::spawn_blocking(move || {
                media::probe_media_file(kind, &probe_path, &ext)
            })
            .await
            .unwrap_or_default();

            let (probe_w, probe_h) = match foreign_dims {
                Some((w, h)) => (Some(w), Some(h)),
                None => (probe.width, probe.height),
            };
            if let (Some(w), Some(h)) = (probe_w, probe_h) {
                receipt.dims = Some((w, h));
            }
            if let Some(ms) = probe.duration_ms {
                receipt.duration_ms = Some(ms);
            }

            let peaks_url = if let Some(peaks) = &probe.peaks {
                let json = serde_json::to_vec(peaks).map_err(|e| format!("{name}: {e}"))?;
                let peaks_path = self
                    .put_blob(&format!("{id}.peaks.json"), &json)
                    .await
                    .map_err(|e| format!("{name}: {e:#}"))?;
                Some(peaks_path.to_string_lossy().into_owned())
            } else {
                None
            };

            let mut captions: Vec<MediaCaption> = Vec::new();
            let mut poster: Option<PathBuf> = None;
            if let Some(orig) = &origin
                && matches!(kind, Kind::Video | Kind::Audio)
            {
                let orig_for_scan = orig.clone();
                let found_caps =
                    tokio::task::spawn_blocking(move || media::discover_captions(&orig_for_scan))
                        .await
                        .unwrap_or_default();
                for (idx, cap) in found_caps.into_iter().enumerate() {
                    let Ok(cmeta) = tokio::fs::metadata(&cap.source_path).await else {
                        continue;
                    };
                    if !cmeta.is_file() || cmeta.len() > media::MAX_CAPTION_BYTES {
                        continue;
                    }
                    let safe_lang: String = cap
                        .lang
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                        .collect();
                    let lang_tag = if safe_lang.is_empty() {
                        "und"
                    } else {
                        safe_lang.as_str()
                    };
                    let sidecar_name = format!("{id}.caption.{idx}.{lang_tag}.{}", cap.ext);
                    if let Ok((stored, _)) = self
                        .stream_copy_sidecar(&cap.source_path, &sidecar_name)
                        .await
                    {
                        captions.push(MediaCaption {
                            lang: cap.lang,
                            label: cap.label,
                            path: stored,
                        });
                    }
                }
                if kind == Kind::Video {
                    let orig_for_poster = orig.clone();
                    let found_poster = tokio::task::spawn_blocking(move || {
                        media::discover_poster(&orig_for_poster)
                    })
                    .await
                    .ok()
                    .flatten();
                    if let Some(p_src) = found_poster
                        && let Ok(pmeta) = tokio::fs::metadata(&p_src).await
                        && pmeta.is_file()
                    {
                        let pext = p_src
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_else(|| "jpg".to_owned());
                        if let Ok((stored, _)) = self
                            .stream_copy_sidecar(&p_src, &format!("{id}.poster.{pext}"))
                            .await
                        {
                            poster = Some(stored);
                        }
                    }
                }
            }

            let compare_to_blob = if let Some(cmp_path) = &compare_to {
                if kind != Kind::Image {
                    return Err(format!("{name}: compare_to is only supported for images").into());
                }
                let cmeta = tokio::fs::metadata(cmp_path)
                    .await
                    .map_err(|e| format!("{}: {e}", cmp_path.display()))?;
                if !cmeta.is_file() {
                    return Err(format!("{}: not a regular file", cmp_path.display()).into());
                }
                let chead = read_head(cmp_path, 65_536).await?;
                if inline::raster_mime(&chead).is_none() {
                    return Err(format!(
                        "{}: compare_to must be a PNG, JPEG, GIF or WebP image",
                        cmp_path.display()
                    )
                    .into());
                }
                let cext = cmp_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| "png".to_owned());
                let (stored, _) = self
                    .stream_copy_sidecar(cmp_path, &format!("{id}.compare.{cext}"))
                    .await
                    .map_err(|e| format!("{name}: {e:#}"))?;
                Some(stored)
            } else {
                None
            };

            let items = if !extra_paths.is_empty() {
                if kind != Kind::Image {
                    return Err(
                        format!("{name}: paths gallery is only supported for images").into(),
                    );
                }
                let mut gallery = vec![MediaGalleryItem {
                    path: path.clone(),
                    name: name.clone(),
                    mime: mime.clone(),
                    bytes: byte_len,
                    width: probe.width,
                    height: probe.height,
                }];
                for (idx, extra) in extra_paths.iter().enumerate() {
                    let emeta = tokio::fs::metadata(extra)
                        .await
                        .map_err(|e| format!("{}: {e}", extra.display()))?;
                    if !emeta.is_file() {
                        return Err(format!("{}: not a regular file", extra.display()).into());
                    }
                    let ehead = read_head(extra, 65_536).await?;
                    let Some(emime) = inline::raster_mime(&ehead) else {
                        return Err(format!(
                            "{}: gallery item must be a PNG, JPEG, GIF or WebP image",
                            extra.display()
                        )
                        .into());
                    };
                    let eext = extra
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(str::to_ascii_lowercase)
                        .unwrap_or_else(|| "png".to_owned());
                    let (stored, elen) = self
                        .stream_copy_sidecar(extra, &format!("{id}.gallery.{}.{eext}", idx + 1))
                        .await
                        .map_err(|e| format!("{name}: {e:#}"))?;
                    let probe_stored = stored.clone();
                    let dims = tokio::task::spawn_blocking(move || {
                        media::probe_image_dims_file(&probe_stored)
                    })
                    .await
                    .ok()
                    .flatten();
                    let ename = extra
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| format!("image-{}.{eext}", idx + 2));
                    gallery.push(MediaGalleryItem {
                        path: stored,
                        name: ename,
                        mime: emime.to_owned(),
                        bytes: elen,
                        width: dims.map(|(w, _)| w),
                        height: dims.map(|(_, h)| h),
                    });
                }
                Some(gallery)
            } else {
                None
            };

            // A decoded raster's card draws its PNG preview; the record keeps the source.
            let (view_path, view_mime) = match (&foreign_dims, &preview_path) {
                (Some(_), Some(p)) => (p.clone(), "image/png".to_owned()),
                _ => (path.clone(), mime.clone()),
            };
            media_meta = Some(MediaMeta {
                kind: kind.as_str().to_owned(),
                path: view_path,
                mime: view_mime,
                bytes: byte_len,
                duration_ms: probe.duration_ms,
                width: probe_w,
                height: probe_h,
                fps: probe.fps,
                sample_rate: probe.sample_rate,
                channels: probe.channels,
                peaks_url,
                captions: (!captions.is_empty()).then_some(captions),
                poster,
                group,
                compare_to: compare_to_blob,
                items,
                inline_playback: no_play.map(|_| false),
                playback_note: no_play.map(str::to_owned),
            });
        }
        let media_meta_json = media_meta
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| format!("{name}: media meta: {e}"))?;

        let (source_doc, notebook, project_snapshot) = capture_provenance(session, prov).await;
        let mut artifact = Artifact {
            // An image's mime follows its bytes (120 §9a); the sniff made sure there is one.
            // A demoted file's name lies about its type, so its mime says nothing.
            mime,
            id,
            session,
            call_id,
            name,
            title,
            kind,
            bytes: byte_len,
            version: 0,
            path,
            source: source_file.as_deref().map(|s| self.dir.join(s)),
            preview: preview_file.as_deref().map(|p| self.dir.join(p)),
            pages,
            origin,
            media: media_meta,
            created_at: chrono::Utc::now().timestamp(),
            rowid: None,
            project: project_snapshot.clone(),
        };
        // The version is assigned inside the INSERT so two parallel `show`s of one
        // name (one assistant message, `Show` runs off the mailbox) cannot both read
        // the same count. Plain INSERT: a record is immutable, so a colliding
        // `call_id` (e.g. an app committed under it) is refused, never replaced.
        // Only `COLS` (a const) is interpolated; every value is bound.
        let (version, rowid): (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "INSERT INTO artifacts ({COLS}) VALUES (?,?,?,?,?,?,?,?,\
             (SELECT COUNT(*) + 1 FROM artifacts WHERE session = ? AND name = ?),\
             ?,?,?,?,?,?,?,?,?) RETURNING version, rowid"
        )))
        .bind(&artifact.call_id)
        .bind(&artifact.id)
        .bind(artifact.session.to_string())
        .bind(&artifact.name)
        .bind(&artifact.title)
        .bind(artifact.kind.as_str())
        .bind(&artifact.mime)
        .bind(i64::try_from(artifact.bytes).unwrap_or(i64::MAX))
        .bind(artifact.session.to_string())
        .bind(&artifact.name)
        .bind(source_file)
        .bind(preview_file)
        .bind(artifact.pages.map(i64::from))
        .bind(
            artifact
                .origin
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        )
        .bind(artifact.created_at)
        .bind(media_meta_json)
        .bind(&source_doc)
        .bind(&notebook)
        .bind(&project_snapshot)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| {
            if e.as_database_error()
                .is_some_and(|d| d.is_unique_violation())
            {
                format!(
                    "{}: call {} already recorded",
                    artifact.name, artifact.call_id
                )
            } else {
                format!("{}: index: {e}", artifact.name)
            }
        })?;
        artifact.version = u32::try_from(version).unwrap_or_default();
        artifact.rowid = Some(rowid);
        self.search.invalidate();
        if bind
            && artifact.kind == Kind::Markdown
            && let Some(md) = markdown_bytes.as_deref()
        {
            self.bind_document(&artifact, md).await;
        }
        if let Some(raw) = refresh {
            match String::from_utf8(raw) {
                Ok(text) => {
                    if let Err(e) = self
                        .save_draft(session, Some(&artifact.name), source, &text)
                        .await
                    {
                        tracing::warn!(target: "artifact", name = %artifact.name, "{e}");
                    }
                }
                Err(_) => {
                    tracing::debug!(target: "artifact", name = %artifact.name, "no draft: not UTF-8")
                }
            }
        }

        tracing::info!(
            target: "artifact",
            kind = artifact.kind.as_str(),
            bytes = artifact.bytes,
            ms = t0.elapsed().as_millis() as u64,
            compiled,
            pages = artifact.pages,
            ok = true,
            "show"
        );
        self.rt
            .publish(ArtifactShown {
                session,
                call_id: artifact.call_id.clone(),
                artifact: artifact.clone(),
            })
            .await;
        Ok(Shown { artifact, receipt })
    }

    /// 46 §3.2–§3.3 [`Commit`]: validate → blob + source blob → one
    /// `INSERT … WHERE base is latest RETURNING version` → publish. The
    /// compare and the version insert are one statement, so two patches
    /// against one base cannot both land; the loser gets
    /// [`CommitError::Conflict`] with the current latest record. A record is
    /// immutable: recommitting a `call_id` returns the existing record only
    /// when it is exactly this one ([`same_record`]) and is refused otherwise.
    pub async fn commit(&self, m: Commit) -> Result<Artifact, CommitError> {
        let name = m.name;
        let invalid = |e: String| CommitError::Other(format!("{name}: {e}"));
        if kind::ext(&name).is_none() {
            return Err(invalid("name needs an extension".into()));
        }
        if m.bytes.len() as u64 > MAX_BYTES {
            return Err(invalid(format!(
                "{} exceeds {}",
                platform::fmt::bytes(m.bytes.len() as u64),
                platform::fmt::bytes(MAX_BYTES)
            )));
        }
        if let Some((suffix, src)) = &m.source {
            if suffix.is_empty() || suffix.contains(['/', '\\']) || suffix.contains("..") {
                return Err(invalid(format!(
                    "source suffix {suffix:?} is not a file suffix"
                )));
            }
            if src.len() as u64 > MAX_BYTES {
                return Err(invalid(format!(
                    "source {} exceeds {}",
                    platform::fmt::bytes(src.len() as u64),
                    platform::fmt::bytes(MAX_BYTES)
                )));
            }
        }
        let id = sha16(&m.bytes);
        // The sidecar's own hash: metadata for one UI hash may differ between
        // commits (tool identities), and must never overwrite.
        let source_file = m
            .source
            .as_ref()
            .map(|(suffix, src)| format!("{}.{suffix}", sha16(src)));
        let (source_doc, notebook, project_snapshot) =
            capture_provenance(m.session, Provenance::default()).await;
        let mut artifact = Artifact {
            mime: kind::mime(m.kind, &name),
            path: self.dir.join(blob_name(&id, &name)),
            source: source_file.as_deref().map(|s| self.dir.join(s)),
            id,
            session: m.session,
            call_id: m.call_id,
            name,
            title: m.title,
            kind: m.kind,
            bytes: m.bytes.len() as u64,
            version: 0,
            preview: None,
            pages: None,
            origin: None,
            media: None,
            created_at: chrono::Utc::now().timestamp(),
            rowid: None,
            project: project_snapshot.clone(),
        };
        if let Some(recorded) = self.recorded(&artifact).await {
            return recorded;
        }

        let _writing = self.gate.read().await;
        self.admit()
            .map_err(|e| CommitError::Other(format!("{}: {e}", artifact.name)))?;
        if let (Some(f), Some((_, src))) = (&source_file, &m.source) {
            self.put_blob(f, src)
                .await
                .map_err(|e| CommitError::Other(format!("{}: {e:#}", artifact.name)))?;
        }
        self.put_blob(&blob_name(&artifact.id, &artifact.name), &m.bytes)
            .await
            .map_err(|e| CommitError::Other(format!("{}: {e:#}", artifact.name)))?;
        let session = artifact.session.to_string();
        // One statement: SQLite holds the write lock across the version
        // subselect and the latest-row check, so the compare-and-swap cannot
        // interleave with another insert. Only `COLS` (a const) is interpolated.
        let inserted = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(format!(
            "INSERT INTO artifacts ({COLS}) SELECT ?,?,?,?,?,?,?,?,\
             (SELECT COUNT(*) + 1 FROM artifacts WHERE session = ? AND name = ?),\
             ?,NULL,NULL,NULL,?,NULL,?,?,? \
             WHERE ? IS NULL OR (SELECT call_id FROM artifacts WHERE session = ? AND name = ? \
             ORDER BY version DESC LIMIT 1) = ? \
             RETURNING version, rowid"
        )))
        .bind(&artifact.call_id)
        .bind(&artifact.id)
        .bind(&session)
        .bind(&artifact.name)
        .bind(&artifact.title)
        .bind(artifact.kind.as_str())
        .bind(&artifact.mime)
        .bind(i64::try_from(artifact.bytes).unwrap_or(i64::MAX))
        .bind(&session)
        .bind(&artifact.name)
        .bind(source_file)
        .bind(artifact.created_at)
        .bind(&source_doc)
        .bind(&notebook)
        .bind(&project_snapshot)
        .bind(&m.expected_base)
        .bind(&session)
        .bind(&artifact.name)
        .bind(&m.expected_base)
        .fetch_optional(&self.pool)
        .await;
        let inserted = match inserted {
            Ok(v) => v,
            // Two retries of one call raced past the pre-check: the row that
            // won is this record if it matches, otherwise a different one.
            Err(e)
                if e.as_database_error()
                    .is_some_and(|d| d.is_unique_violation()) =>
            {
                return self.recorded(&artifact).await.unwrap_or_else(|| {
                    Err(CommitError::Other(format!(
                        "{}: {} already records a different artifact",
                        artifact.name, artifact.call_id
                    )))
                });
            }
            Err(e) => {
                return Err(CommitError::Other(format!("{}: index: {e}", artifact.name)));
            }
        };
        let Some((version, rowid)) = inserted else {
            // Zero rows also when an identical retry raced past the pre-check
            // and won: its insert moved `latest` past `expected_base`, so this
            // statement's predicate is false without a unique violation. The
            // record exists exactly as asked; only a different one is a conflict.
            if let Some(recorded) = self.recorded(&artifact).await {
                return recorded;
            }
            let latest: Option<(String,)> = sqlx::query_as(
                "SELECT call_id FROM artifacts WHERE session = ? AND name = ? \
                 ORDER BY version DESC LIMIT 1",
            )
            .bind(&session)
            .bind(&artifact.name)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| CommitError::Other(format!("{}: index: {e}", artifact.name)))?;
            return Err(CommitError::Conflict {
                latest: latest.map(|(c,)| c),
            });
        };
        artifact.version = u32::try_from(version).unwrap_or_default();
        artifact.rowid = Some(rowid);
        self.search.invalidate();
        if artifact.kind == Kind::Markdown {
            self.bind_document(&artifact, &m.bytes).await;
        }
        drop(_writing);

        tracing::info!(
            target: "artifact",
            kind = artifact.kind.as_str(),
            bytes = artifact.bytes,
            version = artifact.version,
            ok = true,
            "commit"
        );
        self.rt
            .publish(ArtifactShown {
                session: artifact.session,
                call_id: artifact.call_id.clone(),
                artifact: artifact.clone(),
            })
            .await;
        Ok(artifact)
    }

    /// Publish an already-validated artifact with optional `<id>.<suffix>` source
    /// and `<id>.preview.png` sidecars sharing the blob stem (236 contract §6).
    pub async fn commit_with_sidecars(
        &self,
        m: CommitWithSidecars,
    ) -> Result<Artifact, CommitError> {
        let name = m.name;
        let invalid = |e: String| CommitError::Other(format!("{name}: {e}"));
        if kind::ext(&name).is_none() {
            return Err(invalid("name needs an extension".into()));
        }
        let max_bytes = if m.kind == Kind::Model {
            MAX_MODEL_BYTES
        } else {
            MAX_BYTES
        };
        if m.bytes.len() as u64 > max_bytes {
            return Err(invalid(if m.kind == Kind::Model {
                format!(
                    "reduce faces: {} > {}",
                    platform::fmt::bytes(m.bytes.len() as u64),
                    platform::fmt::bytes(max_bytes)
                )
            } else {
                format!(
                    "{} exceeds {}",
                    platform::fmt::bytes(m.bytes.len() as u64),
                    platform::fmt::bytes(max_bytes)
                )
            }));
        }
        if let Some((suffix, src)) = &m.source {
            if suffix.is_empty() || suffix.contains(['/', '\\']) || suffix.contains("..") {
                return Err(invalid(format!(
                    "source suffix {suffix:?} is not a file suffix"
                )));
            }
            if src.len() as u64 > MAX_BYTES {
                return Err(invalid(format!(
                    "source {} exceeds {}",
                    platform::fmt::bytes(src.len() as u64),
                    platform::fmt::bytes(MAX_BYTES)
                )));
            }
        }
        if let Some(png) = &m.preview
            && png.len() as u64 > MAX_PNG_BYTES
        {
            return Err(invalid(format!(
                "preview {} exceeds {}",
                platform::fmt::bytes(png.len() as u64),
                platform::fmt::bytes(MAX_PNG_BYTES)
            )));
        }

        let id = sha16(&m.bytes);
        let source_file = m
            .source
            .as_ref()
            .map(|(suffix, _)| format!("{id}.{suffix}"));
        let preview_file = m.preview.as_ref().map(|_| format!("{id}.preview.png"));
        let (source_doc, notebook, project_snapshot) =
            capture_provenance(m.session, Provenance::default()).await;
        let mut artifact = Artifact {
            mime: kind::mime(m.kind, &name),
            path: self.dir.join(blob_name(&id, &name)),
            source: source_file.as_deref().map(|s| self.dir.join(s)),
            preview: preview_file.as_deref().map(|p| self.dir.join(p)),
            id,
            session: m.session,
            call_id: m.call_id,
            name,
            title: m.title,
            kind: m.kind,
            bytes: m.bytes.len() as u64,
            version: 0,
            pages: None,
            origin: None,
            media: None,
            created_at: chrono::Utc::now().timestamp(),
            rowid: None,
            project: project_snapshot.clone(),
        };
        if let Some(recorded) = self.recorded(&artifact).await {
            return recorded;
        }

        let _writing = self.gate.read().await;
        self.admit()
            .map_err(|e| CommitError::Other(format!("{}: {e}", artifact.name)))?;
        if let (Some(f), Some((_, src))) = (&source_file, &m.source) {
            self.put_blob(f, src)
                .await
                .map_err(|e| CommitError::Other(format!("{}: {e:#}", artifact.name)))?;
        }
        if let (Some(f), Some(png)) = (&preview_file, &m.preview) {
            self.put_blob(f, png)
                .await
                .map_err(|e| CommitError::Other(format!("{}: {e:#}", artifact.name)))?;
        }
        self.put_blob(&blob_name(&artifact.id, &artifact.name), &m.bytes)
            .await
            .map_err(|e| CommitError::Other(format!("{}: {e:#}", artifact.name)))?;

        let session = artifact.session.to_string();
        let inserted = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(format!(
            "INSERT INTO artifacts ({COLS}) VALUES (?,?,?,?,?,?,?,?,\
             (SELECT COUNT(*) + 1 FROM artifacts WHERE session = ? AND name = ?),\
             ?,?,NULL,NULL,?,NULL,?,?,?) RETURNING version, rowid"
        )))
        .bind(&artifact.call_id)
        .bind(&artifact.id)
        .bind(&session)
        .bind(&artifact.name)
        .bind(&artifact.title)
        .bind(artifact.kind.as_str())
        .bind(&artifact.mime)
        .bind(i64::try_from(artifact.bytes).unwrap_or(i64::MAX))
        .bind(&session)
        .bind(&artifact.name)
        .bind(source_file)
        .bind(preview_file)
        .bind(artifact.created_at)
        .bind(&source_doc)
        .bind(&notebook)
        .bind(&project_snapshot)
        .fetch_one(&self.pool)
        .await;
        let (version, rowid) = match inserted {
            Ok(v) => v,
            Err(e)
                if e.as_database_error()
                    .is_some_and(|d| d.is_unique_violation()) =>
            {
                return self.recorded(&artifact).await.unwrap_or_else(|| {
                    Err(CommitError::Other(format!(
                        "{}: {} already records a different artifact",
                        artifact.name, artifact.call_id
                    )))
                });
            }
            Err(e) => {
                return Err(CommitError::Other(format!("{}: index: {e}", artifact.name)));
            }
        };
        artifact.version = u32::try_from(version).unwrap_or_default();
        artifact.rowid = Some(rowid);
        self.search.invalidate();
        drop(_writing);

        tracing::info!(
            target: "artifact",
            kind = artifact.kind.as_str(),
            bytes = artifact.bytes,
            version = artifact.version,
            ok = true,
            "commit_with_sidecars"
        );
        self.rt
            .publish(ArtifactShown {
                session: artifact.session,
                call_id: artifact.call_id.clone(),
                artifact: artifact.clone(),
            })
            .await;
        Ok(artifact)
    }

    /// The row of tool call `call_id`, live session or not: what [`Commit`]
    /// and the app plugin ([`crate::GetRecord`]) need; [`State::get`] adds
    /// the liveness check.
    pub async fn record(&self, call_id: &str) -> Result<Artifact, String> {
        let rec = self.record_raw(call_id).await?;
        Ok(hydrate_records(vec![rec])
            .await
            .into_iter()
            .next()
            .expect("single record"))
    }

    pub(crate) async fn record_raw(&self, call_id: &str) -> Result<search::ArtifactRecord, String> {
        // Only `COLS` (a const) is interpolated; the id is bound.
        let row: Option<ArtifactDbRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT rowid, {COLS} FROM artifacts WHERE call_id = ?"
        )))
        .bind(call_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("index: {e}"))?;
        let row = row.ok_or_else(|| format!("{call_id}: no such artifact"))?;
        row_to_record(&self.dir, row).map_err(|e| format!("{e:#}"))
    }

    /// Resolve an artifact card by `call_id` first, falling back to content `id` (newest row).
    pub async fn record_by_card(&self, card: &str) -> Result<Artifact, String> {
        if let Ok(a) = self.record(card).await {
            return Ok(a);
        }
        let row: Option<ArtifactDbRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT rowid, {COLS} FROM artifacts WHERE id = ? ORDER BY created_at DESC, rowid DESC LIMIT 1"
        )))
        .bind(card)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("index: {e}"))?;
        let row = row.ok_or_else(|| format!("{card}: no such artifact"))?;
        let rec = row_to_record(&self.dir, row).map_err(|e| format!("{e:#}"))?;
        Ok(hydrate_records(vec![rec])
            .await
            .into_iter()
            .next()
            .expect("single record"))
    }

    /// Whether this store's markdown records are documents (59 §7.2): the
    /// durable one only — a private tree's records die with the process while
    /// documents persist.
    fn binds_documents(&self) -> bool {
        self.owner_lock.is_some()
    }

    /// 59 §7.2: the shown markdown becomes the bound document's text — created
    /// on the first show (`Ensure`, mode `replace`), a block diff after — then a
    /// `artifact-v<N>` snapshot. Stamped `Principal::File`, so the import never
    /// exports (the import *is* this version; an export would loop back as an
    /// edit version). Failures are logged: the record stands without a document.
    async fn bind_document(&self, a: &Artifact, bytes: &[u8]) {
        if !self.binds_documents() {
            return;
        }
        let Some(docs) = document::Handle::lookup() else {
            return;
        };
        let Ok(markdown) = std::str::from_utf8(bytes) else {
            return;
        };
        let binding = document::Binding::Artifact {
            session: a.session.to_string(),
            name: a.name.clone(),
        };
        let doc = match docs
            .actor()
            .ask(document::Lookup {
                binding: binding.clone(),
            })
            .await
        {
            Ok(Some(doc)) => docs
                .import_markdown(doc.clone(), markdown.to_owned(), document::Principal::File)
                .await
                .map(|_| doc),
            Ok(None) => docs
                .actor()
                .ask(document::Ensure {
                    binding,
                    markdown: markdown.to_owned(),
                })
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        match doc {
            Ok(doc) => {
                if let Err(e) = docs
                    .actor()
                    .ask(document::Snapshot {
                        doc,
                        label: format!("artifact-v{}", a.version),
                    })
                    .await
                {
                    tracing::warn!(name = %a.name, "artifact document snapshot: {e}");
                }
            }
            Err(e) => tracing::warn!(name = %a.name, "artifact document: {e}"),
        }
    }

    /// The newest version of `(session, name)`, if any.
    async fn latest(&self, session: SessionId, name: &str) -> Result<Option<Artifact>, String> {
        Ok(self.latest_raw(session, name).await?.map(|r| r.artifact))
    }

    async fn latest_raw(
        &self,
        session: SessionId,
        name: &str,
    ) -> Result<Option<search::ArtifactRecord>, String> {
        // Only `COLS` (a const) is interpolated; the keys are bound.
        let row: Option<ArtifactDbRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT rowid, {COLS} FROM artifacts WHERE session = ? AND name = ? ORDER BY version DESC LIMIT 1"
        )))
        .bind(session.to_string())
        .bind(name)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("index: {e}"))?;
        row.map(|r| row_to_record(&self.dir, r).map_err(|e| format!("{e:#}")))
            .transpose()
    }

    /// 59 §7.2: a settled user edit of a markdown artifact's document — `bytes`
    /// is its export — becomes the next version: a new content-addressed blob
    /// and a row with `call_id = "edit:<ms>-<sha16>"` (the column is the primary
    /// key, so a bare `"edit"` cannot repeat), `origin = None`, the latest
    /// version's title unless the text names its own. `Ok(None)` when the text
    /// is byte-identical to the latest version (nothing to record) or the
    /// lineage is not markdown. Publishes [`ArtifactShown`] like a show.
    pub async fn edit_version(
        &self,
        session: SessionId,
        name: &str,
        bytes: Vec<u8>,
    ) -> Result<Option<Artifact>, String> {
        let Some(latest_rec) = self.latest_raw(session, name).await? else {
            return Err(format!("{name}: no version to edit"));
        };
        let latest = latest_rec.artifact;
        if latest.kind != Kind::Markdown {
            return Ok(None);
        }
        let id = sha16(&bytes);
        if id == latest.id {
            return Ok(None);
        }
        let _writing = self.gate.read().await;
        self.admit().map_err(|e| format!("{name}: {e}"))?;
        let path = self
            .put_blob(&blob_name(&id, name), &bytes)
            .await
            .map_err(|e| format!("{name}: {e:#}"))?;
        let title = std::str::from_utf8(&bytes)
            .ok()
            .and_then(doc_title)
            .unwrap_or_else(|| latest.title.clone());
        let created_at = chrono::Utc::now().timestamp();
        let (source_doc, notebook, captured) = capture_provenance(
            session,
            Provenance {
                source_doc: latest_rec.source_doc,
                notebook: latest_rec.notebook,
            },
        )
        .await;
        let project_snapshot = captured.or(latest_rec.project_snapshot);
        // ponytail: ms + content hash; two artifacts exporting identical text in one ms collide → logged, no row.
        let mut artifact = Artifact {
            call_id: format!("edit:{}-{id}", chrono::Utc::now().timestamp_millis()),
            mime: kind::mime(Kind::Markdown, name),
            id,
            session,
            name: name.to_owned(),
            title,
            kind: Kind::Markdown,
            bytes: bytes.len() as u64,
            version: 0,
            path,
            source: None,
            preview: None,
            pages: None,
            origin: None,
            media: None,
            created_at,
            rowid: None,
            project: project_snapshot.clone(),
        };
        let (version, rowid): (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "INSERT INTO artifacts ({COLS}) VALUES (?,?,?,?,?,?,?,?,\
             (SELECT COUNT(*) + 1 FROM artifacts WHERE session = ? AND name = ?),\
             NULL,NULL,NULL,NULL,?,NULL,?,?,?) RETURNING version, rowid"
        )))
        .bind(&artifact.call_id)
        .bind(&artifact.id)
        .bind(session.to_string())
        .bind(name)
        .bind(&artifact.title)
        .bind(artifact.kind.as_str())
        .bind(&artifact.mime)
        .bind(i64::try_from(artifact.bytes).unwrap_or(i64::MAX))
        .bind(session.to_string())
        .bind(name)
        .bind(created_at)
        .bind(&source_doc)
        .bind(&notebook)
        .bind(&project_snapshot)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| format!("{name}: index: {e}"))?;
        artifact.version = u32::try_from(version).unwrap_or_default();
        artifact.rowid = Some(rowid);
        self.search.invalidate();
        drop(_writing);
        tracing::info!(target: "artifact", kind = "markdown", bytes = artifact.bytes, version = artifact.version, ok = true, "edit");
        self.rt
            .publish(ArtifactShown {
                session,
                call_id: artifact.call_id.clone(),
                artifact: artifact.clone(),
            })
            .await;
        Ok(Some(artifact))
    }

    /// What a [`Commit`] of `wanted.call_id` must answer when that call is
    /// already recorded: the existing record when it is exactly this one
    /// ([`same_record`]), a refusal otherwise; `None` when it is not recorded.
    async fn recorded(&self, wanted: &Artifact) -> Option<Result<Artifact, CommitError>> {
        let existing = self.record(&wanted.call_id).await.ok()?;
        Some(if same_record(&existing, wanted) {
            Ok(existing)
        } else {
            Err(CommitError::Other(format!(
                "{}: {} already records a different artifact",
                wanted.name, wanted.call_id
            )))
        })
    }

    /// 46 §6.4 [`ClaimInvocation`]: one `INSERT … SELECT … WHERE EXISTS
    /// (app record of this session) ON CONFLICT DO NOTHING`, so a claim
    /// cannot outlive its record's deletion or target a non-app; when the id
    /// exists, the stored identity decides `Existing` vs `Conflict`.
    pub async fn claim(&self, m: ClaimInvocation) -> Result<Claim, String> {
        let hash = args_hash(&m.args);
        let session = m.session.to_string();
        let inserted: Option<(String,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "INSERT INTO app_invocations ({INV_COLS}, owner) \
             SELECT ?,?,?,?,?,?,?,'running',NULL,?,NULL,? \
             WHERE EXISTS (SELECT 1 FROM artifacts WHERE call_id = ? AND session = ? AND kind = 'app') \
             ON CONFLICT(request_id) DO NOTHING RETURNING request_id"
        )))
        .bind(&m.request_id)
        .bind(&session)
        .bind(&m.record_call_id)
        .bind(&m.statement_id)
        .bind(&m.action_id)
        .bind(&m.tool)
        .bind(&hash)
        .bind(chrono::Utc::now().timestamp())
        .bind(&self.owner)
        .bind(&m.record_call_id)
        .bind(&session)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("{}: index: {e}", m.request_id))?;
        if inserted.is_some() {
            return Ok(Claim::New);
        }
        let Some(existing) = self.invocation(&m.request_id).await? else {
            return Err(format!(
                "{}: {} is not an app record of this session",
                m.request_id, m.record_call_id
            ));
        };
        let same = existing.session == m.session
            && existing.record_call_id == m.record_call_id
            && existing.statement_id == m.statement_id
            && existing.tool == m.tool
            && existing.args_hash == hash;
        Ok(if same {
            Claim::Existing(Box::new(existing))
        } else {
            Claim::Conflict
        })
    }

    /// 46 §6.4 [`CompleteInvocation`]: `running` → `succeeded` / `failed`
    /// with a bounded stored result.
    pub async fn complete(&self, m: CompleteInvocation) -> Result<(), String> {
        let status = if m.ok {
            InvocationStatus::Succeeded
        } else {
            InvocationStatus::Failed
        };
        self.finish(&m.request_id, status, m.result).await
    }

    /// [`MarkInvocationUnknown`]: `running` → `unknown`, the reason kept as
    /// `{"unknown": reason}`. Never `failed`: the tool may have run.
    pub async fn mark_unknown(&self, m: MarkInvocationUnknown) -> Result<(), String> {
        let result = m.reason.map(|r| serde_json::json!({"unknown": r}));
        self.finish(&m.request_id, InvocationStatus::Unknown, result)
            .await
    }

    /// One terminal transition out of `running`; the result is serialized and
    /// bounded to [`MAX_INVOCATION_RESULT`].
    async fn finish(
        &self,
        request_id: &str,
        status: InvocationStatus,
        result: Option<serde_json::Value>,
    ) -> Result<(), String> {
        let result = result.map(|v| {
            let s = v.to_string();
            if s.len() > MAX_INVOCATION_RESULT {
                serde_json::json!({
                    "omitted": format!("result of {} exceeds {}", platform::fmt::bytes(s.len() as u64), platform::fmt::bytes(MAX_INVOCATION_RESULT as u64)),
                })
                .to_string()
            } else {
                s
            }
        });
        let done = sqlx::query(
            "UPDATE app_invocations SET status = ?, result = ?, finished_at = ? \
             WHERE request_id = ? AND status = 'running'",
        )
        .bind(status.as_str())
        .bind(result)
        .bind(chrono::Utc::now().timestamp())
        .bind(request_id)
        .execute(&self.pool)
        .await
        .map_err(|e| format!("{request_id}: index: {e}"))?;
        if done.rows_affected() == 0 {
            return Err(format!("{request_id}: not a running invocation"));
        }
        Ok(())
    }

    /// Current row of `request_id`: `Ok(None)` when there is none, `Err` when
    /// the index is unreadable or the row is corrupt, so a status lookup never
    /// mistakes an unreadable outcome for a missing one.
    pub async fn invocation(&self, request_id: &str) -> Result<Option<Invocation>, String> {
        let row: Option<InvRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {INV_COLS} FROM app_invocations WHERE request_id = ?"
        )))
        .bind(request_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("{request_id}: index: {e}"))?;
        row.map(invocation_from_row).transpose()
    }

    /// [`crate::ListInvocations`]: the rows of one app record, newest first,
    /// at most `min(limit, MAX_LIST_INVOCATIONS)`.
    // ponytail: filtered by a table scan; add an index on (record_call_id,
    // started_at) if one data dir ever holds many thousands of presses.
    pub async fn list_invocations(
        &self,
        record_call_id: &str,
        limit: usize,
    ) -> Result<Vec<Invocation>, String> {
        let rows: Vec<InvRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {INV_COLS} FROM app_invocations WHERE record_call_id = ? \
             ORDER BY started_at DESC, rowid DESC LIMIT ?"
        )))
        .bind(record_call_id)
        .bind(limit.min(MAX_LIST_INVOCATIONS) as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("{record_call_id}: index: {e}"))?;
        rows.into_iter().map(invocation_from_row).collect()
    }

    /// Artifacts newest first. `Some(session)` → that session's rows;
    /// `descendants` adds every session under it, asked from the agent
    /// supervisor ([`agent::ListAgents`]); when the agent is absent only the
    /// session's own rows are returned. `None` → every session (the
    /// explorer); `descendants` is moot.
    pub async fn list(
        &self,
        session: Option<SessionId>,
        descendants: bool,
    ) -> anyhow::Result<Vec<Artifact>> {
        self.list_page(session, descendants, ListPage::default())
            .await
    }

    /// Keyset-paginated [`State::list`]: applies `page` (`before`, `after`,
    /// `limit`) in SQL over `(created_at DESC, rowid DESC)` and hydrates
    /// `project` only for the returned rows.
    pub async fn list_page(
        &self,
        session: Option<SessionId>,
        descendants: bool,
        page: ListPage,
    ) -> anyhow::Result<Vec<Artifact>> {
        let Some(session) = session else {
            return select(&self.pool, &self.dir, None, page).await;
        };
        let mut sessions = vec![session];
        if descendants
            && let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            && let Ok(tree) = agents.ask(agent::ListAgents { session }).await
        {
            sessions.extend(tree.into_iter().map(|a| a.id));
        }
        select(&self.pool, &self.dir, Some(&sessions), page).await
    }

    /// The record `call_id` names, or `Err` when there is none or its owning
    /// session is gone (asked of the agent supervisor, never `sessions.sqlite`;
    /// design doc 49 §4.3). Orphan rows left by a deletion while this plugin
    /// was disabled are therefore invisible. A private tree's store (no
    /// `owner_lock`) lives exactly as long as the tree, which the supervisor's
    /// durable session list never names: its rows are alive while it is open.
    pub async fn get(&self, call_id: &str) -> Result<Artifact, String> {
        let artifact = self.record(call_id).await?;
        // Note exports (72) are recorded under `EXPORT_SESSION`, which is no chat and never dies.
        if self.owner_lock.is_some()
            && artifact.session != crate::EXPORT_SESSION
            && !search::alive_sessions().await?.contains(&artifact.session)
        {
            return Err(format!("{call_id}: owning session no longer exists"));
        }
        Ok(artifact)
    }

    /// Every retained occurrence whose owning session still exists (plus `EXPORT_SESSION`
    /// note exports), plus nothing else: the search index's source (design doc 49 §3.2).
    fn fetch(&self) -> impl Fn() -> search::Fetch + Send + 'static {
        let pool = self.pool.clone();
        let dir = self.dir.clone();
        move || -> search::Fetch {
            let pool = pool.clone();
            let dir = dir.clone();
            Box::pin(async move {
                let rows = select_records(&pool, &dir, None, ListPage::default())
                    .await
                    .map_err(|e| format!("artifacts unreadable: {e:#}"))?;
                let alive = search::alive_sessions().await?;
                let rows: Vec<search::ArtifactRecord> = rows
                    .into_iter()
                    .filter(|r| {
                        r.artifact.session == crate::EXPORT_SESSION
                            || alive.contains(&r.artifact.session)
                    })
                    .collect();
                Ok(rows)
            })
        }
    }

    /// [`crate::search::SearchArtifacts`]: every occurrence, best field per
    /// record, `indexing` while the first index builds.
    pub async fn search_artifacts(
        &self,
        query: String,
        limit: Option<u32>,
    ) -> Result<::search::SearchPage<search::ArtifactSearchHit>, String> {
        self.search_artifacts_scoped(query, limit, ::search::SearchScope::default())
            .await
    }

    /// [`crate::search::SearchArtifactsScoped`]: resolves each indexed artifact's live
    /// project at query time (so session/doc/notebook project changes never go stale)
    /// and applies `scope` before truncation.
    pub async fn search_artifacts_scoped(
        &self,
        query: String,
        limit: Option<u32>,
        scope: ::search::SearchScope,
    ) -> Result<::search::SearchPage<search::ArtifactSearchHit>, String> {
        ::search::validate_query(&query)?;
        let limit = ::search::limit(limit);
        if query.trim().is_empty() {
            return Ok(::search::SearchPage::ready(Vec::new(), limit));
        }
        let index = match self.search.index(self.fetch()) {
            None => return Ok(::search::SearchPage::indexing()),
            Some(Err(e)) => return Ok(::search::SearchPage::error(e)),
            Some(Ok(index)) => index,
        };
        let (sessions, need_docs, need_notebooks) = index.lookup_inputs();
        let lookup = search::ProjectLookup::fetch_live(sessions, need_docs, need_notebooks).await;
        Ok(self
            .search
            .matched(move || index.search_scoped(&query, limit, &scope, &lookup))
            .await
            .unwrap_or_else(::search::SearchPage::error))
    }

    /// [`crate::search::ReadSearchMatch`]: the winning field of `call_id`
    /// for `query` with up to [`search::CONTEXT_CHARS`] scalars of context,
    /// from the same index a search used. Re-resolves the record first, so a
    /// vanished artifact or dead session is an error, never a sibling version.
    pub async fn read_search_match(
        &self,
        call_id: String,
        query: String,
    ) -> Result<search::ArtifactMatchContext, String> {
        ::search::validate_query(&query)?;
        if query.trim().is_empty() {
            return Err("empty query".into());
        }
        self.get(&call_id).await?;
        let index = self
            .search
            .index(self.fetch())
            .ok_or("artifacts are still indexing; retry shortly")??;
        self.search
            .matched(move || index.read_match(&call_id, &query))
            .await?
    }

    /// [`crate::search::RefreshSearch`]: rebuild on the next query and retry
    /// every failed extraction; successful text stays cached.
    pub fn refresh_search(&self) {
        self.search.refresh();
    }

    /// Copy the blob of `id` to `dest` (parent created). `Err` when `dest`
    /// exists or `id` is unknown.
    pub async fn export(&self, id: &str, dest: &Path) -> Result<PathBuf, String> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT name FROM artifacts WHERE id = ? LIMIT 1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| format!("index: {e}"))?;
        let (name,) = row.ok_or_else(|| format!("{id}: no such artifact"))?;
        if tokio::fs::try_exists(dest).await.unwrap_or(false) {
            return Err(format!("{}: exists", dest.display()));
        }
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        tokio::fs::copy(self.dir.join(blob_name(id, &name)), dest)
            .await
            .map_err(|e| format!("{}: {e}", dest.display()))?;
        Ok(dest.to_path_buf())
    }

    /// Drop every row of `session`, artifacts and app invocations alike, in
    /// one transaction, and its `drafts/<session>/` (150 §D1); the next sweep
    /// collects the blobs. The index is invalidated even when the delete
    /// fails: its builds filter by live sessions, so the dead session's rows
    /// vanish from search anyway.
    pub async fn delete_session(&self, session: SessionId) -> anyhow::Result<()> {
        if let Err(e) = tokio::fs::remove_dir_all(self.drafts_dir(session)).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(target: "artifact", %session, "drafts not removed: {e}");
        }
        let session = session.to_string();
        let deleted = async {
            let mut tx = self.pool.begin().await?;
            sqlx::query("DELETE FROM artifacts WHERE session = ?")
                .bind(&session)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM app_invocations WHERE session = ?")
                .bind(&session)
                .execute(&mut *tx)
                .await?;
            tx.commit().await
        }
        .await;
        self.search.invalidate();
        deleted?;
        Ok(())
    }

    /// Aggregate stored artifact usage grouped by `kind` (deduplicated blob bytes per kind
    /// plus record count) for the `artifacts.storage_stats` RPC method.
    pub async fn storage_stats(&self) -> Result<ArtifactStorageStats, String> {
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT a.kind, \
                    COALESCE((SELECT SUM(b.bytes) FROM \
                        (SELECT id, MAX(bytes) AS bytes FROM artifacts WHERE kind = a.kind GROUP BY id) b), 0) AS total_bytes, \
                    COUNT(*) AS cnt \
             FROM artifacts a \
             GROUP BY a.kind \
             ORDER BY total_bytes DESC, a.kind ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| format!("index: {e}"))?;

        let mut kinds = Vec::with_capacity(rows.len());
        let mut total_bytes: u64 = 0;
        for (kind, bytes, count) in rows {
            let b = u64::try_from(bytes).unwrap_or(0);
            let c = u64::try_from(count).unwrap_or(0);
            total_bytes = total_bytes.saturating_add(b);
            kinds.push(ArtifactKindStorage {
                kind,
                bytes: b,
                count: c,
            });
        }
        Ok(ArtifactStorageStats { kinds, total_bytes })
    }

    /// Delete blobs (and previews, sources) no row references. Returns how
    /// many. Exclusive against `show`/`commit`, whose blobs precede their rows.
    ///
    /// Sidecars prefixed with `<id>.` (including `<blob>.notes.json`, `<blob>.provenance.json`,
    /// `<id>.peaks.json`, `<id>.poster.*`, `<id>.caption.*`, `<id>.compare.*`, `<id>.gallery.*`)
    /// share `stem == <id>` and are kept alive automatically.
    pub async fn sweep(&self) -> anyhow::Result<usize> {
        let _exclusive = self.gate.write().await;
        let ids: Vec<(String,)> = sqlx::query_as("SELECT DISTINCT id FROM artifacts")
            .fetch_all(&self.pool)
            .await?;
        let sources: Vec<(String,)> =
            sqlx::query_as("SELECT DISTINCT source FROM artifacts WHERE source IS NOT NULL")
                .fetch_all(&self.pool)
                .await?;
        let webarchive_live = crate::webarchive::store::live_blob_stems(&self.pool)
            .await
            .unwrap_or_default();
        let live: HashSet<String> = ids
            .into_iter()
            .map(|(id,)| id)
            .chain(sources.into_iter().map(|(s,)| stem(&s).to_owned()))
            .chain(webarchive_live)
            .collect();
        let mut removed = 0;
        let mut rd = tokio::fs::read_dir(&self.dir).await?;
        while let Some(entry) = rd.next_entry().await? {
            let file = entry.file_name();
            let file = file.to_string_lossy();
            if file.starts_with(DB) || !entry.file_type().await?.is_file() {
                continue;
            }
            // No writer runs under the exclusive gate: any `.part` is a crash leftover.
            if file.ends_with(".part") || !live.contains(stem(&file)) {
                tokio::fs::remove_file(entry.path()).await?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Which [`State`] a session's rows and blobs live in (51 §4.5): the durable
/// one for every session except the members of an open private tree, which
/// share their root's in-memory state under its scratch dir. Populated by
/// `TreeOpened`, emptied by `CloseTree`; the actor and the `show` tool hold
/// it together.
pub struct Stores {
    durable: Arc<State>,
    trees: parking_lot::RwLock<Trees>,
}

#[derive(Default)]
struct Trees {
    /// Member → its root's state.
    members: HashMap<SessionId, Arc<State>>,
    /// Root → its state and members, for the close.
    roots: HashMap<SessionId, (Arc<State>, Vec<SessionId>)>,
    /// Members of closed trees: a straggler is refused, never routed to the
    /// durable store.
    closed: HashSet<SessionId>,
}

impl Stores {
    /// Wrap the durable store; private trees register through `TreeOpened`.
    pub fn new(durable: Arc<State>) -> Self {
        Self {
            durable,
            trees: parking_lot::RwLock::default(),
        }
    }

    /// The durable store: the explorer's `List`, search, sweep.
    pub fn durable(&self) -> &Arc<State> {
        &self.durable
    }

    /// The store `session` reads and writes. `Err` for a member of a closed
    /// private tree.
    pub fn state_for(&self, session: SessionId) -> Result<Arc<State>, String> {
        let t = self.trees.read();
        if let Some(s) = t.members.get(&session) {
            return Ok(s.clone());
        }
        if t.closed.contains(&session) {
            return Err(format!("{session}: private session is closed"));
        }
        Ok(self.durable.clone())
    }

    /// The private store of `session`, or `None` when it is not a member of
    /// an open private tree: what a caller whose resources say private must
    /// use, so a tree that has not been announced yet never falls through to
    /// the durable store.
    pub fn private_for(&self, session: SessionId) -> Option<Arc<State>> {
        self.trees.read().members.get(&session).cloned()
    }

    /// What an id-keyed read on behalf of a client may see (51 §4.2): the
    /// durable store, plus `session`'s private store when it is a member of
    /// an open tree. The caller has authorized `session` (the RPC layer's
    /// `authorize`); without one no private record is ever reached. `Err`
    /// for a member of a closed tree.
    pub fn visible(&self, session: Option<SessionId>) -> Result<Vec<Arc<State>>, String> {
        let mut states = vec![self.durable.clone()];
        if let Some(s) = session {
            let state = self.state_for(s)?;
            if !Arc::ptr_eq(&state, &self.durable) {
                states.push(state);
            }
        }
        Ok(states)
    }

    /// Every store, durable first: engine-internal id-keyed lookups (the app
    /// plugin's record and invocations) carry no session and try each. A
    /// client's read goes through [`Self::visible`].
    pub fn all(&self) -> Vec<Arc<State>> {
        let t = self.trees.read();
        std::iter::once(self.durable.clone())
            .chain(t.roots.values().map(|(s, _)| s.clone()))
            .collect()
    }

    /// `TreeOpened`: open the root's private store on first sight and map
    /// every listed session to it. Durable resources are a no-op. Idempotent:
    /// a repeat adds the new members.
    pub async fn open_tree(
        &self,
        root: SessionId,
        sessions: &[SessionId],
        resources: &SessionResources,
    ) -> anyhow::Result<()> {
        if !resources.is_private() {
            return Ok(());
        }
        let existing = self.trees.read().roots.get(&root).map(|(s, _)| s.clone());
        let state = match existing {
            Some(s) => s,
            None => Arc::new(
                State::open_private(
                    &resources.root,
                    self.durable.rt.clone(),
                    self.durable.fonts.clone(),
                )
                .await?,
            ),
        };
        let mut t = self.trees.write();
        let Trees { members, roots, .. } = &mut *t;
        let (state, known) = roots.entry(root).or_insert((state, Vec::new()));
        for &s in std::iter::once(&root).chain(sessions) {
            if !known.contains(&s) {
                known.push(s);
            }
            members.insert(s, state.clone());
        }
        Ok(())
    }

    /// `CloseTree`: for every root in `subtree`, unmap its members (they are
    /// refused from now on), then [`State::close`] its store. Ids that are
    /// not private roots are left alone: a deleted child's rows go with
    /// `SessionDeleted`.
    pub async fn close_tree(&self, subtree: &[SessionId]) -> Result<(), String> {
        let states: Vec<Arc<State>> = {
            let mut t = self.trees.write();
            let mut states = Vec::new();
            for root in subtree {
                let Some((state, known)) = t.roots.remove(root) else {
                    continue;
                };
                state.closing.store(true, Ordering::Release);
                for m in known {
                    t.members.remove(&m);
                    t.closed.insert(m);
                }
                states.push(state);
            }
            states
        };
        let mut errors = Vec::new();
        for state in states {
            if let Err(e) = state.close().await {
                errors.push(format!("{e:#}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

fn stem(file: &str) -> &str {
    file.split('.').next().unwrap_or(file)
}

/// Whether the existing record of a `call_id` is exactly the one being
/// recommitted: same bytes, session, name, kind, title and source sidecar
/// (its own hash, so different binding metadata is a different record).
fn same_record(existing: &Artifact, wanted: &Artifact) -> bool {
    existing.id == wanted.id
        && existing.session == wanted.session
        && existing.name == wanted.name
        && existing.kind == wanted.kind
        && existing.title == wanted.title
        && existing.source == wanted.source
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn open() -> (State, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let state = State::open(dir.path(), rt, Vec::new()).await.unwrap();
        (state, dir)
    }

    /// `show{content}` as the existing tests mean it: the page check off, so a
    /// `FEED` installed by the preview tests never makes these wait for a renderer.
    fn content(name: &str, text: &str) -> ShowArgs {
        ShowArgs {
            content: Some(text.to_owned()),
            name: Some(name.to_owned()),
            check: Some(false),
            ..ShowArgs::default()
        }
    }

    /// `<dir>/drafts/<session>/<file>`.
    fn draft(s: &State, sess: SessionId, file: &str) -> PathBuf {
        s.drafts_dir(sess).join(file)
    }

    /// The one fix line every failure after the draft ends with (150 §D2).
    fn fix_line(path: &Path, name: &str) -> String {
        format!(
            "saved at {p} — fix it with show{{name: \"{name}\", edits: [{{old, new}}]}}, or edit() \
             that file and show{{path: \"{p}\"}}; do not resend the {}",
            if name.ends_with(".html") {
                "page"
            } else {
                "content"
            },
            p = path.display()
        )
    }

    fn by_path(path: PathBuf) -> ShowArgs {
        ShowArgs {
            path: Some(path),
            ..ShowArgs::default()
        }
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    #[tokio::test]
    async fn html_show_inlines_and_counts_images() {
        let (s, d) = open().await;
        let png = d.path().join("chart.png");
        std::fs::write(&png, PNG).unwrap();
        let html = format!(
            "<!doctype html><img src=\"{}\"><style>b{{background:url({})}}</style>\n",
            png.display(),
            png.display()
        );
        let shown = s
            .show(SessionId::new(), "c1".into(), content("chart.html", &html))
            .await
            .unwrap();
        assert_eq!(shown.artifact.kind, Kind::Html);
        assert_eq!(shown.receipt.images, Some(2));
        assert_eq!(shown.receipt.lines, Some(1));
        let stored = std::fs::read_to_string(&shown.artifact.path).unwrap();
        assert_eq!(stored.matches("data:image/png;base64,").count(), 2);
        assert!(!stored.contains(&png.display().to_string()));
        assert_eq!(shown.artifact.bytes as usize, stored.len());
        let line = kind::receipt(&shown.artifact, &shown.receipt);
        assert!(line.contains(" · 2 images inlined)"), "{line}");
        assert!(line.ends_with("never resend the page."), "{line}");
        // A page without local images is stored byte for byte.
        let plain = s
            .show(
                SessionId::new(),
                "c2".into(),
                content("p.html", "<p>hi</p>"),
            )
            .await
            .unwrap();
        assert_eq!(plain.receipt.images, Some(0));
        assert_eq!(std::fs::read(&plain.artifact.path).unwrap(), b"<p>hi</p>");
        assert!(!kind::receipt(&plain.artifact, &plain.receipt).contains("inlined"));
    }

    /// 150 §D1/§D2: the page is saved before the inlining can fail; the error
    /// names the draft and says how to fix it; no blob is written.
    #[tokio::test]
    async fn html_show_fails_listing_missing_images_and_keeps_the_draft() {
        let (s, d) = open().await;
        let sess = SessionId::new();
        let missing = d.path().join("gone.png");
        let secret = d.path().join("token.svg");
        std::fs::write(&secret, b"ghp_notansvg").unwrap();
        let html = format!(
            "<img src=\"{m}\"><img src='{m}'><img src=\"{s}\">",
            m = missing.display(),
            s = secret.display()
        );
        let err = s
            .show(sess, "c1".into(), content("chart.html", &html))
            .await
            .unwrap_err();
        let draft = draft(&s, sess, "chart.html");
        assert_eq!(
            err,
            format!(
                "chart.html: these local images could not be read: {} — use absolute paths to \
                 existing image files, or remove them\n{}",
                missing.display(),
                fix_line(&draft, "chart.html")
            )
        );
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), html);
        // Every path exists but one is not an image: listed once, nothing stored.
        let html = format!("<img src=\"{s}\"><img src=\"{s}\">", s = secret.display());
        let err = s
            .show(sess, "c2".into(), content("chart.html", &html))
            .await
            .unwrap_err();
        assert!(
            err.contains(&format!("could not be read: {} — ", secret.display())),
            "{err}"
        );
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), html);
        assert!(blobs(&s.dir).is_empty());
        assert!(s.list(Some(sess), false).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn height_is_clamped_and_echoed() {
        let (s, _d) = open().await;
        let sess = SessionId::new();
        let show = |call: &str, height| {
            s.show(
                sess,
                call.into(),
                ShowArgs {
                    height,
                    ..content("p.html", "<p>hi</p>")
                },
            )
        };
        let a = show("c1", Some(600)).await.unwrap();
        assert_eq!(a.receipt.height, Some((600, 600)));
        assert!(kind::receipt(&a.artifact, &a.receipt).contains(" · height 600)"));
        let b = show("c2", Some(3000)).await.unwrap();
        assert_eq!(b.receipt.height, Some((3000, 2000)));
        assert!(kind::receipt(&b.artifact, &b.receipt).contains(" · height 3000 → 2000)"));
        let c = show("c3", Some(10)).await.unwrap();
        assert_eq!(c.receipt.height, Some((10, 80)));
        let d = show("c4", None).await.unwrap();
        assert_eq!(d.receipt.height, None);
        assert!(!kind::receipt(&d.artifact, &d.receipt).contains("height"));
    }

    /// The S0 ingest half (120 §9): HTML under a `.pdf` name is a download, never a document.
    #[tokio::test]
    async fn pdf_named_html_bytes_is_a_file() {
        let (s, d) = open().await;
        let sess = SessionId::new();
        let fake = d.path().join("report.pdf");
        std::fs::write(
            &fake,
            b"<!DOCTYPE html><script>fetch('asset://localhost/x')</script>",
        )
        .unwrap();
        let shown = s.show(sess, "c1".into(), by_path(fake)).await.unwrap();
        assert_eq!(shown.artifact.kind, Kind::File);
        assert_eq!(shown.artifact.mime, "application/octet-stream");
        assert_eq!(
            shown.receipt.demoted,
            Some("bytes are not a PDF (no %PDF- header); shown as a downloadable file")
        );
        // A JPEG under a `.png` name stays an image; the mime follows the bytes.
        let jpg = d.path().join("shot.png");
        std::fs::write(&jpg, b"\xff\xd8\xff\xe0JFIF").unwrap();
        let shown = s.show(sess, "c2".into(), by_path(jpg)).await.unwrap();
        assert_eq!(shown.artifact.kind, Kind::Image);
        assert_eq!(shown.artifact.mime, "image/jpeg");
        assert_eq!(shown.receipt.demoted, None);
        // Text under an `.svg` name never reaches the rasterizer.
        let err_free = s
            .show(sess, "c3".into(), content("x.svg", "<html/>"))
            .await
            .unwrap();
        assert_eq!(err_free.artifact.kind, Kind::File);
        // A compiled `.pdf` is never demoted: the markdown source is not the stored bytes.
        let pdf = s
            .show(sess, "c4".into(), content("r.pdf", "# Hi\n"))
            .await
            .unwrap();
        assert_eq!(pdf.artifact.kind, Kind::Pdf);
    }

    /// Files directly in `dir` (not the index, not `drafts/`).
    fn blobs(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.file_type().unwrap().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with(DB))
            .collect();
        v.sort();
        v
    }

    #[tokio::test]
    async fn same_bytes_twice_one_blob_two_versions() {
        let (s, _d) = open().await;
        let sess = SessionId::new();
        let a = s
            .show(sess, "c1".into(), content("notes.md", "# Hello\n\nbody\n"))
            .await
            .unwrap();
        let b = s
            .show(sess, "c2".into(), content("notes.md", "# Hello\n\nbody\n"))
            .await
            .unwrap();
        assert_eq!(a.artifact.id, b.artifact.id);
        assert_eq!((a.artifact.version, b.artifact.version), (1, 2));
        assert_eq!(a.artifact.title, "Hello");
        assert_eq!(a.artifact.kind, Kind::Markdown);
        assert_eq!(a.receipt.lines, Some(3));
        assert_eq!(blobs(&s.dir), [format!("{}.md", a.artifact.id)]);
        let list = s.list(Some(sess), false).await.unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].call_id, "c2");
        assert_eq!(list[0].path, a.artifact.path);
    }

    #[test]
    fn title_prefers_front_matter_then_heading() {
        assert_eq!(
            doc_title("---\ntitle: \"Quarterly summary\"\ntoc: true\n---\n# Executive Overview\n")
                .as_deref(),
            Some("Quarterly summary")
        );
        assert_eq!(
            doc_title("---\ntoc: true\n---\n# Overview\n").as_deref(),
            Some("Overview")
        );
        assert_eq!(doc_title("plain text\n"), None);
    }

    /// Two `show`s of one name in one assistant message run concurrently (the
    /// actor answers `Show` off its mailbox); the version must still be 1 then 2.
    #[tokio::test]
    async fn parallel_shows_of_one_name_get_distinct_versions() {
        let (s, _d) = open().await;
        let sess = SessionId::new();
        let (a, b) = tokio::join!(
            s.show(sess, "c1".into(), content("notes.md", "one\n")),
            s.show(sess, "c2".into(), content("notes.md", "two\n")),
        );
        let mut versions = [a.unwrap().artifact.version, b.unwrap().artifact.version];
        versions.sort_unstable();
        assert_eq!(versions, [1, 2]);
    }

    #[tokio::test]
    async fn validation_errors() {
        let (s, d) = open().await;
        let sess = SessionId::new();
        let err = s
            .show(sess, "c".into(), by_path(d.path().to_path_buf()))
            .await
            .unwrap_err();
        assert!(err.ends_with("not a regular file"), "{err}");
        let err = s
            .show(sess, "c".into(), by_path(d.path().join("nope.txt")))
            .await
            .unwrap_err();
        assert!(
            err.starts_with(&format!("{}: ", d.path().join("nope.txt").display())),
            "{err}"
        );

        let big = d.path().join("big.bin");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(33 * 1024 * 1024)
            .unwrap();
        let err = s
            .show(sess, "c".into(), by_path(big.clone()))
            .await
            .unwrap_err();
        assert_eq!(err, format!("{}: 34.6 MB exceeds 33.6 MB", big.display()));

        // Media kinds (video, audio, image) have NO size cap and stream-ingest cleanly.
        let big_video = d.path().join("big.mov");
        std::fs::File::create(&big_video)
            .unwrap()
            .set_len(33 * 1024 * 1024)
            .unwrap();
        let streamed = s
            .show(SessionId::new(), "c-big-mov".into(), by_path(big_video))
            .await
            .unwrap();
        assert_eq!(streamed.artifact.kind, Kind::Video);
        assert_eq!(streamed.artifact.bytes, 33 * 1024 * 1024);

        // 150 §D1: nameless content is still saved, and the error says how to publish it.
        let mut args = content("x.txt", "hi");
        args.name = None;
        let saved = draft(&s, sess, &format!("draft-{}.txt", &sha16(b"hi")[..8]));
        assert_eq!(
            s.show(sess, "c".into(), args).await.unwrap_err(),
            format!(
                "content requires name with an extension — saved at {p}; publish it with \
                 show{{path: \"{p}\", name: \"<name with extension>\"}}",
                p = saved.display()
            )
        );
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "hi");
        assert!(s.list(Some(sess), false).await.unwrap().is_empty());
    }

    /// 150 §D1/§D2: a successful `show{content}` leaves the draft equal to the
    /// source and the receipt names it; `show{path}` names the path and
    /// refreshes the draft; binary kinds name nothing.
    #[tokio::test]
    async fn show_names_the_editable_file() {
        let (s, d) = open().await;
        let sess = SessionId::new();
        let shown = s
            .show(sess, "c1".into(), content("notes.md", "# Hi\n\nbody\n"))
            .await
            .unwrap();
        let draft = draft(&s, sess, "notes.md");
        assert_eq!(shown.receipt.file.as_deref(), Some(draft.as_path()));
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "# Hi\n\nbody\n");
        let line = kind::receipt(&shown.artifact, &shown.receipt);
        assert!(
            line.ends_with(&format!(" · file {}", draft.display())),
            "{line}"
        );

        let file = d.path().join("plan.md");
        std::fs::write(&file, "plan\n").unwrap();
        let shown = s
            .show(sess, "c2".into(), by_path(file.clone()))
            .await
            .unwrap();
        assert_eq!(shown.receipt.file.as_deref(), Some(file.as_path()));
        let plan = self::draft(&s, sess, "plan.md");
        assert_eq!(std::fs::read_to_string(&plan).unwrap(), "plan\n");
        // Showing the draft itself refreshes nothing and names the draft.
        let shown = s
            .show(sess, "c3".into(), by_path(plan.clone()))
            .await
            .unwrap();
        assert_eq!(shown.receipt.file.as_deref(), Some(plan.as_path()));

        let png = d.path().join("shot.png");
        std::fs::write(&png, PNG).unwrap();
        let shown = s.show(sess, "c4".into(), by_path(png)).await.unwrap();
        assert_eq!(shown.receipt.file, None);
        assert!(!kind::receipt(&shown.artifact, &shown.receipt).contains(" · file "));
    }

    /// 150 §D5: `show{name, edits}` — draft base, version base, every refusal.
    #[tokio::test]
    async fn edits_make_a_new_version_or_change_nothing() {
        let (s, d) = open().await;
        let sess = SessionId::new();
        let edits = |name: &str, list: Vec<(&str, &str, Option<bool>)>| ShowArgs {
            name: Some(name.to_owned()),
            edits: Some(
                list.into_iter()
                    .map(|(old, new, all)| crate::tools::ShowEdit {
                        old: old.into(),
                        new: new.into(),
                        all,
                    })
                    .collect(),
            ),
            check: Some(false),
            ..ShowArgs::default()
        };
        s.show(sess, "c1".into(), content("a.md", "hello world\nx x\n"))
            .await
            .unwrap();
        let v2 = s
            .show(
                sess,
                "c2".into(),
                edits(
                    "a.md",
                    vec![("world", "there", None), ("x", "y", Some(true))],
                ),
            )
            .await
            .unwrap();
        assert_eq!(v2.artifact.version, 2);
        assert_eq!(v2.receipt.edits, Some(2));
        let draft = draft(&s, sess, "a.md");
        assert_eq!(v2.receipt.file.as_deref(), Some(draft.as_path()));
        assert_eq!(
            std::fs::read_to_string(&v2.artifact.path).unwrap(),
            "hello there\ny y\n"
        );
        assert_eq!(
            std::fs::read_to_string(&draft).unwrap(),
            "hello there\ny y\n"
        );
        let line = kind::receipt(&v2.artifact, &v2.receipt);
        assert!(line.starts_with("shown a.md (v2 · "), "{line}");
        assert!(line.contains(" · 2 edits applied)"), "{line}");

        // Empty edits republish the draft unchanged.
        let v3 = s
            .show(sess, "c3".into(), edits("a.md", vec![]))
            .await
            .unwrap();
        assert_eq!(
            (v3.artifact.version, v3.artifact.id.as_str()),
            (3, v2.artifact.id.as_str())
        );
        assert!(!kind::receipt(&v3.artifact, &v3.receipt).contains("applied"));

        // Failures: nothing written, the edit named.
        let before = std::fs::read_to_string(&draft).unwrap();
        for (list, want) in [
            (
                vec![("nope", "x", None)],
                "a.md: edit 1 of 1: old not found",
            ),
            (
                vec![("there", "here", None), ("y", "z", None)],
                "a.md: edit 2 of 2: old found 2 times — add context or pass all: true",
            ),
            (vec![("", "x", None)], "a.md: edit 1 of 1: old is empty"),
        ] {
            assert_eq!(
                s.show(sess, "cx".into(), edits("a.md", list))
                    .await
                    .unwrap_err(),
                want
            );
        }
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), before);
        assert_eq!(s.list(Some(sess), false).await.unwrap().len(), 3);
        assert_eq!(
            s.show(sess, "cx".into(), edits("nope.md", vec![]))
                .await
                .unwrap_err(),
            "nope.md: no draft or version of nope.md in this session"
        );
        let mut both = edits("a.md", vec![]);
        both.content = Some("x".into());
        assert_eq!(
            s.show(sess, "cx".into(), both).await.unwrap_err(),
            "pass one of path, paths, content or edits"
        );
        let mut both = edits("a.md", vec![]);
        both.path = Some(d.path().join("a.md"));
        assert_eq!(
            s.show(sess, "cx".into(), both).await.unwrap_err(),
            "pass one of path, paths, content or edits"
        );
        let mut nameless = edits("a.md", vec![]);
        nameless.name = None;
        assert_eq!(
            s.show(sess, "cx".into(), nameless).await.unwrap_err(),
            "edits require name"
        );

        // No draft: the latest version's blob is the base (HTML: inlined already).
        let png = d.path().join("i.png");
        std::fs::write(&png, PNG).unwrap();
        s.show(
            sess,
            "h1".into(),
            content(
                "p.html",
                &format!("<img src=\"{}\"><b>a</b>", png.display()),
            ),
        )
        .await
        .unwrap();
        std::fs::remove_file(self::draft(&s, sess, "p.html")).unwrap();
        let h2 = s
            .show(
                sess,
                "h2".into(),
                edits("p.html", vec![("<b>a</b>", "<b>b</b>", None)]),
            )
            .await
            .unwrap();
        assert!(h2.receipt.base_inlined);
        let text = std::fs::read_to_string(&h2.artifact.path).unwrap();
        assert!(text.contains("data:image/png;base64,") && text.ends_with("<b>b</b>"));
        assert!(kind::receipt(&h2.artifact, &h2.receipt).contains("images already inlined"));
        // The png shown as a picture is not editable text.
        s.show(sess, "i1".into(), by_path(png)).await.unwrap();
        assert_eq!(
            s.show(sess, "cx".into(), edits("i.png", vec![]))
                .await
                .unwrap_err(),
            "i.png: edits apply to text artifacts only"
        );
    }

    /// 150 §D1: a `name` that is not a plain basename never leaves `drafts/<session>/`.
    #[tokio::test]
    async fn draft_names_never_escape_the_drafts_dir() {
        let (s, d) = open().await;
        let sess = SessionId::new();
        let names = [
            "../../evil.html",
            "a/b.html",
            ".hidden.html",
            "..",
            "x",
            // Windows: a drive-relative prefix, an NTFS stream, device stems, trailing dot.
            "C:evil.html",
            "x.html:stream",
            "nul.html",
            "Com1.txt",
            "trail.html.",
            "a<b>.html",
            "tab\t.html",
        ];
        for (i, name) in names.into_iter().enumerate() {
            let text = format!("<p>{i}</p>");
            let r = s.show(sess, format!("c{i}"), content(name, &text)).await;
            let ext = kind::ext(name)
                .filter(|e| !e.is_empty() && e.bytes().all(|b| b.is_ascii_alphanumeric()))
                .unwrap_or_else(|| "txt".to_owned());
            let expected = s
                .drafts_dir(sess)
                .join(format!("draft-{}.{ext}", &sha16(text.as_bytes())[..8]));
            assert_eq!(std::fs::read_to_string(&expected).unwrap(), text, "{name}");
            if kind::ext(name).is_some() {
                let shown = r.unwrap();
                // A download (`x.html:stream`, `trail.html.` have no text kind) names no file.
                let want = (shown.artifact.kind != Kind::File).then_some(expected.as_path());
                assert_eq!(shown.receipt.file.as_deref(), want, "{name}");
            } else {
                assert!(r.unwrap_err().contains("saved at "));
            }
        }
        for stray in [
            "evil.html",
            "b.html",
            ".hidden.html",
            "x",
            "C:evil.html",
            "nul.html",
            "Com1.txt",
        ] {
            assert!(!d.path().join(stray).exists(), "{stray}");
            assert!(!s.dir.join(stray).exists(), "{stray}");
            assert!(!s.drafts_dir(sess).join(stray).exists(), "{stray}");
        }
        assert!(!d.path().parent().unwrap().join("evil.html").exists());
        let written: Vec<String> = std::fs::read_dir(s.drafts_dir(sess))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(written.len(), names.len());
        assert!(
            written.iter().all(|n| n.starts_with("draft-")),
            "{written:?}"
        );
    }

    /// 150 §D1 (R1): a draft name must be a plain basename on every platform, Windows included.
    #[test]
    fn safe_draft_names_reject_unsafe_on_every_platform() {
        for ok in [
            "report.html",
            "a b.md",
            "console.txt",
            "COM10.txt",
            "lpt.txt",
            "nulx.md",
        ] {
            assert_eq!(safe_draft_name(ok), Some(ok));
        }
        let long = "x".repeat(201);
        for bad in [
            "",
            long.as_str(),
            ".hidden.html",
            "..",
            "a/b.html",
            "a\\b.html",
            "a\0.html",
            "C:evil.html",
            "x.html:stream",
            "a<b.html",
            "a>b.html",
            "a\"b.html",
            "a|b.html",
            "a?b.html",
            "a*b.html",
            "tab\t.html",
            "del\u{7f}.html",
            "trail.",
            "trail ",
            "CON",
            "con",
            "nul.html",
            "Com1.txt",
            "LPT9.md",
            "aux.pdf",
            "PRN",
        ] {
            assert_eq!(safe_draft_name(bad), None, "{bad:?}");
        }
    }

    /// 150 §D1b: a markdown file under a `.pdf` name is compiled like `content`.
    #[tokio::test]
    async fn path_of_markdown_source_compiles_to_pdf() {
        let (s, d) = open().await;
        let sess = SessionId::new();
        let src = d.path().join("r.md");
        std::fs::write(&src, "# Hi\n\nbody\n").unwrap();
        let shown = s
            .show(
                sess,
                "c1".into(),
                ShowArgs {
                    name: Some("r.pdf".into()),
                    ..by_path(src.clone())
                },
            )
            .await
            .unwrap();
        assert_eq!(shown.artifact.kind, Kind::Pdf);
        assert_eq!(shown.artifact.pages, Some(1));
        assert_eq!(shown.artifact.title, "Hi");
        assert_eq!(shown.artifact.origin.as_deref(), Some(src.as_path()));
        assert!(shown.artifact.source.is_some());
        assert_eq!(shown.receipt.file.as_deref(), Some(src.as_path()));
        // The draft for the name holds the source, so `edits` can follow.
        let pdf_draft = draft(&s, sess, "r.pdf.md");
        assert_eq!(
            std::fs::read_to_string(&pdf_draft).unwrap(),
            "# Hi\n\nbody\n"
        );
        let v2 = s
            .show(
                sess,
                "c2".into(),
                ShowArgs {
                    name: Some("r.pdf".into()),
                    edits: Some(vec![crate::tools::ShowEdit {
                        old: "body".into(),
                        new: "text".into(),
                        all: None,
                    }]),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(v2.artifact.version, 2);
        assert_eq!(
            std::fs::read_to_string(&pdf_draft).unwrap(),
            "# Hi\n\ntext\n"
        );
        assert_eq!(v2.receipt.file.as_deref(), Some(pdf_draft.as_path()));
        // A failed compile still names the draft, with the PDF publish form.
        let err = s
            .show(
                sess,
                "c3".into(),
                ShowArgs {
                    name: Some("t.pdf".into()),
                    source: Some(Source::Typst),
                    ..content("t.pdf", "#let x = \n")
                },
            )
            .await
            .unwrap_err();
        let t = draft(&s, sess, "t.pdf.typ");
        assert!(err.starts_with("t.pdf: compile failed\n"), "{err}");
        assert!(
            err.ends_with(&format!(
                "saved at {p} — fix it with show{{name: \"t.pdf\", edits: [{{old, new}}]}}, or \
                 edit() that file and show{{path: \"{p}\", name: \"t.pdf\"}}; do not resend the \
                 content",
                p = t.display()
            )),
            "{err}"
        );
        // A real PDF under the name is shown as today, nothing compiled.
        let real = d.path().join("real.pdf");
        std::fs::write(&real, b"%PDF-1.4\n%%EOF\n").unwrap();
        let shown = s.show(sess, "c4".into(), by_path(real)).await.unwrap();
        assert_eq!(shown.artifact.kind, Kind::Pdf);
        assert_eq!(shown.artifact.source, None);
        assert_eq!(shown.receipt.file, None);
    }

    #[tokio::test]
    async fn delete_session_removes_its_drafts() {
        let (s, _d) = open().await;
        let sess = SessionId::new();
        s.show(sess, "c1".into(), content("a.md", "a\n"))
            .await
            .unwrap();
        assert!(s.drafts_dir(sess).exists());
        s.delete_session(sess).await.unwrap();
        assert!(!s.drafts_dir(sess).exists());
    }

    #[test]
    fn apply_edits_is_exact_and_ordered() {
        let e = |old: &str, new: &str, all: Option<bool>| crate::tools::ShowEdit {
            old: old.into(),
            new: new.into(),
            all,
        };
        assert_eq!(
            apply_edits(
                "a b a".into(),
                &[e("a", "c", Some(true)), e("c b", "d", None)]
            )
            .unwrap(),
            "d c"
        );
        assert_eq!(
            apply_edits("a b a".into(), &[e("a", "c", None)]).unwrap_err(),
            "edit 1 of 1: old found 2 times — add context or pass all: true"
        );
        assert_eq!(
            apply_edits("a".into(), &[e("a", "b", None), e("a", "c", None)]).unwrap_err(),
            "edit 2 of 2: old not found"
        );
        assert_eq!(apply_edits("a".into(), &[]).unwrap(), "a");
        assert_eq!(draft_file(Some("r.pdf"), Source::Typst, b""), "r.pdf.typ");
        assert_eq!(draft_file(Some("r.pdf"), Source::Markdown, b""), "r.pdf.md");
        assert_eq!(
            draft_file(None, Source::Markdown, b"hi"),
            format!("draft-{}.txt", &sha16(b"hi")[..8])
        );
        assert_eq!(
            draft_file(Some("a/b.csv"), Source::Markdown, b"hi"),
            format!("draft-{}.csv", &sha16(b"hi")[..8])
        );
    }

    #[tokio::test]
    async fn sweep_and_delete_session() {
        let (s, d) = open().await;
        let sess = SessionId::new();
        let kept = s
            .show(sess, "c1".into(), content("data.csv", "a,b\n1,2\n3,4\n"))
            .await
            .unwrap();
        assert_eq!(kept.receipt.table, Some((2, 2)));
        std::fs::write(s.dir.join("deadbeefdeadbeef.txt"), b"orphan").unwrap();
        assert_eq!(s.sweep().await.unwrap(), 1);
        assert_eq!(blobs(&s.dir), [format!("{}.csv", kept.artifact.id)]);

        let file = d.path().join("shot.png");
        std::fs::write(&file, PNG).unwrap();
        let shot = s
            .show(sess, "c2".into(), by_path(file.clone()))
            .await
            .unwrap();
        assert_eq!(shot.artifact.origin.as_deref(), Some(file.as_path()));
        assert_eq!(shot.artifact.kind, Kind::Image);

        let out = d.path().join("out").join("data.csv");
        assert_eq!(s.export(&kept.artifact.id, &out).await.unwrap(), out);
        assert_eq!(std::fs::read(&out).unwrap(), b"a,b\n1,2\n3,4\n");
        assert_eq!(
            s.export(&kept.artifact.id, &out).await.unwrap_err(),
            format!("{}: exists", out.display())
        );

        s.delete_session(sess).await.unwrap();
        assert!(s.list(Some(sess), false).await.unwrap().is_empty());
        assert_eq!(s.sweep().await.unwrap(), 2);
        assert!(blobs(&s.dir).is_empty());
    }

    fn app(sess: SessionId, call_id: &str, src: &str, base: Option<&str>) -> Commit {
        Commit {
            session: sess,
            call_id: call_id.into(),
            name: "panel.openui".into(),
            title: "Panel".into(),
            kind: Kind::App,
            bytes: src.as_bytes().to_vec(),
            source: Some(("app.json".into(), br#"{"library_hash":"h1"}"#.to_vec())),
            expected_base: base.map(str::to_owned),
        }
    }

    /// Ordinary `show` of a `.openui` file is inert text: only `Commit` makes
    /// an active app.
    #[tokio::test]
    async fn show_openui_is_inert_text() {
        let (s, _d) = open().await;
        let shown = s
            .show(
                SessionId::new(),
                "c1".into(),
                content("panel.openui", "root = TextContent(\"hi\")\n"),
            )
            .await
            .unwrap();
        assert_eq!(shown.artifact.kind, Kind::Text);
        assert_eq!(shown.artifact.mime, "text/plain");
        assert_eq!(shown.receipt.lines, Some(1));
    }

    /// A shown archive gets a `<blob>.listing.json` sidecar the sweep keeps;
    /// a corrupt one is still an `Archive` record, just without a listing.
    #[tokio::test]
    async fn show_archive_writes_listing_sidecar() {
        let (s, d) = open().await;
        let sess = SessionId::new();
        let file = d.path().join("src.tar.gz");
        std::fs::write(
            &file,
            crate::archive::tests::tar_gz_fixture(&[("src/main.rs", b"fn main() {}")]),
        )
        .unwrap();
        let shown = s.show(sess, "c1".into(), by_path(file)).await.unwrap();
        assert_eq!(shown.artifact.kind, Kind::Archive);
        assert_eq!(shown.artifact.mime, "application/gzip");
        assert_eq!(shown.receipt.files, Some(1));
        assert_eq!(
            kind::receipt(&shown.artifact, &shown.receipt),
            format!(
                "shown src.tar.gz (v1 · 1 files · {})",
                platform::fmt::bytes(shown.artifact.bytes)
            )
        );
        let listing = archive::read_listing(&shown.artifact.path).await.unwrap();
        assert_eq!(listing.entries[0].path, "src/main.rs");
        assert_eq!(s.sweep().await.unwrap(), 0);
        assert!(archive::sidecar(&shown.artifact.path).exists());

        let bad = s
            .show(sess, "c2".into(), content("bad.zip", "not a zip"))
            .await
            .unwrap();
        assert_eq!(bad.artifact.kind, Kind::Archive);
        assert_eq!(bad.receipt.files, None);
        assert!(archive::read_listing(&bad.artifact.path).await.is_err());
    }

    /// A raster no web view draws (a TIFF) is an `Image` record of the source
    /// whose card draws a decoded `<id>.preview.png`; a `.tif` that is not one
    /// is a download.
    #[tokio::test]
    async fn show_tiff_draws_a_png_preview() {
        use imagecodecs::image::{DynamicImage, ImageFormat, RgbImage};
        let (s, d) = open().await;
        let sess = SessionId::new();
        let file = d.path().join("scan.tif");
        let mut tif = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(RgbImage::from_fn(64, 48, |x, y| {
            imagecodecs::image::Rgb([x as u8, y as u8, 9])
        }))
        .write_to(&mut tif, ImageFormat::Tiff)
        .unwrap();
        std::fs::write(&file, tif.get_ref()).unwrap();
        let shown = s.show(sess, "c1".into(), by_path(file)).await.unwrap();
        assert_eq!(shown.artifact.kind, Kind::Image);
        assert_eq!(shown.artifact.mime, "image/tiff");
        assert_eq!(shown.receipt.dims, Some((64, 48)));
        let preview = shown.artifact.preview.clone().expect("preview png");
        assert_eq!(
            imagecodecs::image::image_dimensions(&preview).unwrap(),
            (64, 48)
        );
        let media = shown.artifact.media.clone().expect("media meta");
        assert_eq!(media.path, preview);
        assert_eq!(media.mime, "image/png");

        let fake = d.path().join("fake.tif");
        std::fs::write(&fake, b"not a tiff at all").unwrap();
        let shown = s.show(sess, "c2".into(), by_path(fake)).await.unwrap();
        assert_eq!(shown.artifact.kind, Kind::File);
    }

    /// One blob, one metadata sidecar, two records with their own sessions.
    #[tokio::test]
    async fn commit_same_bytes_two_sessions_one_blob_two_records() {
        let (s, _d) = open().await;
        let (s1, s2) = (SessionId::new(), SessionId::new());
        // Concurrent: both write the same blob and sidecar; each renames its
        // own temp file, neither clobbers the other.
        let (a, b) = tokio::join!(
            s.commit(app(s1, "c1", "root = X\n", None)),
            s.commit(app(s2, "c2", "root = X\n", None)),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.id, b.id);
        assert_eq!((a.version, b.version), (1, 1));
        assert_eq!((a.session, b.session), (s1, s2));
        assert_eq!(a.kind, Kind::App);
        assert_eq!(a.mime, "text/x-openui");
        assert_eq!(a.path.extension().unwrap(), "openui");
        let src = a.source.clone().unwrap();
        assert!(
            src.to_string_lossy().ends_with(".app.json"),
            "{}",
            src.display()
        );
        assert_ne!(
            src.file_name().unwrap().to_string_lossy(),
            format!("{}.app.json", a.id),
            "sidecar is keyed by its own hash, not the UI hash"
        );
        assert_eq!(std::fs::read(&src).unwrap(), br#"{"library_hash":"h1"}"#);
        assert_eq!(blobs(&s.dir).len(), 2);
        assert_eq!(s.record("c2").await.unwrap().session, s2);
        assert_eq!(
            s.record("nope").await.unwrap_err(),
            "nope: no such artifact"
        );

        // A record is immutable: the exact same commit is idempotent, any
        // other content/session under a recorded call_id is refused.
        let again = s.commit(app(s1, "c1", "root = X\n", None)).await.unwrap();
        assert_eq!((again.version, again.created_at), (a.version, a.created_at));
        assert_eq!(s.list(Some(s1), false).await.unwrap().len(), 1);
        assert_eq!(
            s.commit(app(s1, "c1", "root = Y\n", None))
                .await
                .unwrap_err(),
            CommitError::Other("panel.openui: c1 already records a different artifact".into())
        );
        assert!(s.commit(app(s2, "c1", "root = X\n", None)).await.is_err());
        // Same UI bytes, different binding metadata: a different record.
        let mut rebound = app(s1, "c1", "root = X\n", None);
        rebound.source = Some(("app.json".into(), br#"{"library_hash":"h9"}"#.to_vec()));
        assert!(s.commit(rebound).await.is_err());
        let mut retitled = app(s1, "c1", "root = X\n", None);
        retitled.title = "Other".into();
        assert!(s.commit(retitled).await.is_err());
        // Ordinary `show` cannot overwrite a committed app under its call id
        // (the draft is still saved, so the error ends with the fix line).
        let err = s
            .show(s1, "c1".into(), content("panel.openui", "root = Z\n"))
            .await
            .unwrap_err();
        assert!(
            err.starts_with("panel.openui: call c1 already recorded\nsaved at "),
            "{err}"
        );
        let kept = s.record("c1").await.unwrap();
        assert_eq!((kept.id.as_str(), kept.kind), (a.id.as_str(), Kind::App));
        assert_eq!(s.list(Some(s1), false).await.unwrap().len(), 1);
    }

    /// Two patches against one base race: exactly one lands as v2, the other
    /// gets a conflict naming the winner; a stale base afterwards also conflicts;
    /// unconditional replacement still appends.
    #[tokio::test]
    async fn commit_cas_race_loses_no_patch() {
        let (s, _d) = open().await;
        let sess = SessionId::new();
        s.commit(app(sess, "c1", "root = A\n", None)).await.unwrap();
        let (x, y) = tokio::join!(
            s.commit(app(sess, "c2", "root = B\n", Some("c1"))),
            s.commit(app(sess, "c3", "root = C\n", Some("c1"))),
        );
        let (won, lost) = match (x, y) {
            (Ok(w), Err(l)) | (Err(l), Ok(w)) => (w, l),
            other => panic!("expected one winner: {other:?}"),
        };
        assert_eq!(won.version, 2);
        assert_eq!(
            lost,
            CommitError::Conflict {
                latest: Some(won.call_id.clone())
            }
        );
        assert_eq!(
            s.commit(app(sess, "c4", "root = D\n", Some("c1")))
                .await
                .unwrap_err(),
            CommitError::Conflict {
                latest: Some(won.call_id.clone())
            }
        );
        assert_eq!(
            s.commit(app(sess, "c5", "root = E\n", Some("zzz")))
                .await
                .unwrap_err(),
            CommitError::Conflict {
                latest: Some(won.call_id.clone())
            }
        );
        assert_eq!(
            s.commit(app(SessionId::new(), "c6", "root = F\n", Some("c1")))
                .await
                .unwrap_err(),
            CommitError::Conflict { latest: None }
        );
        let full = s.commit(app(sess, "c7", "root = G\n", None)).await.unwrap();
        assert_eq!(full.version, 3);
        let list = s.list(Some(sess), false).await.unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].call_id, "c7");
    }

    /// Two identical retries of one patch race past the pre-check: the loser
    /// inserts zero rows (the winner moved `latest` past the base) yet the
    /// record it asked for exists exactly, so both answer that one record;
    /// a genuinely different patch against the same base still conflicts.
    #[tokio::test]
    async fn commit_identical_retries_share_one_record() {
        let (s, _d) = open().await;
        let sess = SessionId::new();
        s.commit(app(sess, "c1", "root = A\n", None)).await.unwrap();
        let (x, y) = tokio::join!(
            s.commit(app(sess, "c2", "root = B\n", Some("c1"))),
            s.commit(app(sess, "c2", "root = B\n", Some("c1"))),
        );
        let (x, y) = (x.unwrap(), y.unwrap());
        assert_eq!((x.call_id.as_str(), x.version), ("c2", 2));
        assert_eq!((x.id, x.created_at), (y.id, y.created_at));
        assert_eq!(s.list(Some(sess), false).await.unwrap().len(), 2);
        assert_eq!(
            s.commit(app(sess, "c3", "root = C\n", Some("c1")))
                .await
                .unwrap_err(),
            CommitError::Conflict {
                latest: Some("c2".into())
            }
        );
        // Same call id, other content, stale base: refused as a record clash,
        // never reported as a version conflict.
        assert_eq!(
            s.commit(app(sess, "c2", "root = Z\n", Some("c1")))
                .await
                .unwrap_err(),
            CommitError::Other("panel.openui: c2 already records a different artifact".into())
        );
    }

    /// A second opener of one data dir (another harness, a `t --acp`) must
    /// not void the first one's in-flight calls: only rows whose owner's lock
    /// is free become `unknown`; live owners still complete theirs.
    #[tokio::test]
    async fn second_open_keeps_live_owner_invocations_running() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let a = State::open(dir.path(), rt.clone(), Vec::new())
            .await
            .unwrap();
        let sess = SessionId::new();
        let args = serde_json::json!({"name": "portal-web"});
        a.commit(app(sess, "rec", "root = X\n", None))
            .await
            .unwrap();
        assert_eq!(
            a.claim(press(sess, "r1", args.clone())).await.unwrap(),
            Claim::New
        );

        let b = State::open(dir.path(), rt.clone(), Vec::new())
            .await
            .unwrap();
        assert_eq!(
            b.invocation("r1").await.unwrap().unwrap().status,
            InvocationStatus::Running
        );
        // The other opener sees the same row, does not dispatch again.
        assert!(matches!(
            b.claim(press(sess, "r1", args.clone())).await.unwrap(),
            Claim::Existing(_)
        ));
        a.complete(CompleteInvocation {
            request_id: "r1".into(),
            ok: true,
            result: Some(serde_json::json!({"message": "synced"})),
        })
        .await
        .unwrap();
        assert_eq!(
            b.invocation("r1").await.unwrap().unwrap().status,
            InvocationStatus::Succeeded
        );

        // `a` dies with r2 running, `b` lives with r3 running: a third opener
        // recovers exactly r2.
        assert_eq!(
            a.claim(press(sess, "r2", args.clone())).await.unwrap(),
            Claim::New
        );
        assert_eq!(
            b.claim(press(sess, "r3", args.clone())).await.unwrap(),
            Claim::New
        );
        drop(a);
        let c = State::open(dir.path(), rt, Vec::new()).await.unwrap();
        assert_eq!(
            c.invocation("r2").await.unwrap().unwrap().status,
            InvocationStatus::Unknown
        );
        assert_eq!(
            c.invocation("r3").await.unwrap().unwrap().status,
            InvocationStatus::Running
        );
        b.complete(CompleteInvocation {
            request_id: "r3".into(),
            ok: false,
            result: None,
        })
        .await
        .unwrap();
        assert_eq!(
            c.invocation("r3").await.unwrap().unwrap().status,
            InvocationStatus::Failed
        );
        // The dead owner's lock file is gone; the two live ones remain.
        let owners: Vec<_> = std::fs::read_dir(dir.path().join(OWNERS))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(owners.len(), 2, "{owners:?}");
    }

    #[tokio::test]
    async fn commit_validation() {
        let (s, _d) = open().await;
        let sess = SessionId::new();
        let mut m = app(sess, "c1", "x", None);
        m.name = "noext".into();
        assert_eq!(
            s.commit(m).await.unwrap_err(),
            CommitError::Other("noext: name needs an extension".into())
        );
        let mut m = app(sess, "c1", "x", None);
        m.source = Some(("../evil".into(), Vec::new()));
        assert!(
            matches!(s.commit(m).await.unwrap_err(), CommitError::Other(e) if e.contains("suffix"))
        );
        let mut m = app(sess, "c1", "x", None);
        m.bytes = vec![0; 33 * 1024 * 1024];
        assert_eq!(
            s.commit(m).await.unwrap_err(),
            CommitError::Other("panel.openui: 34.6 MB exceeds 33.6 MB".into())
        );
        assert!(s.list(Some(sess), false).await.unwrap().is_empty());
        assert!(blobs(&s.dir).is_empty());
    }

    fn press(sess: SessionId, request_id: &str, args: serde_json::Value) -> ClaimInvocation {
        ClaimInvocation {
            request_id: request_id.into(),
            session: sess,
            record_call_id: "rec".into(),
            statement_id: "syncResult".into(),
            action_id: Some("act1".into()),
            tool: "argo_sync".into(),
            args,
        }
    }

    #[test]
    fn args_hash_is_canonical() {
        let a = args_hash(&serde_json::json!({"a": 1, "b": [1, {"y": 2, "x": 1}]}));
        let b = args_hash(&serde_json::json!({"b": [1, {"x": 1, "y": 2}], "a": 1}));
        assert_eq!(a, b);
        assert_ne!(
            a,
            args_hash(&serde_json::json!({"a": 2, "b": [1, {"x": 1, "y": 2}]}))
        );
    }

    /// Same id + same input → the stored row; same id + other input → conflict;
    /// completion is once; a running row survives a restart as `unknown`;
    /// session deletion purges.
    #[tokio::test]
    async fn invocation_claim_idempotent_conflict_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let s = State::open(dir.path(), rt.clone(), Vec::new())
            .await
            .unwrap();
        let sess = SessionId::new();
        let args = serde_json::json!({"name": "portal-web"});

        // No app record yet: nothing to bind to.
        assert!(
            s.claim(press(sess, "r0", args.clone()))
                .await
                .unwrap_err()
                .ends_with("rec is not an app record of this session")
        );
        s.show(sess, "rec".into(), content("panel.openui", "root = X\n"))
            .await
            .unwrap();
        // An inert shown `.openui` is not an app record either.
        assert!(s.claim(press(sess, "r0", args.clone())).await.is_err());
        s.delete_session(sess).await.unwrap();
        s.commit(app(sess, "rec", "root = X\n", None))
            .await
            .unwrap();
        // Another session cannot bind to this session's record.
        assert!(
            s.claim(press(SessionId::new(), "r0", args.clone()))
                .await
                .is_err()
        );

        assert_eq!(
            s.claim(press(sess, "r1", args.clone())).await.unwrap(),
            Claim::New
        );
        let Claim::Existing(row) = s.claim(press(sess, "r1", args.clone())).await.unwrap() else {
            panic!("repeat must return the stored row");
        };
        assert_eq!(row.status, InvocationStatus::Running);
        assert_eq!(row.args_hash, args_hash(&args));
        assert_eq!(row.tool, "argo_sync");
        assert_eq!(
            s.claim(press(sess, "r1", serde_json::json!({"name": "portal-api"})))
                .await
                .unwrap(),
            Claim::Conflict
        );
        assert_eq!(
            s.claim(press(SessionId::new(), "r1", args.clone()))
                .await
                .unwrap(),
            Claim::Conflict
        );

        s.complete(CompleteInvocation {
            request_id: "r1".into(),
            ok: true,
            result: Some(serde_json::json!({"message": "synced"})),
        })
        .await
        .unwrap();
        let done = s.invocation("r1").await.unwrap().unwrap();
        assert_eq!(done.status, InvocationStatus::Succeeded);
        assert_eq!(done.result, Some(serde_json::json!({"message": "synced"})));
        assert!(done.finished_at.is_some());
        assert!(
            s.complete(CompleteInvocation {
                request_id: "r1".into(),
                ok: false,
                result: None,
            })
            .await
            .unwrap_err()
            .ends_with("not a running invocation")
        );
        let Claim::Existing(again) = s.claim(press(sess, "r1", args.clone())).await.unwrap() else {
            panic!("completed row must be returned, not re-run");
        };
        assert_eq!(again.status, InvocationStatus::Succeeded);

        assert_eq!(
            s.claim(press(sess, "r2", args.clone())).await.unwrap(),
            Claim::New
        );
        s.complete(CompleteInvocation {
            request_id: "r2".into(),
            ok: false,
            result: Some(serde_json::Value::String("x".repeat(MAX_INVOCATION_RESULT))),
        })
        .await
        .unwrap();
        let big = s.invocation("r2").await.unwrap().unwrap();
        assert_eq!(big.status, InvocationStatus::Failed);
        assert!(big.result.unwrap().get("omitted").is_some());

        assert_eq!(
            s.claim(press(sess, "r3", args.clone())).await.unwrap(),
            Claim::New
        );
        drop(s);
        let s = State::open(dir.path(), rt, Vec::new()).await.unwrap();
        assert_eq!(
            s.invocation("r3").await.unwrap().unwrap().status,
            InvocationStatus::Unknown
        );
        assert!(
            s.complete(CompleteInvocation {
                request_id: "r3".into(),
                ok: true,
                result: None,
            })
            .await
            .is_err()
        );
        assert_eq!(
            s.invocation("r1").await.unwrap().unwrap().status,
            InvocationStatus::Succeeded
        );

        s.delete_session(sess).await.unwrap();
        assert_eq!(s.invocation("r1").await.unwrap(), None);
        assert_eq!(s.invocation("r3").await.unwrap(), None);
        assert_eq!(s.invocation("nope").await.unwrap(), None);
        // The record is gone with its session: no reinsertion under its id.
        assert!(s.claim(press(sess, "r9", args.clone())).await.is_err());
    }

    /// An ambiguous dispatch is `unknown`, once, with its redacted reason;
    /// it is neither completable afterwards nor re-run on a repeat claim.
    #[tokio::test]
    async fn mark_unknown_is_terminal_and_never_failed() {
        let (s, _d) = open().await;
        let sess = SessionId::new();
        let args = serde_json::json!({"name": "portal-web"});
        s.commit(app(sess, "rec", "root = X\n", None))
            .await
            .unwrap();
        assert!(
            s.mark_unknown(MarkInvocationUnknown {
                request_id: "r1".into(),
                reason: None,
            })
            .await
            .unwrap_err()
            .ends_with("not a running invocation")
        );
        s.claim(press(sess, "r1", args.clone())).await.unwrap();
        s.mark_unknown(MarkInvocationUnknown {
            request_id: "r1".into(),
            reason: Some("registry ask timed out".into()),
        })
        .await
        .unwrap();
        let row = s.invocation("r1").await.unwrap().unwrap();
        assert_eq!(row.status, InvocationStatus::Unknown);
        assert_eq!(
            row.result,
            Some(serde_json::json!({"unknown": "registry ask timed out"}))
        );
        assert!(row.finished_at.is_some());
        assert!(
            s.complete(CompleteInvocation {
                request_id: "r1".into(),
                ok: true,
                result: None,
            })
            .await
            .is_err()
        );
        assert!(
            s.mark_unknown(MarkInvocationUnknown {
                request_id: "r1".into(),
                reason: None,
            })
            .await
            .is_err()
        );
        let Claim::Existing(again) = s.claim(press(sess, "r1", args)).await.unwrap() else {
            panic!("unknown row must be returned, not re-run");
        };
        assert_eq!(again.status, InvocationStatus::Unknown);

        // An oversized reason is bounded like any result.
        s.claim(press(sess, "r2", serde_json::json!({})))
            .await
            .unwrap();
        s.mark_unknown(MarkInvocationUnknown {
            request_id: "r2".into(),
            reason: Some("x".repeat(MAX_INVOCATION_RESULT)),
        })
        .await
        .unwrap();
        let big = s.invocation("r2").await.unwrap().unwrap();
        assert_eq!(big.status, InvocationStatus::Unknown);
        assert!(big.result.unwrap().get("omitted").is_some());
    }

    /// Listing is per record, newest first, capped, and survives a restart
    /// (with the abandoned row recovered as `unknown`); it ends with the
    /// record's session.
    #[tokio::test]
    async fn list_invocations_per_record_newest_first_capped_durable() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let s = State::open(dir.path(), rt.clone(), Vec::new())
            .await
            .unwrap();
        let sess = SessionId::new();
        s.commit(app(sess, "rec", "root = X\n", None))
            .await
            .unwrap();
        s.commit(app(sess, "other", "root = Y\n", None))
            .await
            .unwrap();
        assert_eq!(s.list_invocations("rec", 10).await.unwrap(), vec![]);

        let n = MAX_LIST_INVOCATIONS + 3;
        for i in 0..n {
            let mut m = press(sess, &format!("r{i}"), serde_json::json!({"i": i}));
            if i % 2 == 1 {
                m.record_call_id = "other".into();
            }
            assert_eq!(s.claim(m).await.unwrap(), Claim::New);
        }
        // Even ids on `rec`, odd on `other`; finish the newest `rec` one.
        let newest = format!("r{}", n - 1);
        s.complete(CompleteInvocation {
            request_id: newest.clone(),
            ok: false,
            result: Some(serde_json::json!({"error": "denied"})),
        })
        .await
        .unwrap();

        let rec = s.list_invocations("rec", 3).await.unwrap();
        assert_eq!(rec.len(), 3);
        assert_eq!(rec[0].request_id, newest);
        assert_eq!(rec[0].status, InvocationStatus::Failed);
        assert_eq!(rec[1].request_id, format!("r{}", n - 3));
        assert_eq!(rec[2].request_id, format!("r{}", n - 5));
        assert!(rec.iter().all(|r| r.record_call_id == "rec"));

        // Cap: more rows than the cap exist per record only across both
        // records; ask for everything and get at most the cap, all `rec`.
        for i in n..n + MAX_LIST_INVOCATIONS {
            s.claim(press(sess, &format!("r{i}"), serde_json::json!({"i": i})))
                .await
                .unwrap();
        }
        let all = s.list_invocations("rec", usize::MAX).await.unwrap();
        assert_eq!(all.len(), MAX_LIST_INVOCATIONS);
        assert!(all.iter().all(|r| r.record_call_id == "rec"));
        assert_eq!(
            all[0].request_id,
            format!("r{}", n + MAX_LIST_INVOCATIONS - 1)
        );
        assert_eq!(s.list_invocations("rec", 0).await.unwrap(), vec![]);
        assert_eq!(s.list_invocations("nope", 5).await.unwrap(), vec![]);

        // Restart: the list is still there; still-running rows are `unknown`.
        drop(s);
        let s = State::open(dir.path(), rt, Vec::new()).await.unwrap();
        let after = s.list_invocations("rec", 3).await.unwrap();
        assert_eq!(after.len(), 3);
        assert_eq!(after[0].status, InvocationStatus::Unknown);
        let other = s.list_invocations("other", 2).await.unwrap();
        assert_eq!(other.len(), 2);
        assert!(other.iter().all(|r| r.record_call_id == "other"));
        // `newest` is now beyond the cap (64 later `rec` rows exist): a
        // capped list must not carry it, and its `failed` status must have
        // survived the restart untouched by recovery.
        assert!(
            s.list_invocations("rec", MAX_LIST_INVOCATIONS)
                .await
                .unwrap()
                .iter()
                .all(|r| r.request_id != newest)
        );
        assert_eq!(
            s.invocation(&newest).await.unwrap().unwrap().status,
            InvocationStatus::Failed
        );

        s.delete_session(sess).await.unwrap();
        assert_eq!(s.list_invocations("rec", 5).await.unwrap(), vec![]);
    }

    /// The metadata sidecar is live while its row exists and swept with it.
    #[tokio::test]
    async fn source_metadata_sweep() {
        let (s, _d) = open().await;
        let sess = SessionId::new();
        let a = s.commit(app(sess, "c1", "root = A\n", None)).await.unwrap();
        let mut m = app(sess, "c2", "root = A\n", Some("c1"));
        m.source = Some(("app.json".into(), br#"{"library_hash":"h2"}"#.to_vec()));
        let b = s.commit(m).await.unwrap();
        assert_eq!(a.id, b.id);
        assert_ne!(a.source, b.source, "metadata is keyed by its own hash");
        assert_eq!(blobs(&s.dir).len(), 3);
        assert_eq!(s.sweep().await.unwrap(), 0);
        s.delete_session(sess).await.unwrap();
        assert_eq!(s.sweep().await.unwrap(), 3);
        assert!(blobs(&s.dir).is_empty());
    }

    fn private(root: &Path) -> SessionResources {
        SessionResources {
            root: root.to_path_buf(),
            retention: tools::Retention::Private,
            generation: 1,
        }
    }

    /// A private member's records and blobs live under its root's scratch dir
    /// and in memory, never in the durable index or blob dir; the close
    /// removes them and refuses the members afterwards.
    #[tokio::test]
    async fn private_tree_routes_to_scratch_and_dies_with_close() {
        let (durable, _d) = open().await;
        let durable = Arc::new(durable);
        let stores = Stores::new(durable.clone());
        let scratch = tempfile::tempdir().unwrap();
        let (root, child) = (SessionId::new(), SessionId::new());
        stores
            .open_tree(root, &[root, child], &private(scratch.path()))
            .await
            .unwrap();
        let artifacts = scratch.path().join(DIR);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&artifacts).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let durable_blobs = blobs(&durable.dir);

        let state = stores.state_for(child).unwrap();
        assert!(Arc::ptr_eq(&state, &stores.state_for(root).unwrap()));
        let a = state
            .commit(app(child, "c1", "root = A\n", None))
            .await
            .unwrap();
        assert!(a.path.starts_with(&artifacts), "{}", a.path.display());
        assert!(a.path.is_file());
        assert_eq!(blobs(&durable.dir), durable_blobs);
        assert!(durable.record("c1").await.is_err());
        assert!(durable.list(Some(child), false).await.unwrap().is_empty());
        assert_eq!(state.list(Some(child), false).await.unwrap().len(), 1);
        assert_eq!(stores.all().len(), 2);

        stores.close_tree(&[root, child]).await.unwrap();
        assert!(!artifacts.exists());
        assert!(stores.state_for(child).is_err());
        assert!(stores.state_for(root).is_err());
        assert_eq!(stores.all().len(), 1);
        // A straggler holding the old handle writes nothing.
        assert!(
            state
                .commit(app(child, "c2", "root = B\n", None))
                .await
                .is_err()
        );
        assert!(!artifacts.exists());
        // Closing again is clean; an unrelated id routes durable.
        stores.close_tree(&[root]).await.unwrap();
        assert!(Arc::ptr_eq(
            &stores.state_for(SessionId::new()).unwrap(),
            &durable
        ));
    }

    /// A writer admitted before the close finishes first (the close waits on
    /// the gate); one that reaches the gate after the close began is refused.
    /// Either way no blob exists once the close returns.
    #[tokio::test]
    async fn close_waits_for_admitted_writers_and_refuses_late_ones() {
        let (durable, _d) = open().await;
        let stores = Arc::new(Stores::new(Arc::new(durable)));
        let scratch = tempfile::tempdir().unwrap();
        let root = SessionId::new();
        stores
            .open_tree(root, &[root], &private(scratch.path()))
            .await
            .unwrap();
        let state = stores.state_for(root).unwrap();
        let artifacts = scratch.path().join(DIR);

        // Stand in for a writer between its first blob write and its row.
        let admitted = state.gate.read().await;
        let closing = tokio::spawn({
            let stores = stores.clone();
            async move { stores.close_tree(&[root]).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !closing.is_finished(),
            "close must wait for the admitted writer"
        );
        assert!(artifacts.exists());
        // Reaches the gate after the close began: refused, nothing written.
        let late = tokio::spawn({
            let state = state.clone();
            async move { state.commit(app(root, "late", "root = L\n", None)).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!late.is_finished());
        drop(admitted);
        closing.await.unwrap().unwrap();
        assert!(late.await.unwrap().is_err());
        assert!(!artifacts.exists());
    }

    #[tokio::test]
    async fn show_model_with_sidecars_and_sniff_demotion() {
        let (state, dir) = open().await;
        let session = SessionId::new();

        // Valid GLB with sibling preview.png and source.forma sidecars.
        let mut glb_bytes = b"glTF".to_vec();
        glb_bytes.extend_from_slice(&[2, 0, 0, 0, 12, 0, 0, 0]);
        let glb_path = dir.path().join("bracket.glb");
        tokio::fs::write(&glb_path, &glb_bytes).await.unwrap();
        let preview_bytes = b"\x89PNG\r\n\x1a\nfake-preview-bytes";
        tokio::fs::write(dir.path().join("bracket.preview.png"), preview_bytes)
            .await
            .unwrap();
        let src_bytes = b"bracket = box(40, 30, 4)\n";
        tokio::fs::write(dir.path().join("bracket.source.forma"), src_bytes)
            .await
            .unwrap();

        let shown = state
            .show(
                session,
                "call-model-1".into(),
                ShowArgs {
                    path: Some(glb_path),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(shown.artifact.kind, Kind::Model);
        assert_eq!(shown.artifact.mime, "model/gltf-binary");
        let preview = shown.artifact.preview.as_ref().expect("preview sidecar");
        assert!(preview.ends_with(format!("{}.preview.png", shown.artifact.id)));
        assert_eq!(tokio::fs::read(preview).await.unwrap(), preview_bytes);
        let source = shown.artifact.source.as_ref().expect("source sidecar");
        assert!(source.ends_with(format!("{}.source.forma", shown.artifact.id)));
        assert_eq!(tokio::fs::read(source).await.unwrap(), src_bytes);

        // A .glb whose bytes are really a PNG demotes to Kind::File.
        let fake_glb = dir.path().join("impostor.glb");
        tokio::fs::write(&fake_glb, preview_bytes).await.unwrap();
        let demoted = state
            .show(
                session,
                "call-model-2".into(),
                ShowArgs {
                    path: Some(fake_glb),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(demoted.artifact.kind, Kind::File);
        assert!(demoted.receipt.demoted.is_some());

        // Oversized model (> 100 MiB) refuses with the reduce-faces message.
        let huge_path = dir.path().join("huge.glb");
        {
            use std::io::Write as _;
            let mut f = std::fs::File::create(&huge_path).unwrap();
            f.write_all(b"glTF").unwrap();
            f.set_len(MAX_MODEL_BYTES + 1024).unwrap();
        }
        let err = state
            .show(
                session,
                "call-model-3".into(),
                ShowArgs {
                    path: Some(huge_path),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("reduce faces"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn commit_with_sidecars_persists_preview_and_source() {
        let (state, _dir) = open().await;
        let session = SessionId::new();
        let mut glb = b"glTF".to_vec();
        glb.extend_from_slice(&[2, 0, 0, 0, 12, 0, 0, 0]);
        let preview = b"\x89PNG\r\n\x1a\npreview".to_vec();
        let script = b"p = box(1,1,1)\n".to_vec();

        let art = state
            .commit_with_sidecars(CommitWithSidecars {
                session,
                call_id: "commit-model-1".into(),
                name: "flange.glb".into(),
                title: "Flange".into(),
                kind: Kind::Model,
                bytes: glb,
                source: Some(("source.forma".into(), script.clone())),
                preview: Some(preview.clone()),
            })
            .await
            .unwrap();

        assert_eq!(art.kind, Kind::Model);
        assert_eq!(art.version, 1);
        let p = art.preview.as_ref().expect("preview path");
        let s = art.source.as_ref().expect("source path");
        assert_eq!(tokio::fs::read(p).await.unwrap(), preview);
        assert_eq!(tokio::fs::read(s).await.unwrap(), script);
        assert_eq!(state.sweep().await.unwrap(), 0, "sweep must keep sidecars");
    }

    #[tokio::test]
    async fn show_media_audio_gallery_and_compare_to_populate_media_meta() {
        let (state, dir) = open().await;
        let session = SessionId::new();

        // 1. Generated 16 kHz mono 16-bit PCM WAV (0.5 s) + sibling caption.
        let sr = 16_000u32;
        let frames = 8_000usize;
        let data_bytes = (frames * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let s =
                (((i as f32 / sr as f32) * 440.0 * std::f32::consts::TAU).sin() * 20000.0) as i16;
            wav.extend_from_slice(&s.to_le_bytes());
        }
        let wav_path = dir.path().join("voice.wav");
        tokio::fs::write(&wav_path, &wav).await.unwrap();
        tokio::fs::write(
            dir.path().join("voice.en.vtt"),
            b"WEBVTT\n\n00:00.000 --> 00:00.500\nHi\n",
        )
        .await
        .unwrap();

        let shown_audio = state
            .show(session, "call-audio-1".into(), by_path(wav_path))
            .await
            .unwrap();
        assert_eq!(shown_audio.artifact.kind, Kind::Audio);
        let am = shown_audio
            .artifact
            .media
            .as_ref()
            .expect("audio MediaMeta");
        assert_eq!(am.kind, "audio");
        assert_eq!(am.sample_rate, Some(16_000));
        assert_eq!(am.channels, Some(1));
        assert_eq!(am.duration_ms, Some(500));
        let peaks_path = PathBuf::from(am.peaks_url.as_ref().expect("peaks_url"));
        let peaks_json: crate::media::WaveformPeaks =
            serde_json::from_slice(&tokio::fs::read(&peaks_path).await.unwrap()).unwrap();
        assert!(!peaks_json.peaks.is_empty());
        assert_eq!(
            peaks_json.per_second,
            crate::media::DEFAULT_PEAKS_PER_SECOND
        );
        let caps = am.captions.as_ref().expect("sibling captions");
        assert_eq!(caps.len(), 1);
        assert_eq!(caps[0].lang, "en");
        assert!(caps[0].path.is_file());

        // Persisted in sqlite and round-trips through record_by_card.
        let loaded = state.record_by_card("call-audio-1").await.unwrap();
        assert_eq!(loaded.media, shown_audio.artifact.media);

        // 2. Gallery via show{paths: [a.png, b.png]}.
        let make_png = |w: u32, h: u32| {
            let mut p = b"\x89PNG\r\n\x1a\n".to_vec();
            p.extend_from_slice(&13u32.to_be_bytes());
            p.extend_from_slice(b"IHDR");
            p.extend_from_slice(&w.to_be_bytes());
            p.extend_from_slice(&h.to_be_bytes());
            p.extend_from_slice(&[8, 2, 0, 0, 0]);
            p
        };
        let img1 = dir.path().join("a.png");
        let img2 = dir.path().join("b.png");
        tokio::fs::write(&img1, make_png(640, 480)).await.unwrap();
        tokio::fs::write(&img2, make_png(800, 600)).await.unwrap();
        let shown_gal = state
            .show(
                session,
                "call-gal-1".into(),
                ShowArgs {
                    paths: Some(vec![img1.clone(), img2.clone()]),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(shown_gal.artifact.kind, Kind::Image);
        let gm = shown_gal
            .artifact
            .media
            .as_ref()
            .expect("gallery MediaMeta");
        assert!(
            gm.group
                .as_deref()
                .is_some_and(|g| g.starts_with("gallery-"))
        );
        let items = gm.items.as_ref().expect("gallery items");
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].width, items[0].height), (Some(640), Some(480)));
        assert_eq!((items[1].width, items[1].height), (Some(800), Some(600)));
        assert!(items[1].path.is_file());

        // 3. Before/after compare slider via show{path, compare_to}.
        let shown_cmp = state
            .show(
                session,
                "call-cmp-1".into(),
                ShowArgs {
                    path: Some(img1),
                    compare_to: Some(img2),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(shown_cmp.artifact.kind, Kind::Image);
        let cm = shown_cmp
            .artifact
            .media
            .as_ref()
            .expect("compare MediaMeta");
        assert!(cm.compare_to.as_ref().is_some_and(|p| p.is_file()));

        // Provenance sidecar (<blob>.provenance.json) written by Lane D survives sweep().
        let prov_path = crate::media_notes::provenance_sidecar_path(&shown_audio.artifact.path);
        tokio::fs::write(
            &prov_path,
            br#"{"generator":"test-model","prompt":"hello"}"#,
        )
        .await
        .unwrap();
        let prov = crate::media_notes::read_provenance(&shown_audio.artifact.path)
            .await
            .expect("provenance read");
        assert_eq!(prov["generator"], "test-model");

        // Sweep must keep all media sidecars (peaks, captions, gallery items, compare image, provenance).
        assert_eq!(state.sweep().await.unwrap(), 0);
        assert!(prov_path.is_file(), "provenance sidecar must survive sweep");

        // Storage stats aggregates deduplicated bytes and record counts by kind.
        let stats = state.storage_stats().await.unwrap();
        assert!(stats.total_bytes > 0);
        let audio_stat = stats
            .kinds
            .iter()
            .find(|k| k.kind == "audio")
            .expect("audio kind in storage_stats");
        assert_eq!(audio_stat.count, 1);
        assert_eq!(audio_stat.bytes, shown_audio.artifact.bytes);
        let image_stat = stats
            .kinds
            .iter()
            .find(|k| k.kind == "image")
            .expect("image kind in storage_stats");
        // Both gallery and compare cards share img1's primary blob id, so bytes are deduplicated.
        assert_eq!(image_stat.count, 2);
        assert_eq!(image_stat.bytes, shown_gal.artifact.bytes);
    }

    #[tokio::test]
    async fn show_copies_source_provenance_sidecar_next_to_stored_blob() {
        let (state, dir) = open().await;
        let session = SessionId::new();

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&320u32.to_be_bytes());
        png.extend_from_slice(&240u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]);

        let img_path = dir.path().join("generated.png");
        tokio::fs::write(&img_path, &png).await.unwrap();
        let src_prov = crate::media_notes::provenance_sidecar_path(&img_path);
        let prov_payload = serde_json::json!({
            "source_url": "https://example.com/generated.png",
            "generator": "genmedia-mcp",
            "prompt": "sunset over mountains",
            "sha256": "abc123"
        });
        tokio::fs::write(&src_prov, serde_json::to_vec(&prov_payload).unwrap())
            .await
            .unwrap();

        let shown = state
            .show(session, "call-prov-1".into(), by_path(img_path))
            .await
            .unwrap();
        assert_eq!(shown.artifact.kind, Kind::Image);

        let stored_prov_path = crate::media_notes::provenance_sidecar_path(&shown.artifact.path);
        assert!(
            stored_prov_path.is_file(),
            "expected {} to be copied next to stored blob",
            stored_prov_path.display()
        );
        let loaded = crate::media_notes::read_provenance(&shown.artifact.path)
            .await
            .expect("provenance sidecar readable");
        assert_eq!(loaded, prov_payload);

        // Sweep must keep the copied provenance sidecar.
        assert_eq!(state.sweep().await.unwrap(), 0);
        assert!(stored_prov_path.is_file());
    }

    async fn seed_timed_artifacts(state: &State, session: SessionId, timestamps: &[i64]) {
        for (i, &ts) in timestamps.iter().enumerate() {
            let call_id = format!("call-page-{i}");
            let shown = state
                .show(
                    session,
                    call_id.clone(),
                    ShowArgs {
                        name: Some(format!("doc-{i}.txt")),
                        content: Some(format!("body {i}")),
                        ..ShowArgs::default()
                    },
                )
                .await
                .unwrap();
            assert!(shown.artifact.rowid.is_some());
            sqlx::query("UPDATE artifacts SET created_at = ? WHERE call_id = ?")
                .bind(ts)
                .bind(&call_id)
                .execute(&state.pool)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn list_page_before_splits_same_created_at_tie_without_gaps_or_dupes() {
        let (state, _dir) = open().await;
        let session = SessionId::new();
        // Seven rows including a 3-way tie at 2000 and a 2-way tie at 3000.
        seed_timed_artifacts(&state, session, &[1000, 2000, 2000, 2000, 3000, 3000, 4000]).await;

        let full = state.list(Some(session), false).await.unwrap();
        assert_eq!(full.len(), 7);
        // Omitted pagination parameters match the unbounded list identically.
        let omitted = state
            .list_page(Some(session), false, ListPage::default())
            .await
            .unwrap();
        let full_keys: Vec<(String, i64, i64)> = full
            .iter()
            .map(|a| (a.call_id.clone(), a.created_at, a.rowid.expect("rowid")))
            .collect();
        let omitted_keys: Vec<(String, i64, i64)> = omitted
            .iter()
            .map(|a| (a.call_id.clone(), a.created_at, a.rowid.expect("rowid")))
            .collect();
        assert_eq!(omitted_keys, full_keys);
        // Strictly descending by (created_at, rowid).
        for pair in full_keys.windows(2) {
            assert!((pair[0].1, pair[0].2) > (pair[1].1, pair[1].2));
        }

        // Page with limit = 2 so page boundaries split both the 3000 tie and the 2000 tie.
        for limit in [2u32, 3u32] {
            let mut collected = Vec::new();
            let mut before = None;
            let mut pages = 0;
            loop {
                let page = state
                    .list_page(
                        Some(session),
                        false,
                        ListPage {
                            limit: Some(limit),
                            after: None,
                            before,
                        },
                    )
                    .await
                    .unwrap();
                if page.is_empty() {
                    break;
                }
                assert!(page.len() <= limit as usize);
                before = page.last().unwrap().cursor();
                assert!(before.is_some());
                collected.extend(
                    page.into_iter()
                        .map(|a| (a.call_id, a.created_at, a.rowid.expect("rowid"))),
                );
                pages += 1;
                assert!(pages <= 10, "pagination did not terminate");
            }
            assert_eq!(collected, full_keys, "limit={limit}");
        }

        // Explicit limit = 0 returns empty without error.
        let empty = state
            .list_page(
                Some(session),
                false,
                ListPage {
                    limit: Some(0),
                    after: None,
                    before: None,
                },
            )
            .await
            .unwrap();
        assert!(empty.is_empty());
    }

    #[tokio::test]
    async fn list_page_after_returns_only_newer_rows_in_order() {
        let (state, _dir) = open().await;
        let session = SessionId::new();
        seed_timed_artifacts(&state, session, &[1000, 2000, 2000, 2000, 3000, 3000, 4000]).await;

        let full = state.list(Some(session), false).await.unwrap();
        let ids =
            |xs: &[Artifact]| -> Vec<String> { xs.iter().map(|a| a.call_id.clone()).collect() };

        // Cursor in the middle of the 3-way tie at created_at = 2000 (index 4 in DESC order).
        let mid_tie_cursor = full[4].cursor().expect("cursor");
        assert_eq!(mid_tie_cursor.created_at, 2000);
        let newer = state
            .list_page(
                Some(session),
                false,
                ListPage {
                    limit: None,
                    after: Some(mid_tie_cursor),
                    before: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(ids(&newer), ids(&full[..4]));

        // Cursor at newest row returns empty.
        let none_newer = state
            .list_page(
                Some(session),
                false,
                ListPage {
                    limit: None,
                    after: full[0].cursor(),
                    before: None,
                },
            )
            .await
            .unwrap();
        assert!(none_newer.is_empty());

        // Cursor at oldest row returns every other row, newest first.
        let all_newer = state
            .list_page(
                Some(session),
                false,
                ListPage {
                    limit: None,
                    after: full.last().unwrap().cursor(),
                    before: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(ids(&all_newer), ids(&full[..full.len() - 1]));

        // Combining after + before + limit returns the bounded slice in DESC order.
        let windowed = state
            .list_page(
                Some(session),
                false,
                ListPage {
                    limit: Some(2),
                    after: full[5].cursor(),
                    before: full[1].cursor(),
                },
            )
            .await
            .unwrap();
        assert_eq!(ids(&windowed), ids(&full[2..4]));
    }

    #[tokio::test]
    async fn list_message_and_artifact_serde_backcompat() {
        // Legacy List payload without limit/after/before still deserializes cleanly.
        let list: crate::List =
            serde_json::from_str(r#"{"session":null,"descendants":false}"#).unwrap();
        assert_eq!(list.session, None);
        assert!(!list.descendants);
        assert_eq!(list.limit, None);
        assert_eq!(list.after, None);
        assert_eq!(list.before, None);

        // Artifact without rowid deserializes with rowid: None and omits it when serialized.
        let (state, _dir) = open().await;
        let session = SessionId::new();
        let shown = state
            .show(
                session,
                "call-serde-1".into(),
                ShowArgs {
                    name: Some("note.txt".into()),
                    content: Some("hello".into()),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap();
        let mut v = serde_json::to_value(&shown.artifact).unwrap();
        assert!(v.get("rowid").and_then(|r| r.as_i64()).is_some());
        v.as_object_mut().unwrap().remove("rowid");
        let legacy: Artifact = serde_json::from_value(v).unwrap();
        assert_eq!(legacy.rowid, None);
        let reserialized = serde_json::to_value(&legacy).unwrap();
        assert!(reserialized.get("rowid").is_none());
    }

    #[tokio::test]
    async fn list_actor_message_pages_with_limit_before_after() {
        use kameo::actor::Spawn as _;

        let (state, _dir) = open().await;
        let state = Arc::new(state);
        let session = SessionId::new();
        seed_timed_artifacts(&state, session, &[100, 200, 200, 300]).await;

        let actor = crate::ArtifactActor::spawn(crate::ArtifactActor::new(Arc::new(Stores::new(
            state.clone(),
        ))));

        // Omitted pagination parameters return all 4 rows, newest first.
        let all = actor
            .ask(crate::List {
                session: Some(session),
                descendants: false,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(all.len(), 4);

        // Page 1 (limit 2) splits the created_at = 200 tie.
        let p1 = actor
            .ask(crate::List {
                session: Some(session),
                descendants: false,
                limit: Some(2),
                after: None,
                before: None,
            })
            .await
            .unwrap();
        assert_eq!(p1.len(), 2);
        assert_eq!(p1[0].call_id, all[0].call_id);
        assert_eq!(p1[1].call_id, all[1].call_id);

        // Page 2 with before = last row of page 1 gets the remaining 2 rows.
        let p2 = actor
            .ask(crate::List {
                session: Some(session),
                descendants: false,
                limit: Some(2),
                after: None,
                before: p1.last().unwrap().cursor(),
            })
            .await
            .unwrap();
        assert_eq!(p2.len(), 2);
        assert_eq!(p2[0].call_id, all[2].call_id);
        assert_eq!(p2[1].call_id, all[3].call_id);

        // `after` returns only rows newer than p2[0] (the older half of the 200 tie).
        let newer = actor
            .ask(crate::List {
                session: Some(session),
                descendants: false,
                limit: None,
                after: p2[0].cursor(),
                before: None,
            })
            .await
            .unwrap();
        assert_eq!(newer.len(), 2);
        assert_eq!(newer[0].call_id, all[0].call_id);
        assert_eq!(newer[1].call_id, all[1].call_id);
    }

    /// 250 §3: a `.typ` is stored as text, compiled to a page-1 preview, and a compile error is
    /// reported in the receipt instead of refusing the version; `path` reads siblings in place;
    /// `edits` work like any text artifact.
    #[tokio::test]
    async fn show_typ_compiles_previews_and_reports_diagnostics() {
        let (s, d) = open().await;
        let sess = SessionId::new();
        let ok = s
            .show(
                sess,
                "t1".into(),
                content("r.typ", "= One\n#pagebreak()\n= Two\n"),
            )
            .await
            .unwrap();
        assert_eq!(ok.artifact.kind, Kind::Typst);
        assert_eq!(ok.artifact.mime, "text/x-typst");
        assert_eq!(ok.artifact.pages, Some(2));
        assert!(ok.artifact.preview.as_ref().is_some_and(|p| p.is_file()));
        assert_eq!(ok.receipt.typst.as_deref(), Some(""));

        let bad = s
            .show(sess, "t2".into(), content("r.typ", "= One\n#nope\n"))
            .await
            .unwrap();
        assert_eq!(bad.artifact.version, 2);
        assert_eq!(bad.artifact.pages, None);
        let text = kind::receipt(&bad.artifact, &bad.receipt);
        assert!(
            text.contains("\nr.typ:2:2: error: unknown variable: nope"),
            "{text}"
        );

        let fixed = s
            .show(
                sess,
                "t3".into(),
                ShowArgs {
                    name: Some("r.typ".into()),
                    edits: Some(vec![crate::tools::ShowEdit {
                        old: "#nope".into(),
                        new: "fixed".into(),
                        all: None,
                    }]),
                    ..ShowArgs::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(fixed.artifact.pages, Some(1));

        let dir = d.path().join("doc");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("rows.csv"), "a,b\n1,2\n").unwrap();
        let main = dir.join("main.typ");
        std::fs::write(&main, "#table(columns: 2, ..csv(\"rows.csv\").flatten())\n").unwrap();
        let by = s.show(sess, "t4".into(), by_path(main)).await.unwrap();
        assert_eq!(by.artifact.kind, Kind::Typst);
        assert_eq!(by.artifact.pages, Some(1), "{:?}", by.receipt.typst);
    }

    #[tokio::test]
    async fn show_renamed_txt_pdf_and_zip_routed_by_content() {
        let (s, d) = open().await;
        let sess = SessionId::new();

        // A valid PDF renamed to .txt must be routed as Kind::Pdf / application/pdf.
        let pdf_path = d.path().join("disguised_pdf.txt");
        let pdf_bytes = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\nxref\n0 4\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n190\n%%EOF\n";
        std::fs::write(&pdf_path, pdf_bytes).unwrap();
        let shown_pdf = s
            .show(sess, "pdf1".into(), by_path(pdf_path))
            .await
            .unwrap();
        assert_eq!(
            shown_pdf.artifact.kind,
            Kind::Pdf,
            "PDF renamed to .txt must be stored as Kind::Pdf"
        );
        assert_eq!(shown_pdf.artifact.mime, "application/pdf");

        // A valid ZIP renamed to .txt must be routed as Kind::Archive / application/zip.
        let zip_path = d.path().join("disguised_zip.txt");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("hello.txt", opts).unwrap();
            use std::io::Write as _;
            zw.write_all(b"hello inside zip\n").unwrap();
            zw.finish().unwrap();
        }
        let shown_zip = s
            .show(sess, "zip1".into(), by_path(zip_path))
            .await
            .unwrap();
        assert_eq!(
            shown_zip.artifact.kind,
            Kind::Archive,
            "ZIP renamed to .txt must be stored as Kind::Archive"
        );
        assert_eq!(shown_zip.artifact.mime, "application/zip");
    }
}
