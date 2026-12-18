//! Artifact search (design doc 49 §3.2): every retained occurrence, matched
//! on name/title/kind and on the complete saved text where the saved bytes
//! carry any — UTF-8 kinds and PDF sources as they are, PDFs and Office
//! documents through [`::tools::doc`]. Images, unrecognised binaries and
//! anything extraction refuses stay metadata-only, make coverage partial and
//! say why.
//!
//! [`Cache`] holds one immutable [`Index`] per store generation
//! ([`Cache::invalidate`] from `State::show`/`delete_session`), built by a
//! single task off the mailbox and published only when complete; a cold
//! search reports `indexing`. Extracted bodies — failures included — are
//! shared by immutable blob or source identity across occurrences and builds,
//! so a query never re-reads or re-converts anything; only an explicit
//! [`RefreshSearch`] ([`Cache::refresh`]) retries what failed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::{Artifact, Kind};
use ::search::{Coverage, FuzzyMatcher, SearchNotice, SearchPage, SearchText, TextMatch};
use kameo::actor::ActorRef;
use parking_lot::Mutex;
use runtime::SessionId;
use serde::{Deserialize, Serialize};

/// Scalars of surrounding text in an [`ArtifactMatchContext`] (49 §4.2).
pub const CONTEXT_CHARS: usize = 2000;
/// Scalars of context in a hit snippet.
const SNIPPET_CHARS: usize = 160;
/// A name/title hit outranks a body hit of the same score band (the session
/// matcher's `TITLE_BOOST`).
const META_BOOST: u32 = 32;
/// Distinct "content not searchable"/"metadata only" reasons reported per page.
const MAX_NOTICES: usize = 5;

/// Whether a record's saved content was searched or only its metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ContentCoverage {
    /// The complete saved text (or source) was in the index.
    Complete,
    /// Name, title and kind only: an image, an unrecognised binary, or an
    /// extraction failure (the page's notices name the reason).
    MetadataOnly,
}

/// One occurrence that matched: the exact record, never a merged blob.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ArtifactSearchHit {
    /// The record (identity is `call_id`).
    pub artifact: Artifact,
    /// Winning field (`name`, `title`, `kind`, `content`, `source`) with snippet.
    pub r#match: TextMatch,
    /// What of this record the index covers.
    pub content_coverage: ContentCoverage,
    /// Resolved project label of this artifact (design 233 §8, §10).
    #[serde(default)]
    pub project: Option<String>,
}

/// [`ReadSearchMatch`]'s answer: the same winning field a search would pick,
/// with up to [`CONTEXT_CHARS`] scalars around it and ranges rebased to it.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ArtifactMatchContext {
    /// The resolved record.
    pub call_id: String,
    /// Field, context text and highlight ranges.
    pub r#match: TextMatch,
    /// What of this record the index covers.
    pub content_coverage: ContentCoverage,
}

/// `ask` → `Result<SearchPage<ArtifactSearchHit>, String>`: every retained
/// occurrence across sessions, best score first. Runs off the mailbox.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchArtifacts {
    /// fzf-style pattern.
    pub query: String,
    /// Hits per page; `None` → the shared default, clamped to the shared max.
    pub limit: Option<u32>,
}

/// `ask` → `Result<SearchPage<ArtifactSearchHit>, String>`: scoped artifact search
/// (design 233 §8, §10). Project resolution and scope filtering happen at query time
/// before truncation, so session/doc/notebook project edits never go stale.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchArtifactsScoped {
    /// fzf-style pattern.
    pub query: String,
    /// Hits per page; `None` → the shared default, clamped to the shared max.
    pub limit: Option<u32>,
    /// Project/unfiled/archived filter applied before `limit`.
    #[serde(default)]
    pub scope: ::search::SearchScope,
}

/// `ask` → `Result<Artifact, String>`: the exact record, or why not (unknown
/// `call_id`, or its owning session no longer exists). A private record is
/// found only through its tree's `session`, which the caller authorized
/// (51 §4.2); `None` sees durable records only.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Get {
    /// Record identity.
    pub call_id: String,
    /// An authorized session whose private tree may hold the record.
    pub session: Option<SessionId>,
}

/// `ask` → `Result<ArtifactMatchContext, String>`: bounded context for the
/// selected occurrence from the indexed projection; `Err` while indexing,
/// when the record is gone, or when nothing in it matches. Durable records
/// only: a private tree is never indexed (51 §4.5).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadSearchMatch {
    /// Record identity.
    pub call_id: String,
    /// The query that produced the hit.
    pub query: String,
}

/// `ask` → `()`: the UI's explicit Refresh (49 §4.3). Drops the current
/// publication and every failed extraction (invalid UTF-8, malformed or
/// oversized documents, conversion errors and timeouts, converter-busy) so
/// the next query rebuilds and retries them; successfully extracted text and
/// metadata-only verdicts stay cached. Queries alone never retry.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct RefreshSearch;

/// Ids of every session the agent supervisor still knows. Asked, never read
/// from `sessions.sqlite`; without the supervisor nothing is verifiable, so
/// the answer is `Err` rather than "all alive".
pub(crate) async fn alive_sessions() -> Result<HashSet<SessionId>, String> {
    let agents = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()
        .ok_or("agent actor is not running; sessions cannot be verified")?;
    let sessions = agents
        .ask(agent::ListSessions)
        .await
        .map_err(|e| format!("list sessions: {e}"))?;
    Ok(sessions.into_iter().map(|s| s.id).collect())
}

/// One stored artifact together with its persisted provenance columns (design 233 §10).
#[derive(Clone, Debug)]
pub struct ArtifactRecord {
    /// The artifact record.
    pub artifact: Artifact,
    /// Document id for note/board/whiteboard/deck exports (`EXPORT_SESSION`).
    pub source_doc: Option<String>,
    /// Notebook id for notebook overview/audio artifacts.
    pub notebook: Option<String>,
    /// Denormalized project label captured at artifact creation time.
    pub project_snapshot: Option<String>,
}

impl From<Artifact> for ArtifactRecord {
    fn from(artifact: Artifact) -> Self {
        let project_snapshot = artifact.project.clone();
        Self {
            artifact,
            source_doc: None,
            notebook: None,
            project_snapshot,
        }
    }
}

/// Live lookup tables for resolving an artifact's project at read or search time
/// (design 233 §10):
/// `live root session.project → live source_doc.project → live notebook.project → project_snapshot → None`.
#[derive(Clone, Debug, Default)]
pub struct ProjectLookup {
    /// Live session id (root or subagent) → root session's project.
    pub session_projects: HashMap<SessionId, Option<String>>,
    /// Live document id → `docs.project`.
    pub doc_projects: HashMap<String, Option<String>>,
    /// Live notebook id → `notebooks.project`.
    pub notebook_projects: HashMap<String, Option<String>>,
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl ProjectLookup {
    /// Resolve one artifact's project in strict §10 precedence order.
    pub fn resolve(
        &self,
        session: SessionId,
        source_doc: Option<&str>,
        notebook: Option<&str>,
        project_snapshot: Option<&str>,
    ) -> Option<String> {
        let mut live_owner_found = false;
        // 1. Live root session's project (never for nil EXPORT_SESSION).
        if session != crate::EXPORT_SESSION
            && let Some(p) = self.session_projects.get(&session)
        {
            live_owner_found = true;
            if let Some(clean) = non_empty(p.as_deref()) {
                return Some(clean);
            }
        }
        // 2. Live source_doc -> docs.project.
        if let Some(doc_id) = non_empty(source_doc)
            && let Some(p) = self.doc_projects.get(&doc_id)
        {
            live_owner_found = true;
            if let Some(clean) = non_empty(p.as_deref()) {
                return Some(clean);
            }
        }
        // 3. Live notebook -> notebooks.project.
        if let Some(nb_id) = non_empty(notebook)
            && let Some(p) = self.notebook_projects.get(&nb_id)
        {
            live_owner_found = true;
            if let Some(clean) = non_empty(p.as_deref()) {
                return Some(clean);
            }
        }
        // 4. Snapshot taken at creation time (deleted session / deleted doc / offline peer fallback).
        if live_owner_found {
            None
        } else {
            non_empty(project_snapshot)
        }
    }

    /// Fetch live lookup tables for a batch of sessions / provenance flags.
    pub async fn fetch_live(
        sessions: impl IntoIterator<Item = SessionId>,
        need_docs: bool,
        need_notebooks: bool,
    ) -> Self {
        let mut lookup = Self::default();
        let distinct_sessions: HashSet<SessionId> = sessions
            .into_iter()
            .filter(|&s| s != crate::EXPORT_SESSION)
            .collect();
        if !distinct_sessions.is_empty() {
            if let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
                && let Ok(list) = agents.ask(agent::ListSessions).await
            {
                for s in list {
                    if distinct_sessions.contains(&s.id) {
                        lookup.session_projects.insert(s.id, s.project);
                    }
                }
            } else {
                // Fallback for environments/tests without the agent actor registered.
                for sid in distinct_sessions {
                    if let Some(p) = ::tools::project_gate::session_project(sid).await {
                        lookup.session_projects.insert(sid, Some(p));
                    }
                }
            }
        }
        if (need_docs || need_notebooks)
            && let Some(docs) = document::Handle::lookup()
        {
            if need_docs
                && let Ok(list) = docs
                    .actor()
                    .ask(document::ListDocs {
                        kind: None,
                        limit: Some(10_000),
                    })
                    .await
            {
                for d in list {
                    lookup.doc_projects.insert(d.id.0, d.project);
                }
            }
            if need_notebooks
                && let Ok(list) = docs
                    .actor()
                    .ask(document::NotebookList { archived: true })
                    .await
            {
                for nb in list {
                    lookup.notebook_projects.insert(nb.doc.id.0, nb.project);
                }
            }
        }
        lookup
    }
}

/// Rows for one build: every occurrence whose owning session is alive (plus `EXPORT_SESSION`).
pub type Fetch = Pin<Box<dyn Future<Output = Result<Vec<ArtifactRecord>, String>> + Send>>;

/// What a saved payload contributes to the index.
pub(crate) enum Body {
    /// Searchable text and the field it is reported under (`content`/`source`).
    Text {
        field: &'static str,
        text: SearchText,
    },
    /// Nothing to search by design: an image (no OCR) or an unrecognised
    /// binary. Reported as a `metadata_only` notice; kept across refreshes.
    Metadata(&'static str),
    /// Content exists but is not searchable; a `content_not_searchable`
    /// notice. Kept until [`Cache::refresh`].
    Unavailable(String),
}

/// The immutable identity a body is cached under: the saved source of a
/// compiled PDF, else the blob (`<hash>.<ext>`, so a same-hash rename with
/// another extension extracts on its own).
fn key(a: &Artifact) -> PathBuf {
    match (a.kind, &a.source) {
        (Kind::Pdf, Some(source)) => source.clone(),
        _ => a.path.clone(),
    }
}

async fn prepared(field: &'static str, text: String) -> Body {
    // ponytail: UTF-32 preparation is 4× the text; a 32 MiB artifact costs
    // ~128 MiB resident. Measure 49 §8 before adding a size ceiling.
    tokio::task::spawn_blocking(move || Body::Text {
        field,
        text: SearchText::new(text),
    })
    .await
    .unwrap_or_else(|e| Body::Unavailable(format!("extraction panicked: {e}")))
}

async fn utf8(path: &Path, field: &'static str) -> Body {
    let bytes = match tokio::fs::read(path).await {
        Ok(b) => b,
        Err(e) => return Body::Unavailable(format!("saved file unreadable: {e}")),
    };
    match tokio::task::spawn_blocking(move || String::from_utf8(bytes)).await {
        Ok(Ok(text)) => prepared(field, text).await,
        Ok(Err(_)) => Body::Unavailable("not valid UTF-8".into()),
        Err(e) => Body::Unavailable(format!("extraction panicked: {e}")),
    }
}

/// Back-off window after an email conversion times out inside `tools::doc::convert_any`,
/// which detaches its blocking worker rather than returning a [`::tools::doc::Pending`] handle.
const EMAIL_TIMEOUT_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);

/// Tracks an in-flight conversion that outlived its deadline so the single conversion
/// slot stays occupied until it finishes (49 §4.3).
enum PendingSlot {
    /// Document (`anydoc`) conversion handle from [`::tools::doc::convert`].
    Doc(::tools::doc::Pending),
    /// Email (`convert_any`) timeout cooldown so a timed-out conversion is not retried
    /// back-to-back while its detached worker unwinds.
    Cooldown(std::time::Instant),
}

impl PendingSlot {
    fn is_finished(&self) -> bool {
        match self {
            Self::Doc(p) => p.is_finished(),
            Self::Cooldown(until) => std::time::Instant::now() >= *until,
        }
    }
}

/// PDF without a saved source, or any `Kind::File`, through `tools::doc::detect`
/// and `tools::doc::convert` / `tools::doc::convert_any` (documents + email).
/// `Err` is transient (the single conversion slot is still occupied by a conversion
/// that outlived its deadline) and is not cached; `Ok(Metadata)` and `Ok(Unavailable)` are.
async fn convert(a: &Artifact, pending: &mut Option<PendingSlot>) -> Result<Body, String> {
    if a.bytes > ::tools::doc::MAX_BYTES as u64 {
        return Ok(Body::Unavailable(format!(
            "{} exceeds the {} MB conversion cap",
            platform::fmt::bytes(a.bytes),
            ::tools::doc::MAX_BYTES >> 20
        )));
    }
    let bytes = match tokio::fs::read(&a.path).await {
        Ok(b) => b,
        Err(e) => return Ok(Body::Unavailable(format!("saved file unreadable: {e}"))),
    };
    let hint = if a.path.extension().is_some() {
        a.path.as_path()
    } else {
        Path::new(&a.name)
    };
    let Some(kind) = ::tools::doc::detect(&bytes, Some(hint)) else {
        return Ok(Body::Metadata("unrecognised binary: metadata only"));
    };
    if pending.as_ref().is_some_and(|p| !p.is_finished()) {
        return Err(
            "converter busy: an earlier conversion is still running past its deadline".into(),
        );
    }
    *pending = None;
    match kind {
        ::tools::doc::Kind::Doc(format) => {
            let (result, late) = ::tools::doc::convert(bytes, format).await;
            *pending = late.map(PendingSlot::Doc);
            Ok(match result {
                Ok(md) => prepared("content", md).await,
                Err(e) => Body::Unavailable(format!("{e:#}")),
            })
        }
        ::tools::doc::Kind::Email(_) | ::tools::doc::Kind::Notebook => {
            match ::tools::doc::convert_any(bytes, kind).await {
                Ok(converted) => Ok(prepared("content", converted.markdown).await),
                Err(e) => {
                    if matches!(e, ::tools::doc::DocError::TimedOut) {
                        *pending = Some(PendingSlot::Cooldown(
                            std::time::Instant::now() + EMAIL_TIMEOUT_COOLDOWN,
                        ));
                    }
                    Ok(Body::Unavailable(e.to_string()))
                }
            }
        }
    }
}

/// Saved bytes → [`Body`]. Reads `path`/`source` only, never `origin`.
async fn extract(a: &Artifact, pending: &mut Option<PendingSlot>) -> Result<Body, String> {
    Ok(match (a.kind, &a.source) {
        (Kind::Image, _) => Body::Metadata("image: metadata only, not OCR'd"),
        (Kind::Video, _) => Body::Metadata("video: metadata only"),
        (Kind::Audio, _) => Body::Metadata("audio: metadata only"),
        (Kind::Markdown | Kind::Text | Kind::Csv | Kind::Mermaid | Kind::Typst, _) => {
            utf8(&a.path, "content").await
        }
        (Kind::Html | Kind::Svg | Kind::App, _) => utf8(&a.path, "source").await,
        (Kind::Pdf, Some(source)) => utf8(source, "source").await,
        (Kind::Model, Some(source)) => utf8(source, "source").await,
        (Kind::Model, None) => Body::Metadata("3d model: metadata only"),
        (Kind::Scene, _) => utf8(&a.path, "source").await,
        // 252 §12.3: web archives have their own FTS5 index; never double-index manifests.
        (Kind::WebArchive, _) => Body::Metadata("webarchive: indexed separately"),
        (Kind::Pdf | Kind::File, _) => return convert(a, pending).await,
        // The member paths, one per line: a file name inside is findable;
        // member contents are never extracted (35 §3.2).
        (Kind::Archive, _) => match crate::archive::read_listing(&a.path).await {
            Ok(l) => {
                let paths: Vec<&str> = l.entries.iter().map(|e| e.path.as_str()).collect();
                prepared("content", paths.join("\n")).await
            }
            Err(_) => Body::Metadata("archive: no listing (unreadable at show time)"),
        },
    })
}

#[derive(Clone, Copy)]
enum Field {
    Name,
    Title,
    Body,
    Kind,
}

struct Entry {
    artifact: Artifact,
    source_doc: Option<String>,
    notebook: Option<String>,
    project_snapshot: Option<String>,
    name: SearchText,
    /// Absent when it equals the name (the default title).
    title: Option<SearchText>,
    kind: SearchText,
    body: Arc<Body>,
}

impl Entry {
    /// The prepared text, wire field name and score boost of `f`.
    fn text(&self, f: Field) -> Option<(&SearchText, &'static str, u32)> {
        match f {
            Field::Name => Some((&self.name, "name", META_BOOST)),
            Field::Title => self.title.as_ref().map(|t| (t, "title", META_BOOST)),
            Field::Kind => Some((&self.kind, "kind", 0)),
            Field::Body => match &*self.body {
                Body::Text { field, text } => Some((text, *field, 0)),
                _ => None,
            },
        }
    }

    /// Best-scoring field; ties go to the earlier of name, title, body, kind.
    fn best(&self, m: &mut FuzzyMatcher) -> Option<(u32, Field)> {
        let mut best: Option<(u32, Field)> = None;
        for f in [Field::Name, Field::Title, Field::Body, Field::Kind] {
            let Some((text, _, boost)) = self.text(f) else {
                continue;
            };
            let Some(score) = m.score(text) else { continue };
            let score = score.saturating_add(boost);
            if best.is_none_or(|(s, _)| score > s) {
                best = Some((score, f));
            }
        }
        best
    }

    fn coverage(&self) -> ContentCoverage {
        match &*self.body {
            Body::Text { .. } => ContentCoverage::Complete,
            Body::Metadata(_) | Body::Unavailable(_) => ContentCoverage::MetadataOnly,
        }
    }
}

/// One published snapshot of the searchable corpus.
pub struct Index {
    entries: Vec<Entry>,
    by_call: HashMap<String, usize>,
    coverage: Coverage,
    notices: Vec<SearchNotice>,
}

impl Index {
    /// `bodies` is keyed by [`key`] and must cover every row. Any non-text
    /// body makes coverage partial, with bounded per-reason counts.
    pub(crate) fn build(rows: Vec<ArtifactRecord>, bodies: &HashMap<PathBuf, Arc<Body>>) -> Self {
        let entries: Vec<Entry> = rows
            .into_iter()
            .map(|rec| {
                let artifact = rec.artifact;
                let body = bodies
                    .get(&key(&artifact))
                    .cloned()
                    .unwrap_or_else(|| Arc::new(Body::Unavailable("not extracted".into())));
                Entry {
                    name: SearchText::new(artifact.name.clone()),
                    title: (artifact.title != artifact.name)
                        .then(|| SearchText::new(artifact.title.clone())),
                    kind: SearchText::new(artifact.kind.as_str()),
                    artifact,
                    source_doc: rec.source_doc,
                    notebook: rec.notebook,
                    project_snapshot: rec.project_snapshot,
                    body,
                }
            })
            .collect();
        let mut reasons: HashMap<(&str, &str), u32> = HashMap::new();
        for e in &entries {
            let k = match &*e.body {
                Body::Text { .. } => continue,
                Body::Metadata(reason) => ("metadata_only", *reason),
                Body::Unavailable(reason) => ("content_not_searchable", reason.as_str()),
            };
            *reasons.entry(k).or_insert(0) += 1;
        }
        let mut reasons: Vec<((&str, &str), u32)> = reasons.into_iter().collect();
        reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let coverage = if reasons.is_empty() {
            Coverage::Complete
        } else {
            Coverage::Partial
        };
        let notices = reasons
            .iter()
            .take(MAX_NOTICES)
            .map(|((code, reason), n)| SearchNotice {
                code: (*code).to_owned(),
                message: (*reason).to_owned(),
                affected: Some(*n),
            })
            .collect();
        let by_call = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.artifact.call_id.clone(), i))
            .collect();
        Self {
            entries,
            by_call,
            coverage,
            notices,
        }
    }

    /// Occurrences indexed.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is indexed.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Summary of what live lookup tables [`Self::search_scoped`] needs for the
    /// entries currently in this index: `(sessions, need_docs, need_notebooks)`.
    pub(crate) fn lookup_inputs(&self) -> (Vec<SessionId>, bool, bool) {
        let mut sessions = Vec::with_capacity(self.entries.len());
        let mut need_docs = false;
        let mut need_notebooks = false;
        for e in &self.entries {
            sessions.push(e.artifact.session);
            if e.source_doc.is_some() {
                need_docs = true;
            }
            if e.notebook.is_some() {
                need_notebooks = true;
            }
        }
        (sessions, need_docs, need_notebooks)
    }

    /// Every occurrence's best field scored over the whole corpus, ordered
    /// score desc, created desc, `call_id` asc; `limit + 1` kept for `has_more`.
    pub fn search(&self, query: &str, limit: u32) -> SearchPage<ArtifactSearchHit> {
        self.search_scoped(
            query,
            limit,
            &::search::SearchScope::default(),
            &ProjectLookup::default(),
        )
    }

    /// Scoped artifact search (design 233 §8, §10): resolves each entry's live
    /// project via `lookup`, filters by `scope` **before** scoring/ranking/truncation,
    /// and hydrates `project` on both the hit and its `artifact`.
    pub fn search_scoped(
        &self,
        query: &str,
        limit: u32,
        scope: &::search::SearchScope,
        lookup: &ProjectLookup,
    ) -> SearchPage<ArtifactSearchHit> {
        let mut m = FuzzyMatcher::new(query);
        // No atoms (`!` alone, …): everything would match at score 0.
        let mut ranked: Vec<(u32, Field, &Entry, Option<String>)> = if m.is_empty() {
            Vec::new()
        } else {
            self.entries
                .iter()
                .filter_map(|e| {
                    let project = lookup.resolve(
                        e.artifact.session,
                        e.source_doc.as_deref(),
                        e.notebook.as_deref(),
                        e.project_snapshot.as_deref(),
                    );
                    if !scope.matches_project(
                        project.as_deref(),
                        ::tools::project_gate::is_project_archived,
                    ) {
                        return None;
                    }
                    e.best(&mut m).map(|(s, f)| (s, f, e, project))
                })
                .collect()
        };
        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.2.artifact.created_at.cmp(&a.2.artifact.created_at))
                .then_with(|| a.2.artifact.call_id.cmp(&b.2.artifact.call_id))
        });
        ranked.truncate(limit as usize + 1);
        let hits = ranked
            .into_iter()
            .filter_map(|(_, f, e, project)| {
                let (text, field, _) = e.text(f)?;
                let (_, r#match) = m.matched(text, field, SNIPPET_CHARS)?;
                let mut artifact = e.artifact.clone();
                artifact.project = project.clone();
                Some(ArtifactSearchHit {
                    artifact,
                    r#match,
                    content_coverage: e.coverage(),
                    project,
                })
            })
            .collect();
        let mut page = SearchPage::ready(hits, limit);
        page.coverage = self.coverage;
        page.notices = self.notices.clone();
        page
    }

    /// The same winning field a search picks for `call_id`, with
    /// [`CONTEXT_CHARS`] of context.
    pub fn read_match(&self, call_id: &str, query: &str) -> Result<ArtifactMatchContext, String> {
        let e = self
            .by_call
            .get(call_id)
            .map(|&i| &self.entries[i])
            .ok_or_else(|| format!("{call_id}: not indexed yet; retry shortly"))?;
        let mut m = FuzzyMatcher::new(query);
        let no_match = || format!("{call_id}: nothing in this artifact matches the query");
        if m.is_empty() {
            return Err(no_match());
        }
        let (_, f) = e.best(&mut m).ok_or_else(no_match)?;
        let (text, field, _) = e.text(f).ok_or_else(no_match)?;
        let (_, r#match) = m.matched(text, field, CONTEXT_CHARS).ok_or_else(no_match)?;
        Ok(ArtifactMatchContext {
            call_id: e.artifact.call_id.clone(),
            r#match,
            content_coverage: e.coverage(),
        })
    }
}

#[derive(Default)]
struct Inner {
    /// The index for its generation, or why the build failed.
    published: Option<(u64, Result<Arc<Index>, String>)>,
    /// A build task is running (it rebuilds until the generation holds still).
    building: bool,
    /// Bodies by immutable identity, kept across builds while referenced.
    texts: HashMap<PathBuf, Arc<Body>>,
    /// [`Cache::refresh`] asked: the next build drops failed bodies first.
    purge_failures: bool,
    /// A conversion that outlived its deadline; the slot stays taken until it ends.
    pending: Option<PendingSlot>,
}

/// Maximum time a concurrent artifact search waits for the matching permit
/// before failing.
#[cfg(not(test))]
const MATCH_QUEUE_TIMEOUT: Duration = Duration::from_secs(30);
/// Short bound under tests so timeout behavior is exercised without a 30 s sleep.
#[cfg(test)]
const MATCH_QUEUE_TIMEOUT: Duration = Duration::from_millis(250);

/// The store's derived index: generation counter, one publication, shared
/// bodies, one build task, one matching permit (49 §4.3).
pub struct Cache {
    generation: AtomicU64,
    inner: Mutex<Inner>,
    matching: Arc<tokio::sync::Semaphore>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            generation: AtomicU64::new(0),
            inner: Mutex::default(),
            matching: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }
}

impl Cache {
    /// The rows changed; the current publication is stale.
    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Explicit Refresh: the next build retries every failed extraction
    /// (see [`RefreshSearch`]); successful text and metadata-only verdicts
    /// stay. Flagged rather than purged here so a build already in flight
    /// cannot write the stale failures back.
    pub fn refresh(&self) {
        self.inner.lock().purge_failures = true;
        self.invalidate();
    }

    /// The current index (or the failure of its build), or `None` while one
    /// is being built — started here with `fetch` when none is running.
    pub fn index<F>(self: &Arc<Self>, fetch: F) -> Option<Result<Arc<Index>, String>>
    where
        F: Fn() -> Fetch + Send + 'static,
    {
        let generation = self.generation.load(Ordering::Acquire);
        let mut inner = self.inner.lock();
        if let Some((g, published)) = &inner.published
            && *g == generation
        {
            return Some(published.clone());
        }
        if !inner.building {
            inner.building = true;
            tokio::spawn(self.clone().build(fetch));
        }
        None
    }

    /// Run `f` on the blocking pool under the single matching permit;
    /// concurrent callers wait their turn up to [`MATCH_QUEUE_TIMEOUT`] before
    /// failing.
    pub async fn matched<T, F>(&self, f: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let permit =
            tokio::time::timeout(MATCH_QUEUE_TIMEOUT, self.matching.clone().acquire_owned())
                .await
                .map_err(|_| {
                    "timed out waiting for another artifact search to finish; retry shortly"
                        .to_owned()
                })?
                .map_err(|_| "artifact search semaphore closed".to_owned())?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f()
        })
        .await
        .map_err(|e| format!("artifact search failed: {e}"))
    }

    async fn build<F>(self: Arc<Self>, fetch: F)
    where
        F: Fn() -> Fetch,
    {
        loop {
            let generation = self.generation.load(Ordering::Acquire);
            let result = match fetch().await {
                Ok(rows) => Ok(Arc::new(self.extract_all(rows).await)),
                Err(e) => Err(e),
            };
            let mut inner = self.inner.lock();
            // A mutation landed meanwhile: this publication would be stale.
            if self.generation.load(Ordering::Acquire) != generation {
                continue;
            }
            inner.published = Some((generation, result));
            inner.building = false;
            return;
        }
    }

    /// Bodies for `rows`, extracting what no earlier build cached (serially:
    /// one conversion at a time) and dropping what nothing references.
    /// Transient converter-busy verdicts are never cached, so they retry on
    /// the next build; cached failures retry only after [`Cache::refresh`].
    async fn extract_all(&self, rows: Vec<ArtifactRecord>) -> Index {
        let (mut known, mut pending) = {
            let mut inner = self.inner.lock();
            let mut known = std::mem::take(&mut inner.texts);
            if std::mem::take(&mut inner.purge_failures) {
                known.retain(|_, b| !matches!(**b, Body::Unavailable(_)));
            }
            (known, inner.pending.take())
        };
        let rows: Vec<ArtifactRecord> = rows
            .into_iter()
            .filter(|r| r.artifact.kind != Kind::WebArchive)
            .collect();
        let mut kept: HashMap<PathBuf, Arc<Body>> = HashMap::new();
        let mut all: HashMap<PathBuf, Arc<Body>> = HashMap::new();
        for rec in &rows {
            let a = &rec.artifact;
            if a.kind == Kind::WebArchive {
                continue;
            }
            let k = key(a);
            if all.contains_key(&k) {
                continue;
            }
            let body = match known.remove(&k) {
                Some(b) => b,
                None => match extract(a, &mut pending).await {
                    Ok(b) => Arc::new(b),
                    Err(reason) => {
                        all.insert(k, Arc::new(Body::Unavailable(reason)));
                        continue;
                    }
                },
            };
            kept.insert(k.clone(), body.clone());
            all.insert(k, body);
        }
        {
            let mut inner = self.inner.lock();
            inner.texts = kept;
            inner.pending = pending;
        }
        Index::build(rows, &all)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::kind;

    fn art(dir: &Path, call_id: &str, name: &str, version: u32, created_at: i64) -> Artifact {
        let id = format!("{name}-blob");
        Artifact {
            path: dir.join(format!("{id}.{}", kind::ext(name).unwrap())),
            id,
            session: SessionId::new(),
            call_id: call_id.into(),
            name: name.into(),
            title: name.into(),
            kind: kind::of(name),
            mime: kind::mime(kind::of(name), name),
            bytes: 0,
            version,
            source: None,
            preview: None,
            pages: None,
            origin: None,
            media: None,
            created_at,
            rowid: None,
            project: None,
        }
    }

    fn rows_fetch(rows: Arc<Mutex<Vec<Artifact>>>) -> impl Fn() -> Fetch + Clone + Send + 'static {
        move || -> Fetch {
            let rows = rows
                .lock()
                .iter()
                .cloned()
                .map(ArtifactRecord::from)
                .collect();
            Box::pin(async move { Ok(rows) })
        }
    }

    async fn ready<F: Fn() -> Fetch + Send + Clone + 'static>(
        cache: &Arc<Cache>,
        fetch: F,
    ) -> Arc<Index> {
        for _ in 0..500 {
            if let Some(r) = cache.index(fetch.clone()) {
                return r.expect("build ok");
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("index never published");
    }

    #[tokio::test]
    async fn same_blob_is_two_occurrences_and_late_content_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let a = art(dir.path(), "c1", "plan.md", 1, 10);
        std::fs::write(&a.path, "# Plan\n\nship the deployment on friday\n").unwrap();
        let mut b = a.clone();
        b.call_id = "c2".into();
        b.version = 2;
        b.created_at = 20;
        let rows = Arc::new(Mutex::new(vec![a.clone(), b]));
        let cache = Arc::new(Cache::default());
        let fetch = rows_fetch(rows.clone());

        assert!(
            cache.index(fetch.clone()).is_none(),
            "cold build reports indexing"
        );
        let index = ready(&cache, fetch.clone()).await;
        let page = index.search("deployment friday", 10);
        let ids: Vec<&str> = page
            .hits
            .iter()
            .map(|h| h.artifact.call_id.as_str())
            .collect();
        assert_eq!(ids, ["c2", "c1"], "equal blobs stay separate, newest first");
        assert_eq!(page.hits[0].r#match.field, "content");
        assert_eq!(page.hits[0].content_coverage, ContentCoverage::Complete);
        assert!(!page.hits[0].r#match.ranges.is_empty());
        assert!(!page.has_more);
        assert!(index.search("nonexistent-zzz", 10).hits.is_empty());

        // Same generation: the same Arc, no rebuild.
        assert!(Arc::ptr_eq(&index, &ready(&cache, fetch.clone()).await));

        let mut c = art(dir.path(), "c3", "notes.txt", 1, 30);
        std::fs::write(&c.path, "the quarterly budget review\n").unwrap();
        c.title = "Budget".into();
        rows.lock().push(c);
        assert!(index.search("quarterly budget", 10).hits.is_empty());
        cache.invalidate();
        assert!(
            cache.index(fetch.clone()).is_none(),
            "stale publication is not served"
        );
        let index = ready(&cache, fetch).await;
        assert_eq!(index.len(), 3);
        let page = index.search("quarterly budget", 10);
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].artifact.call_id, "c3");
        let page = index.search("Budget", 10);
        assert_eq!(page.hits[0].r#match.field, "title", "title outranks body");
    }

    #[tokio::test]
    async fn coverage_names_failures_and_deleted_rows_vanish() {
        let dir = tempfile::tempdir().unwrap();
        let ok = art(dir.path(), "ok", "readme.md", 1, 3);
        std::fs::write(&ok.path, "alpha beta gamma\n").unwrap();
        let bad = art(dir.path(), "bad", "dump.txt", 1, 2);
        std::fs::write(&bad.path, [0xff, 0xfe, b'a']).unwrap();
        let img = art(dir.path(), "img", "shot.png", 1, 1);
        std::fs::write(&img.path, b"not a png").unwrap();
        let rows = Arc::new(Mutex::new(vec![ok, bad, img]));
        let cache = Arc::new(Cache::default());
        let fetch = rows_fetch(rows.clone());

        let index = ready(&cache, fetch.clone()).await;
        let page = index.search("dump", 10);
        assert!(matches!(page.coverage, Coverage::Partial));
        let codes: Vec<(&str, &str, Option<u32>)> = page
            .notices
            .iter()
            .map(|n| (n.code.as_str(), n.message.as_str(), n.affected))
            .collect();
        assert_eq!(
            codes,
            [
                ("content_not_searchable", "not valid UTF-8", Some(1)),
                ("metadata_only", "image: metadata only, not OCR'd", Some(1)),
            ],
            "failure and by-design metadata-only are both reported"
        );
        assert_eq!(page.hits[0].r#match.field, "name");
        assert_eq!(page.hits[0].content_coverage, ContentCoverage::MetadataOnly);
        let shot = index.search("shot", 10);
        assert_eq!(shot.hits[0].content_coverage, ContentCoverage::MetadataOnly);
        assert!(
            index.read_match("bad", "alpha").is_err(),
            "metadata-only row has no body match"
        );

        rows.lock().retain(|a| a.call_id != "bad");
        cache.invalidate();
        let index = ready(&cache, fetch.clone()).await;
        let page = index.search("x", 10);
        assert!(
            matches!(page.coverage, Coverage::Partial),
            "an image alone still means metadata-only coverage"
        );
        assert_eq!(page.notices.len(), 1);
        assert_eq!(page.notices[0].code, "metadata_only");
        assert!(index.search("dump", 10).hits.is_empty());
        assert!(
            index
                .read_match("bad", "dump")
                .unwrap_err()
                .contains("not indexed")
        );

        rows.lock().retain(|a| a.call_id != "img");
        cache.invalidate();
        let index = ready(&cache, fetch).await;
        assert!(matches!(index.search("x", 10).coverage, Coverage::Complete));
        assert!(index.search("x", 10).notices.is_empty());
    }

    #[tokio::test]
    async fn failed_bodies_retry_only_on_refresh_and_text_survives_it() {
        let dir = tempfile::tempdir().unwrap();
        let ok = art(dir.path(), "ok", "readme.md", 1, 2);
        std::fs::write(&ok.path, "alpha beta gamma\n").unwrap();
        let bad = art(dir.path(), "bad", "dump.txt", 1, 1);
        std::fs::write(&bad.path, [0xff, 0xfe, b'a']).unwrap();
        let rows = Arc::new(Mutex::new(vec![ok, bad.clone()]));
        let cache = Arc::new(Cache::default());
        let fetch = rows_fetch(rows.clone());

        let first = ready(&cache, fetch.clone()).await;
        assert_eq!(
            first.search("dump", 10).notices[0].message,
            "not valid UTF-8"
        );
        let ok_body = first.entries[0].body.clone();

        // The bytes become readable, but a plain mutation reuses the failure.
        std::fs::write(&bad.path, "now valid delta text\n").unwrap();
        cache.invalidate();
        let second = ready(&cache, fetch.clone()).await;
        assert!(
            !Arc::ptr_eq(&first, &second),
            "rebuilt for the new generation"
        );
        assert!(
            second.search("delta", 10).hits.is_empty(),
            "query/rebuild is not an extraction retry"
        );
        assert_eq!(
            second.search("dump", 10).notices[0].message,
            "not valid UTF-8"
        );
        assert!(Arc::ptr_eq(&ok_body, &second.entries[0].body));

        cache.refresh();
        assert!(
            cache.index(fetch.clone()).is_none(),
            "refresh discards the publication"
        );
        let third = ready(&cache, fetch).await;
        let page = third.search("delta", 10);
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].artifact.call_id, "bad");
        assert_eq!(page.hits[0].content_coverage, ContentCoverage::Complete);
        assert!(matches!(page.coverage, Coverage::Complete));
        assert!(
            Arc::ptr_eq(&ok_body, &third.entries[0].body),
            "refresh keeps successfully extracted text"
        );
    }

    #[tokio::test]
    async fn read_match_returns_bounded_rebased_context() {
        let dir = tempfile::tempdir().unwrap();
        let a = art(dir.path(), "c1", "log.txt", 1, 1);
        let mut text = "x\n".repeat(3000);
        text.push_str("needle in the haystack\n");
        text.push_str(&"y\n".repeat(3000));
        std::fs::write(&a.path, &text).unwrap();
        let rows = Arc::new(Mutex::new(vec![a]));
        let cache = Arc::new(Cache::default());
        let index = ready(&cache, rows_fetch(rows)).await;

        let ctx = index.read_match("c1", "needle haystack").unwrap();
        assert_eq!(ctx.call_id, "c1");
        assert_eq!(ctx.r#match.field, "content");
        let chars = ctx.r#match.snippet.chars().count();
        assert!(
            chars > SNIPPET_CHARS && chars <= CONTEXT_CHARS + 2,
            "{chars}"
        );
        assert!(ctx.r#match.snippet.contains("needle"));
        let matched: String = ctx
            .r#match
            .ranges
            .iter()
            .flat_map(|r| {
                ctx.r#match
                    .snippet
                    .chars()
                    .skip(r.start as usize)
                    .take((r.end - r.start) as usize)
            })
            .collect();
        assert!(matched.contains('n') && matched.contains('k'), "{matched}");
        assert!(ctx.r#match.ranges.iter().all(|r| (r.end as usize) <= chars));

        let hit = index.search("needle haystack", 5);
        assert!(hit.hits[0].r#match.snippet.chars().count() <= SNIPPET_CHARS + 2);
        assert!(
            index
                .read_match("c1", "zzzqqq")
                .unwrap_err()
                .contains("nothing")
        );
    }

    #[tokio::test]
    async fn oversized_malformed_and_unrecognised_are_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let mut big = art(dir.path(), "big", "deck.pptx", 1, 1);
        big.bytes = (::tools::doc::MAX_BYTES + 1) as u64;
        let pdf = art(dir.path(), "pdf", "scan.pdf", 1, 2);
        std::fs::write(&pdf.path, b"%PDF-1.7\n%garbage").unwrap();
        let bin = art(dir.path(), "bin", "blob.dat", 1, 3);
        std::fs::write(&bin.path, b"\x00\x01\x02").unwrap();
        let fake = art(dir.path(), "fake", "report.docx", 1, 4);
        std::fs::write(&fake.path, b"this is not a zip package").unwrap();
        let rows = Arc::new(Mutex::new(vec![big, pdf, bin, fake]));
        let cache = Arc::new(Cache::default());
        let index = ready(&cache, rows_fetch(rows)).await;
        let page = index.search("deck", 10);
        assert!(matches!(page.coverage, Coverage::Partial));
        let msgs: Vec<(&str, &str)> = page
            .notices
            .iter()
            .map(|n| (n.code.as_str(), n.message.as_str()))
            .collect();
        assert!(
            msgs.iter()
                .any(|(c, m)| *c == "content_not_searchable" && m.contains("32 MB conversion cap")),
            "{msgs:?}"
        );
        assert!(
            msgs.iter()
                .filter(|(c, _)| *c == "content_not_searchable")
                .count()
                >= 2,
            "cap, bad pdf, and malformed docx must all report content_not_searchable: {msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|(c, m)| *c == "metadata_only" && m.starts_with("unrecognised binary")),
            "{msgs:?}"
        );
        assert_eq!(
            index.search("blob", 10).hits[0].content_coverage,
            ContentCoverage::MetadataOnly
        );
        assert_eq!(
            index.search("report", 10).hits[0].content_coverage,
            ContentCoverage::MetadataOnly
        );
    }

    #[tokio::test]
    async fn email_artifact_body_is_indexed_and_searchable() {
        let dir = tempfile::tempdir().unwrap();
        let eml = art(dir.path(), "mail1", "dispatch.eml", 1, 10);
        std::fs::write(
            &eml.path,
            "From: Alice <alice@example.com>\r\n\
             To: Bob <bob@example.com>\r\n\
             Subject: Phoenix Migration Plan\r\n\
             Date: Thu, 3 Dec 2026 10:00:00 +0000\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             \r\n\
             Cutover window starts at midnight UTC for cluster-seven.\r\n",
        )
        .unwrap();
        let rows = Arc::new(Mutex::new(vec![eml]));
        let cache = Arc::new(Cache::default());
        let index = ready(&cache, rows_fetch(rows)).await;

        let page = index.search("cluster-seven", 10);
        assert!(
            matches!(page.coverage, Coverage::Complete),
            "{:?}",
            page.notices
        );
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].artifact.call_id, "mail1");
        assert_eq!(page.hits[0].r#match.field, "content");
        assert_eq!(page.hits[0].content_coverage, ContentCoverage::Complete);
    }

    #[tokio::test]
    async fn pending_conversion_gates_subsequent_work_without_caching_busy_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let eml = art(dir.path(), "mail-busy", "dispatch.eml", 1, 10);
        std::fs::write(
            &eml.path,
            "From: Alice <alice@example.com>\r\n\
             Subject: Busy Gate Test\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             \r\n\
             Needle token aurora-nine.\r\n",
        )
        .unwrap();
        let rows = Arc::new(Mutex::new(vec![eml.clone()]));
        let cache = Arc::new(Cache::default());

        // Simulate a still-running timed-out conversion occupying the single slot.
        cache.inner.lock().pending = Some(PendingSlot::Cooldown(
            std::time::Instant::now() + Duration::from_secs(60),
        ));

        let busy_index = ready(&cache, rows_fetch(rows.clone())).await;
        let busy_page = busy_index.search("aurora-nine", 10);
        assert!(busy_page.hits.is_empty());
        assert!(
            busy_page
                .notices
                .iter()
                .any(|n| n.code == "content_not_searchable" && n.message.contains("converter busy")),
            "{:?}",
            busy_page.notices
        );
        // Transient converter-busy verdict must NOT be cached in `texts`.
        assert!(
            !cache.inner.lock().texts.contains_key(&key(&eml)),
            "transient converter-busy verdict must not be cached"
        );

        // Once the pending slot finishes, a regular rebuild (without `refresh`) retries and succeeds.
        cache.inner.lock().pending = Some(PendingSlot::Cooldown(
            std::time::Instant::now() - Duration::from_secs(1),
        ));
        cache.invalidate();
        let ready_index = ready(&cache, rows_fetch(rows)).await;
        let ready_page = ready_index.search("aurora-nine", 10);
        assert!(
            matches!(ready_page.coverage, Coverage::Complete),
            "{:?}",
            ready_page.notices
        );
        assert_eq!(ready_page.hits.len(), 1);
        assert_eq!(ready_page.hits[0].artifact.call_id, "mail-busy");
        assert!(cache.inner.lock().pending.is_none());
    }

    #[test]
    fn project_resolution_order_and_export_deleted_fallback() {
        let live_session = SessionId::new();
        let subagent_session = SessionId::new();
        let deleted_session = SessionId::new();

        let mut lookup = ProjectLookup::default();
        lookup
            .session_projects
            .insert(live_session, Some("LiveProj".into()));
        // Subagent's root project is resolved into session_projects via root_col!("project").
        lookup
            .session_projects
            .insert(subagent_session, Some("RootProj".into()));
        // Even if EXPORT_SESSION somehow appeared in session_projects, it must be ignored.
        lookup
            .session_projects
            .insert(crate::EXPORT_SESSION, Some("Wrong".into()));
        lookup
            .doc_projects
            .insert("doc-1".into(), Some("DocProj".into()));
        lookup
            .notebook_projects
            .insert("nb-1".into(), Some("NbProj".into()));

        // 1. Live root session beats source_doc, notebook, and snapshot.
        assert_eq!(
            lookup.resolve(live_session, Some("doc-1"), Some("nb-1"), Some("SnapProj"),),
            Some("LiveProj".into())
        );
        // 1b. Subagent resolves via its root session project.
        assert_eq!(
            lookup.resolve(subagent_session, None, None, Some("OldSnap")),
            Some("RootProj".into())
        );
        // 2. EXPORT_SESSION skips session and resolves via live source_doc -> docs.project.
        assert_eq!(
            lookup.resolve(
                crate::EXPORT_SESSION,
                Some("doc-1"),
                Some("nb-1"),
                Some("SnapProj"),
            ),
            Some("DocProj".into())
        );
        // 3. Notebook overview without live session project resolves via live notebook -> notebooks.project.
        assert_eq!(
            lookup.resolve(deleted_session, None, Some("nb-1"), Some("SnapProj")),
            Some("NbProj".into())
        );
        // 4. Deleted session with no doc/notebook falls back to project_snapshot.
        assert_eq!(
            lookup.resolve(deleted_session, None, None, Some("SnapProj")),
            Some("SnapProj".into())
        );
        // 5. Moving a live session to Unfiled clears the artifact's project rather than
        //    falling back to a stale creation-time snapshot.
        let unfiled_live = SessionId::new();
        lookup.session_projects.insert(unfiled_live, None);
        assert_eq!(
            lookup.resolve(unfiled_live, None, None, Some("StaleSnap")),
            None
        );
        // 6. Nothing set -> Unfiled (None).
        assert_eq!(lookup.resolve(deleted_session, None, None, None), None);
    }

    #[tokio::test]
    async fn scoped_search_filters_before_limit_and_tracks_live_project_changes() {
        let dir = tempfile::tempdir().unwrap();
        let sess_a = SessionId::new();
        let sess_b = SessionId::new();

        // 8 high-scoring artifacts in Project A, 1 lower-scoring artifact in Project B.
        let mut records = Vec::new();
        for i in 0..8 {
            let mut a = art(dir.path(), &format!("a-{i}"), "roadmap.md", 1, 100 + i);
            a.session = sess_a;
            std::fs::write(&a.path, "roadmap milestone plan\n").unwrap();
            records.push(ArtifactRecord {
                artifact: a,
                source_doc: None,
                notebook: None,
                project_snapshot: Some("Project A".into()),
            });
        }
        let mut b = art(dir.path(), "b-0", "notes.txt", 1, 1);
        b.session = sess_b;
        std::fs::write(&b.path, "early roadmap draft\n").unwrap();
        records.push(ArtifactRecord {
            artifact: b,
            source_doc: None,
            notebook: None,
            project_snapshot: Some("Project B".into()),
        });

        let cache = Arc::new(Cache::default());
        let rows = Arc::new(Mutex::new(records));
        let fetch = {
            let rows = rows.clone();
            move || -> Fetch {
                let rows = rows.lock().clone();
                Box::pin(async move { Ok(rows) })
            }
        };
        let index = ready(&cache, fetch).await;

        let mut lookup = ProjectLookup::default();
        lookup
            .session_projects
            .insert(sess_a, Some("Project A".into()));
        lookup
            .session_projects
            .insert(sess_b, Some("Project B".into()));

        // Unscoped with limit 3 returns only Project A hits (B is ranked 9th).
        let top = index.search_scoped("roadmap", 3, &::search::SearchScope::default(), &lookup);
        assert_eq!(top.hits.len(), 3);
        assert!(
            top.hits
                .iter()
                .all(|h| h.project.as_deref() == Some("Project A"))
        );
        assert!(top.has_more);

        // Scoped to Project B with limit 3 still finds b-0 (filter applied BEFORE limit).
        let scope_b = ::search::SearchScope {
            projects: Some(vec!["Project B".into()]),
            include_unfiled: None,
            include_archived: None,
        };
        let scoped = index.search_scoped("roadmap", 3, &scope_b, &lookup);
        assert_eq!(scoped.hits.len(), 1);
        assert_eq!(scoped.hits[0].artifact.call_id, "b-0");
        assert_eq!(scoped.hits[0].project.as_deref(), Some("Project B"));
        assert_eq!(
            scoped.hits[0].artifact.project.as_deref(),
            Some("Project B")
        );

        // Moving sess_b to Project C updates search results immediately on the SAME cached Index.
        lookup
            .session_projects
            .insert(sess_b, Some("Project C".into()));
        assert!(
            index
                .search_scoped("roadmap", 3, &scope_b, &lookup)
                .hits
                .is_empty()
        );
        let scope_c = ::search::SearchScope {
            projects: Some(vec!["Project C".into()]),
            include_unfiled: None,
            include_archived: None,
        };
        let moved = index.search_scoped("roadmap", 3, &scope_c, &lookup);
        assert_eq!(moved.hits.len(), 1);
        assert_eq!(moved.hits[0].artifact.call_id, "b-0");
        assert_eq!(moved.hits[0].project.as_deref(), Some("Project C"));
    }

    /// Concurrent artifact searches wait their turn on the single matching
    /// permit instead of failing with "artifact search is busy".
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_artifact_searches_queue_instead_of_failing() {
        use ::search::PageState;

        let dir = tempfile::tempdir().unwrap();
        let queries = ["alpha", "beta", "gamma", "café ✓ 日本"];
        let mut records = Vec::with_capacity(queries.len());
        let mut expected = Vec::with_capacity(queries.len());
        for (i, q) in queries.iter().enumerate() {
            let call_id = format!("c-{i}");
            let a = art(
                dir.path(),
                &call_id,
                &format!("doc-{i}.md"),
                1,
                10 + i as i64,
            );
            std::fs::write(&a.path, format!("{q} artifact runbook\n")).unwrap();
            records.push(a);
            expected.push((*q, call_id));
        }

        let cache = Arc::new(Cache::default());
        let index = ready(&cache, rows_fetch(Arc::new(Mutex::new(records)))).await;

        // Hold the single matching permit while firing 4 concurrent searches so
        // every caller genuinely contends for the semaphore.
        let held = cache.matching.clone().acquire_owned().await.unwrap();
        let releaser = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(held);
        });

        let pages = futures::future::join_all(expected.iter().map(|(q, _)| {
            let index = index.clone();
            let query = (*q).to_owned();
            cache.matched(move || index.search(&query, 10))
        }))
        .await;
        releaser.await.unwrap();

        for ((q, id), res) in expected.iter().zip(pages) {
            let page =
                res.unwrap_or_else(|e| panic!("query `{q}` failed instead of queueing: {e}"));
            assert_eq!(
                page.state,
                PageState::Ready,
                "query `{q}` did not return ready (notices: {:?})",
                page.notices
            );
            assert!(
                page.notices.is_empty(),
                "query `{q}` had notices: {:?}",
                page.notices
            );
            assert_eq!(page.hits.len(), 1, "query `{q}` expected 1 hit");
            assert_eq!(page.hits[0].artifact.call_id, *id);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn artifact_search_times_out_when_permit_held_past_bound() {
        use ::search::PageState;

        let dir = tempfile::tempdir().unwrap();
        let a = art(dir.path(), "c-timeout", "timeout.md", 1, 10);
        std::fs::write(&a.path, "alpha artifact runbook\n").unwrap();
        let cache = Arc::new(Cache::default());
        let index = ready(&cache, rows_fetch(Arc::new(Mutex::new(vec![a])))).await;

        let held = cache.matching.clone().acquire_owned().await.unwrap();
        let idx = index.clone();
        let err = cache
            .matched(move || idx.search("alpha", 10))
            .await
            .expect_err("held permit past bound must time out");
        assert!(
            err.contains("timed out waiting for another artifact search to finish; retry shortly"),
            "unexpected timeout error: {err}"
        );
        drop(held);

        let page = cache
            .matched(move || index.search("alpha", 10))
            .await
            .expect("search succeeds once permit is released");
        assert_eq!(page.state, PageState::Ready);
        assert_eq!(page.hits.len(), 1);
    }
}
