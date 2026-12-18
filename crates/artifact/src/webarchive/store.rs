//! Durable web archive index, FTS5 search, deduplication, and offline blob reads (design doc 252 §6, §11, §12).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Utc;
use kameo::actor::ActorRef;
use parking_lot::Mutex;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tokio::sync::{Semaphore, broadcast};
use url::Url;
use web::fetch::Fetcher as WebFetcher;
use webarchive::{
    AssetCookiePolicy, CaptureInput, CaptureOptions, CaptureOutput, CaptureSource, FormatStatus,
    Formats, Manifest, PrefetchedHtml, RequestedFormats, STRICT_CSP, TileSnapshotInput,
    archive_filename, canonical_url_key, capture_page,
};

use crate::store::{State, Stores, sha16};
use crate::{Artifact, Kind};

/// Maximum concurrent captures per engine (252 §7.1, §9.5).
const MAX_CONCURRENT_CAPTURES: usize = 4;

/// Default engine-wide web archive blob budget (5 GB, 252 §5.4).
const DEFAULT_MAX_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Global per-engine concurrency gate (4 concurrent captures).
static CAPTURE_SEMAPHORE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_CONCURRENT_CAPTURES)));

/// Per-host 1-at-a-time locks so batch captures never hammer one host (252 §7.1).
static HOST_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

type InFlightSender = broadcast::Sender<Result<CaptureSummary, String>>;
type InFlightMap = HashMap<String, InFlightSender>;

/// In-flight captures keyed by `url_key` so concurrent captures of the same URL join one job (252 §6.3).
static IN_FLIGHT: LazyLock<Mutex<InFlightMap>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn host_lock(host: &str) -> Arc<tokio::sync::Mutex<()>> {
    HOST_LOCKS
        .lock()
        .entry(host.to_ascii_lowercase())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Tag count returned alongside [`WebArchiveListResult`] for Library chips.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WebArchiveTagCount {
    /// Lower-case tag name (no `#`).
    pub tag: String,
    /// Number of non-deleted archives carrying this tag.
    pub count: u32,
}

/// Filter chip counts for the Library `type:archive` view.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WebArchiveCounts {
    /// Total non-deleted archives.
    pub all: u32,
    /// Archives flagged "Saved for later".
    pub later: u32,
    /// Unread archives (`read_at IS NULL`).
    pub unread: u32,
    /// Archives whose latest snapshot status is `ok`.
    pub preserved: u32,
    /// Archives whose latest snapshot status is `partial`.
    pub partial: u32,
    /// Archives whose latest snapshot status is `failed`.
    pub failed: u32,
}

/// One item in `web_archive_list` / `archive_list` (252 §6.4, §7.2, §8.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WebArchiveListItem {
    /// Archive id (`arc_<uuidv7>`).
    pub id: String,
    /// Original / canonical URL.
    pub url: String,
    /// Canonical URL identity key.
    pub url_key: String,
    /// Display title.
    pub title: String,
    /// Display site (`lwn.net`).
    pub site: String,
    /// Short excerpt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    /// BCP 47 language code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Latest snapshot thumbnail blob filename (`<sha16>.jpg`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_blob: Option<String>,
    /// Latest snapshot manifest id (`<sha16>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_snapshot: Option<String>,
    /// Latest snapshot's artifact `call_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_call_id: Option<String>,
    /// Number of non-deleted snapshots.
    pub snapshots: u32,
    /// Latest snapshot total bytes across formats.
    pub bytes: u64,
    /// Saved for later flag.
    pub later: bool,
    /// Unix seconds when marked read; `None` if unread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<i64>,
    /// User note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Project label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Keep offline on every device.
    pub offline_pin: bool,
    /// Lower-case tags (no `#`).
    pub tags: Vec<String>,
    /// Latest snapshot status (`ok`, `partial`, `pending`, `failed`).
    pub status: String,
    /// Whether the latest snapshot used sign-in cookies or a signed-in tile.
    pub credentialed: bool,
    /// Unix seconds of the latest capture.
    pub captured_at: i64,
    /// Capturing engine id of the latest snapshot.
    pub engine: String,
    /// Format statuses and sizes of the latest snapshot.
    pub formats: Formats,
    /// True when the latest snapshot's primary blobs exist locally on this engine.
    pub offline_here: bool,
    /// FTS match snippet when a free-text `query` was supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    /// Failure / partial reason, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// Paginated reply of `web_archive_list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WebArchiveListResult {
    /// Matching items.
    pub items: Vec<WebArchiveListItem>,
    /// Total matching items before `limit`/`offset`.
    pub total: u32,
    /// Chip counts across all non-deleted archives.
    pub counts: WebArchiveCounts,
    /// Tag counts across all non-deleted archives.
    pub tags: Vec<WebArchiveTagCount>,
    /// Next offset when more rows remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
}

/// One snapshot row in [`WebArchiveDetail`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WebArchiveSnapshotRow {
    /// Manifest artifact id (`<sha16>`).
    pub id: String,
    /// Archive id (`arc_…`).
    pub archive_id: String,
    /// Artifact `call_id` that produced this snapshot.
    pub call_id: String,
    /// Owning session id, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Engine id that captured this snapshot.
    pub engine: String,
    /// Unix seconds when captured.
    pub captured_at: i64,
    /// Unix seconds when last re-checked unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    /// Capture source (`url`, `tile`, `batch`, `share`, `import`).
    pub source: String,
    /// Whether sign-in cookies or a signed-in tile were used.
    pub credentialed: bool,
    /// Derived status (`ok`, `partial`, `pending`, `failed`).
    pub status: String,
    /// Per-format entries.
    pub formats: Formats,
    /// Reader word count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<u32>,
    /// Total blob bytes.
    pub bytes: u64,
    /// Word count delta vs the previous snapshot (`+N` / `-N`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_delta: Option<i64>,
    /// True when this snapshot's primary blobs exist on this engine.
    pub offline_here: bool,
}

/// Full detail returned by `web_archive_get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WebArchiveDetail {
    /// Summary item.
    pub item: WebArchiveListItem,
    /// Every non-deleted snapshot of this archive, newest first.
    pub snapshots: Vec<WebArchiveSnapshotRow>,
    /// Parsed manifest of the selected (or latest) snapshot, if readable locally/over mesh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<Manifest>,
}

/// Format payload returned by `web_archive_read_format`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WebArchiveFormatPayload {
    /// Format key (`reader_md`, `reader_html`, `page_html`, `shot`, `thumb`, `pdf`, `image`).
    pub format: String,
    /// MIME type (`text/markdown`, `text/html`, `image/jpeg`, `application/pdf`, …).
    pub mime: String,
    /// `"utf8"` for text/HTML/markdown, `"base64"` for binary formats.
    pub encoding: String,
    /// Payload text or standard base64 string.
    pub data: String,
    /// Unencoded byte length.
    pub bytes: u64,
    /// Authoritative strict CSP for `page_html` (252 §10.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csp: Option<String>,
    /// True if a screenshot was truncated at 16 384 px.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    /// Pixel width (images/screenshots).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    /// Pixel height (images/screenshots).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
}

/// Summary returned by [`capture_and_store`] and `web_archive_capture` / `archive_page`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CaptureSummary {
    /// `"ok" | "partial" | "unchanged" | "pending" | "failed"`.
    pub status: String,
    /// Archive id (`arc_…`).
    pub archive: String,
    /// Snapshot manifest id (`<sha16>`).
    pub snapshot: String,
    /// Artifact `call_id`.
    pub call_id: String,
    /// Canonical or final URL.
    pub url: String,
    /// Page title.
    pub title: String,
    /// Site host.
    pub site: String,
    /// RFC 3339 capture timestamp.
    pub captured_at: String,
    /// Compact format status map (`reader`, `page`, `shot`, `pdf`).
    pub formats: HashMap<String, String>,
    /// Reader word count.
    pub words: u32,
    /// Total format bytes.
    pub bytes: u64,
    /// Whether sign-in cookies or a signed-in tile were used.
    pub credentialed: bool,
    /// Saved for later flag.
    pub later: bool,
    /// First ~400 chars of reader text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    /// Reason for `partial`, `failed`, or `unchanged`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// Query filter for [`list_archives`].
#[derive(Clone, Debug, Default)]
pub struct ListFilter {
    /// Free-text FTS5 query.
    pub query: Option<String>,
    /// Required tags (AND semantics, lower-case, no `#`).
    pub tags: Vec<String>,
    /// Site substring/exact filter.
    pub site: Option<String>,
    /// Filter by `later` flag.
    pub later: Option<bool>,
    /// Filter by unread (`read_at IS NULL`).
    pub unread: Option<bool>,
    /// Filter by latest snapshot status (`ok`/`preserved`, `partial`, `failed`, `pending`, `credentialed`).
    pub status: Option<String>,
    /// Filter by project label.
    pub project: Option<String>,
    /// Unix seconds lower bound (`captured_at >= since`).
    pub since: Option<i64>,
    /// Unix seconds upper bound (`captured_at <= until`).
    pub until: Option<i64>,
    /// Restrict to items whose blobs are present on this engine.
    pub offline_only: bool,
    /// Page size (default 20, max 200).
    pub limit: u32,
    /// Offset pagination.
    pub offset: u32,
}

/// Parameters for [`update_archive`].
#[derive(Clone, Debug, Default)]
pub struct UpdateParams {
    /// Set/clear `later`.
    pub later: Option<bool>,
    /// Set/clear `read` (`true` → `read_at = now`, `false` → `NULL`).
    pub read: Option<bool>,
    /// Tags to add (normalised lower-case, no `#`).
    pub tags_add: Vec<String>,
    /// Tags to remove.
    pub tags_remove: Vec<String>,
    /// Replace note (`Some("")` clears it).
    pub note: Option<String>,
    /// Replace project label (`Some("")` clears it).
    pub project: Option<String>,
    /// Set/clear `offline_pin`.
    pub offline_pin: Option<bool>,
}

/// Options for [`capture_and_store`].
#[derive(Clone, Debug)]
pub struct StoreCaptureParams {
    /// Owning chat session (`None` for Library/UI-triggered captures outside chat).
    pub session: Option<SessionId>,
    /// Artifact `call_id` (joins the chat card).
    pub call_id: String,
    /// Capture source (`url`, `tile`, `batch`, `share`, `import`).
    pub source: CaptureSource,
    /// Requested formats.
    pub formats: RequestedFormats,
    /// Set "Saved for later".
    pub later: bool,
    /// Initial tags.
    pub tags: Vec<String>,
    /// Optional user note.
    pub note: Option<String>,
    /// Optional project label.
    pub project: Option<String>,
    /// `None` = auto, `Some(false)` = strictly anonymous, `Some(true)` = use shared profile cookies.
    pub signed_in: Option<bool>,
    /// Keep a new snapshot even when `text_sha256` matches the latest snapshot.
    pub force: bool,
    /// Whether the calling session is restricted (contacts/A2A/no LAN grant): forces anonymous.
    pub restricted: bool,
}

fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#').to_ascii_lowercase();
    let cleaned: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/'))
        .take(48)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn tag_pk(archive_id: &str, tag: &str) -> String {
    format!("{archive_id}\x1f{tag}")
}

fn format_status_map(formats: &Formats) -> HashMap<String, String> {
    let mut m = HashMap::new();
    m.insert("reader".to_owned(), formats.reader_md.status.0.clone());
    m.insert("page".to_owned(), formats.page_html.status.0.clone());
    m.insert("shot".to_owned(), formats.shot.status.0.clone());
    m.insert("pdf".to_owned(), formats.pdf.status.0.clone());
    if let Some(img) = &formats.image {
        m.insert("image".to_owned(), img.status.0.clone());
    }
    m
}

fn engine_id(state: &State) -> String {
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "local".to_owned());
    if host.trim().is_empty() {
        state.owner_name().to_owned()
    } else {
        host.split('.').next().unwrap_or("local").to_owned()
    }
}

/// Check whether a snapshot's primary readable blobs are present locally on this engine.
pub fn is_offline_here(dir: &std::path::Path, formats: &Formats) -> bool {
    if let Some(blob) = &formats.pdf.blob
        && formats.page_html.status == FormatStatus::off()
    {
        return dir.join(blob).is_file();
    }
    if let Some(img) = &formats.image
        && let Some(blob) = &img.blob
        && formats.page_html.status == FormatStatus::off()
    {
        return dir.join(blob).is_file();
    }
    let reader_present = formats
        .reader_md
        .blob
        .as_deref()
        .is_some_and(|b| dir.join(b).is_file());
    let page_present = match (&formats.page_html.status, &formats.page_html.blob) {
        (s, Some(b)) if s.is_usable() => dir.join(b).is_file(),
        _ => true,
    };
    reader_present && page_present
}

/// Load a cookie header from the shared `webprofile` actor for `site` (eTLD+1), if any.
async fn load_site_cookie_header(url: &Url) -> Option<(String, String)> {
    let host = url.host_str()?;
    let site = webprofile::site_of(host);
    let actor = ActorRef::<webprofile::WebProfileActor>::lookup(webprofile::WEBPROFILE_ACTOR)
        .ok()
        .flatten()?;
    let loaded = actor
        .ask(webprofile::Load {
            sites: Some(vec![site.clone()]),
        })
        .await
        .ok()?;
    let now_s = Utc::now().timestamp();
    let is_https = url.scheme() == "https";
    let path = url.path();
    let host_lc = host.to_ascii_lowercase();
    let pairs: Vec<String> = loaded
        .sites
        .into_iter()
        .flat_map(|s| s.jar.cookies)
        .filter(|c| {
            if let Some(exp) = c.expires
                && exp > 0
                && exp < now_s
            {
                return false;
            }
            if c.secure && !is_https {
                return false;
            }
            let dom = c.domain.trim_start_matches('.').to_ascii_lowercase();
            let host_match = if c.host_only {
                host_lc == dom
            } else {
                host_lc == dom || host_lc.ends_with(&format!(".{dom}"))
            };
            let path_match = c.path.is_empty() || path.starts_with(&c.path);
            host_match && path_match
        })
        .map(|c| format!("{}={}", c.name, c.value))
        .collect();
    if pairs.is_empty() {
        None
    } else {
        Some((site, pairs.join("; ")))
    }
}

/// Sum bytes currently used by non-deleted web archive snapshots captured on this engine.
async fn local_archive_bytes(state: &State) -> u64 {
    sqlx::query_scalar::<_, Option<i64>>(
        "SELECT SUM(bytes) FROM web_archive_snapshots WHERE deleted = 0",
    )
    .fetch_one(state.pool())
    .await
    .ok()
    .flatten()
    .and_then(|v| u64::try_from(v).ok())
    .unwrap_or(0)
}

/// Look up the latest non-deleted snapshot of `url_key` in `state`.
async fn latest_for_url_key(
    state: &State,
    url_key: &str,
) -> anyhow::Result<
    Option<(
        String,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<String>,
    )>,
> {
    let row = sqlx::query(
        "SELECT a.id, a.latest_snapshot, s.text_sha256, s.captured_at, s.call_id \
         FROM web_archives a \
         LEFT JOIN web_archive_snapshots s ON s.id = a.latest_snapshot AND s.deleted = 0 \
         WHERE a.url_key = ? AND a.deleted = 0 \
         ORDER BY a.updated_at DESC LIMIT 1",
    )
    .bind(url_key)
    .fetch_optional(state.pool())
    .await?;
    Ok(row.map(|r| {
        (
            r.get::<String, _>(0),
            r.get::<Option<String>, _>(1),
            r.get::<Option<String>, _>(2),
            r.get::<Option<i64>, _>(3),
            r.get::<Option<String>, _>(4),
        )
    }))
}

/// Build a `web::fetch::Fetcher` using the engine's `[web]` config section.
pub fn web_fetcher_for(state: &State) -> Arc<WebFetcher> {
    let cfg: web::WebConfig = state
        .rt
        .section("web")
        .unwrap_or_else(|_| web::WebConfig::default());
    Arc::new(
        WebFetcher::from_config(&cfg)
            .or_else(|_| WebFetcher::new("theuth/1.0", 25 * 1024 * 1024, 10))
            .expect("web fetcher"),
    )
}

/// Re-exported for the binary's DOM renderer hook.
pub use webarchive::{
    CaptureVia as WebArchiveCaptureVia, PrefetchedHtml as WebArchivePrefetchedHtml,
};

/// Pluggable DOM renderer hook (registered by `theuth` binary using `scrape::Scrape::fetch_dom`
/// so `artifact` stays free of a compile-time dependency cycle with `scrape` -> `browser` -> `artifact`).
pub type DomFetcherFn = Arc<
    dyn Fn(
            runtime::Runtime,
            Url,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<PrefetchedHtml>> + Send>>
        + Send
        + Sync,
>;

static DOM_FETCHER: std::sync::OnceLock<DomFetcherFn> = std::sync::OnceLock::new();

/// Register the process-wide DOM renderer hook (e.g. backed by `scrape::Scrape::fetch_dom`).
pub fn set_dom_fetcher(f: DomFetcherFn) {
    let _ = DOM_FETCHER.set(f);
}

/// Capture a URL (or tile DOM) and persist blobs, manifest artifact, replicated index rows,
/// and FTS5 entry (design doc 252 §6, §9).
pub async fn capture_and_store(
    stores: &Arc<Stores>,
    input: CaptureInput,
    params: StoreCaptureParams,
    fetcher_override: Option<Arc<WebFetcher>>,
) -> anyhow::Result<CaptureSummary> {
    let state = match params.session {
        Some(sid) => stores
            .state_for(sid)
            .map_err(|e| anyhow::anyhow!("artifact store unavailable: {e}"))?,
        None => stores.durable().clone(),
    };
    let is_durable = state.is_durable();

    // Determine initial URL for dedupe & host pacing.
    let initial_url = match &input {
        CaptureInput::Url { url, .. } => url.clone(),
        CaptureInput::Tile(t) => serde_json::from_str::<serde_json::Value>(&t.snapshot_json)
            .ok()
            .and_then(|v| v["url"].as_str().map(str::to_owned))
            .unwrap_or_default(),
    };
    let url_key = canonical_url_key(&initial_url);

    // Concurrent capture dedupe (252 §6.3): join an in-flight capture of the same url_key on this engine.
    let (flight_tx, is_leader) = {
        let mut map = IN_FLIGHT.lock();
        if let Some(existing) = map.get(&url_key) {
            (existing.clone(), false)
        } else {
            let (tx, _) = broadcast::channel(4);
            map.insert(url_key.clone(), tx.clone());
            (tx, true)
        }
    };
    if !is_leader {
        let mut rx = flight_tx.subscribe();
        if let Ok(Ok(res)) = tokio::time::timeout(Duration::from_secs(120), rx.recv()).await {
            return res.map_err(|e| anyhow::anyhow!(e));
        }
    }

    let result = run_capture_leader(&state, is_durable, input, params, fetcher_override).await;

    IN_FLIGHT.lock().remove(&url_key);
    let _ = flight_tx.send(result.as_ref().cloned().map_err(|e| format!("{e:#}")));
    result
}

async fn run_capture_leader(
    state: &Arc<State>,
    is_durable: bool,
    mut input: CaptureInput,
    params: StoreCaptureParams,
    fetcher_override: Option<Arc<WebFetcher>>,
) -> anyhow::Result<CaptureSummary> {
    let _permit = CAPTURE_SEMAPHORE
        .acquire()
        .await
        .map_err(|_| anyhow::anyhow!("capture queue closed"))?;

    let initial_url = match &input {
        CaptureInput::Url { url, .. } => url.clone(),
        CaptureInput::Tile(t) => serde_json::from_str::<serde_json::Value>(&t.snapshot_json)
            .ok()
            .and_then(|v| v["url"].as_str().map(str::to_owned))
            .unwrap_or_default(),
    };
    let host = Url::parse(&initial_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned());
    let hlock = host_lock(&host);
    let _host_guard = hlock.lock().await;

    let fetcher = fetcher_override.unwrap_or_else(|| web_fetcher_for(state));
    let over_budget = if is_durable {
        local_archive_bytes(state).await >= DEFAULT_MAX_BYTES
    } else {
        false
    };

    // Resolve cookie policy (252 §9.3; owner sign-off Q2: captures never ask for approval).
    let parsed_initial = Url::parse(&initial_url).ok();
    let allow_cookies = !params.restricted && params.signed_in != Some(false);
    let mut cookie_policy = AssetCookiePolicy::anonymous();
    let mut credentialed = matches!(&input, CaptureInput::Tile(_));

    if allow_cookies
        && let Some(u) = &parsed_initial
        && (matches!(&input, CaptureInput::Tile(_)) || params.signed_in == Some(true))
        && let Some((site, header)) = load_site_cookie_header(u).await
    {
        cookie_policy = AssetCookiePolicy::for_site(site, header);
        credentialed = true;
    }

    // For URL captures without prefetched HTML and without an explicit test fetcher,
    // use the registered DOM renderer (backed by `scrape::Scrape::fetch_dom`) so SPAs render via obscura.
    if let CaptureInput::Url {
        url,
        prefetched: None,
    } = &input
        && let Ok(parsed) = Url::parse(url)
    {
        // Only escalate through scrape if not a direct PDF/image URL (we'll let capture_page handle those directly).
        let lower_path = parsed.path().to_ascii_lowercase();
        let likely_binary = [".pdf", ".png", ".jpg", ".jpeg", ".gif", ".webp"]
            .iter()
            .any(|e| lower_path.ends_with(e));
        if !likely_binary
            && !params.restricted
            && let Some(dom_fn) = DOM_FETCHER.get()
            && let Some(dom) = dom_fn(state.rt.clone(), parsed).await
            && !dom.html.trim().is_empty()
        {
            input = CaptureInput::Url {
                url: url.clone(),
                prefetched: Some(dom),
            };
        }
    }

    let prev_info = if is_durable {
        latest_for_url_key(state, &canonical_url_key(&initial_url)).await?
    } else {
        None
    };

    let mut opts = CaptureOptions {
        formats: params.formats.clone(),
        source: params.source,
        engine: engine_id(state),
        session: params.session.map(|s| s.to_string()),
        note: params.note.clone(),
        prev_snapshot: prev_info.as_ref().and_then(|(_, snap, ..)| snap.clone()),
        credentialed,
        cookie_policy,
        over_budget,
        ..CaptureOptions::default()
    };

    // Run the capture pipeline (with a 120 s hard ceiling, 252 §9.2).
    let mut output = tokio::time::timeout(
        Duration::from_secs(120),
        capture_page(input.clone(), fetcher.clone(), opts.clone()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("capture timed out after 120 s"))??;

    // Auto credentialed retry (252 §9.3, Q2 never ask): if an anonymous URL capture hit a
    // login/paywall wall and the shared profile has cookies for that site, retry once with cookies.
    if allow_cookies
        && !credentialed
        && params.signed_in.is_none()
        && matches!(input, CaptureInput::Url { .. })
        && output.manifest.why.as_deref().is_some_and(|w| {
            let l = w.to_ascii_lowercase();
            l.contains("login") || l.contains("paywall")
        })
        && let Some(u) = &parsed_initial
        && let Some((site, header)) = load_site_cookie_header(u).await
    {
        opts.credentialed = true;
        opts.cookie_policy = AssetCookiePolicy::for_site(site, header);
        if let CaptureInput::Url { url, .. } = input
            && let Ok(Ok(retried)) = tokio::time::timeout(
                Duration::from_secs(60),
                capture_page(
                    CaptureInput::Url {
                        url,
                        prefetched: None,
                    },
                    fetcher,
                    opts,
                ),
            )
            .await
        {
            output = retried;
        }
    }

    persist_capture(state, is_durable, output, &params).await
}

/// Persist blobs, artifact record, replicated index rows, and FTS5 entry (with unchanged dedupe).
pub async fn persist_capture(
    state: &Arc<State>,
    is_durable: bool,
    mut output: CaptureOutput,
    params: &StoreCaptureParams,
) -> anyhow::Result<CaptureSummary> {
    let now = Utc::now().timestamp();
    let url_key = output.manifest.url_key.clone();

    // Re-check latest snapshot against the final canonical `url_key`.
    let existing = if is_durable {
        latest_for_url_key(state, &url_key).await?
    } else {
        None
    };

    // Unchanged dedupe (252 §6.3): if text_sha256 equals latest snapshot and !force, update checked_at and return "unchanged".
    if is_durable
        && !params.force
        && let Some((archive_id, Some(snap_id), Some(prev_hash), prev_cap_at, prev_call_id)) =
            &existing
        && let Some(new_hash) = &output.manifest.text_sha256
        && new_hash == prev_hash
    {
        sqlx::query("UPDATE web_archive_snapshots SET checked_at = ?, hlc = NULL WHERE id = ?")
            .bind(now)
            .bind(snap_id)
            .execute(state.pool())
            .await?;

        // Still apply any new `later` flag, note, or tags the caller passed!
        if params.later || !params.tags.is_empty() || params.note.is_some() {
            let _ = update_archive(
                state,
                archive_id,
                UpdateParams {
                    later: params.later.then_some(true),
                    tags_add: params.tags.clone(),
                    note: params.note.clone(),
                    ..UpdateParams::default()
                },
            )
            .await;
        }

        let since = prev_cap_at
            .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
            .map(|dt| dt.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| "previous capture".to_owned());

        return Ok(CaptureSummary {
            status: "unchanged".to_owned(),
            archive: archive_id.clone(),
            snapshot: snap_id.clone(),
            call_id: prev_call_id
                .clone()
                .unwrap_or_else(|| params.call_id.clone()),
            url: output.manifest.final_url.clone(),
            title: output.manifest.title.clone(),
            site: output.manifest.site.clone(),
            captured_at: output.manifest.captured_at.clone(),
            formats: format_status_map(&output.manifest.formats),
            words: output.manifest.words,
            bytes: output.manifest.formats.total_bytes(),
            credentialed: output.manifest.credentialed,
            later: params.later,
            excerpt: output.manifest.excerpt.clone(),
            why: Some(format!("unchanged since {since}")),
        });
    }

    if let Some((_, Some(prev_snap), ..)) = &existing
        && output.manifest.prev.is_none()
    {
        output.manifest.prev = Some(prev_snap.clone());
        output.manifest_bytes = webarchive::enforce_manifest_budget(&mut output.manifest)?;
    }

    // Write all format blobs under `artifacts/` first.
    for (filename, bytes) in output.blobs.all_files() {
        state.put_blob_bytes(filename, bytes).await?;
    }

    let manifest_id = sha16(&output.manifest_bytes);
    let art_name = archive_filename(&output.manifest.final_url, &output.manifest.title);
    let thumb_blob = output.manifest.formats.thumb.blob.clone();

    // Commit the manifest as a `Kind::WebArchive` artifact record (publishing `ArtifactShown`).
    let session = params.session.unwrap_or(crate::export::EXPORT_SESSION);
    let artifact = state
        .commit_webarchive_record(
            session,
            params.call_id.clone(),
            art_name,
            output.manifest.title.clone(),
            output.manifest_bytes.clone(),
            thumb_blob.clone(),
            params.project.clone(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("commit webarchive record: {e}"))?;

    let archive_id = existing
        .as_ref()
        .map(|(id, ..)| id.clone())
        .unwrap_or_else(|| format!("arc_{}", uuid::Uuid::now_v7()));

    let status = output.manifest.derived_status();
    let total_bytes = output.manifest.formats.total_bytes();

    // Private sessions write only their private artifact record and NO replicated index row (252 §6.4).
    if is_durable {
        let formats_json = serde_json::to_string(&output.manifest.formats)?;
        let snapshot_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM web_archive_snapshots WHERE id = ?)")
                .bind(&manifest_id)
                .fetch_one(state.pool())
                .await?;

        if snapshot_exists {
            sqlx::query(
                "UPDATE web_archive_snapshots SET archive_id = ?, call_id = ?, session = ?, engine = ?, \
                 captured_at = ?, checked_at = ?, source = ?, credentialed = ?, status = ?, formats = ?, \
                 text_sha256 = ?, words = ?, bytes = ?, deleted = 0, hlc = NULL WHERE id = ?",
            )
            .bind(&archive_id)
            .bind(&artifact.call_id)
            .bind(params.session.map(|s| s.to_string()))
            .bind(&output.manifest.engine)
            .bind(now)
            .bind(now)
            .bind(output.manifest.source.as_str())
            .bind(i64::from(output.manifest.credentialed))
            .bind(status.as_str())
            .bind(&formats_json)
            .bind(&output.manifest.text_sha256)
            .bind(i64::from(output.manifest.words))
            .bind(i64::try_from(total_bytes).unwrap_or(i64::MAX))
            .bind(&manifest_id)
            .execute(state.pool())
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO web_archive_snapshots \
                 (id, archive_id, call_id, session, engine, captured_at, checked_at, source, \
                  credentialed, status, formats, text_sha256, words, bytes, deleted, hlc) \
                 VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,0,NULL)",
            )
            .bind(&manifest_id)
            .bind(&archive_id)
            .bind(&artifact.call_id)
            .bind(params.session.map(|s| s.to_string()))
            .bind(&output.manifest.engine)
            .bind(now)
            .bind(now)
            .bind(output.manifest.source.as_str())
            .bind(i64::from(output.manifest.credentialed))
            .bind(status.as_str())
            .bind(&formats_json)
            .bind(&output.manifest.text_sha256)
            .bind(i64::from(output.manifest.words))
            .bind(i64::try_from(total_bytes).unwrap_or(i64::MAX))
            .execute(state.pool())
            .await?;
        }

        let snap_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM web_archive_snapshots WHERE archive_id = ? AND deleted = 0",
        )
        .bind(&archive_id)
        .fetch_one(state.pool())
        .await?;

        let resolved_project = params.project.clone().or(artifact.project.clone());
        if existing.is_some() {
            sqlx::query(
                "UPDATE web_archives SET url = ?, title = ?, site = ?, excerpt = ?, lang = ?, \
                 thumb_blob = COALESCE(?, thumb_blob), latest_snapshot = ?, snapshots = ?, bytes = ?, \
                 later = CASE WHEN ? = 1 THEN 1 ELSE later END, \
                 note = COALESCE(?, note), project = COALESCE(?, project), \
                 updated_at = ?, deleted = 0, hlc = NULL WHERE id = ?",
            )
            .bind(&output.manifest.final_url)
            .bind(&output.manifest.title)
            .bind(&output.manifest.site)
            .bind(&output.manifest.excerpt)
            .bind(&output.manifest.lang)
            .bind(&thumb_blob)
            .bind(&manifest_id)
            .bind(snap_count)
            .bind(i64::try_from(total_bytes).unwrap_or(i64::MAX))
            .bind(i64::from(params.later))
            .bind(&params.note)
            .bind(&resolved_project)
            .bind(now)
            .bind(&archive_id)
            .execute(state.pool())
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO web_archives \
                 (id, url_key, url, title, site, excerpt, lang, thumb_blob, latest_snapshot, \
                  snapshots, bytes, later, read_at, note, project, offline_pin, created_at, updated_at, deleted, hlc) \
                 VALUES (?,?,?,?,?,?,?,?,?,?,?,?,NULL,?,?,0,?,?,0,NULL)",
            )
            .bind(&archive_id)
            .bind(&url_key)
            .bind(&output.manifest.final_url)
            .bind(&output.manifest.title)
            .bind(&output.manifest.site)
            .bind(&output.manifest.excerpt)
            .bind(&output.manifest.lang)
            .bind(&thumb_blob)
            .bind(&manifest_id)
            .bind(snap_count)
            .bind(i64::try_from(total_bytes).unwrap_or(i64::MAX))
            .bind(i64::from(params.later))
            .bind(&params.note)
            .bind(&resolved_project)
            .bind(now)
            .bind(now)
            .execute(state.pool())
            .await?;
        }

        for raw_tag in &params.tags {
            if let Some(tag) = normalize_tag(raw_tag) {
                let pk = tag_pk(&archive_id, &tag);
                sqlx::query(
                    "INSERT INTO web_archive_tags (id, archive_id, tag, deleted, hlc) \
                     VALUES (?,?,?,0,NULL) \
                     ON CONFLICT(id) DO UPDATE SET deleted = 0, hlc = NULL",
                )
                .bind(pk)
                .bind(&archive_id)
                .bind(&tag)
                .execute(state.pool())
                .await?;
            }
        }

        // Update engine-local FTS5 row for the latest snapshot.
        let body_md = output
            .blobs
            .reader_md
            .as_ref()
            .map(|(_, b, _)| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        reindex_archive_fts(
            state,
            &archive_id,
            &manifest_id,
            &output.manifest.title,
            &output.manifest.site,
            output.manifest.byline.as_deref().unwrap_or(""),
            output.manifest.note.as_deref().unwrap_or(""),
            &body_md,
        )
        .await?;
    }

    Ok(CaptureSummary {
        status: status.as_str().to_owned(),
        archive: archive_id,
        snapshot: manifest_id,
        call_id: artifact.call_id,
        url: output.manifest.final_url,
        title: output.manifest.title,
        site: output.manifest.site,
        captured_at: output.manifest.captured_at,
        formats: format_status_map(&output.manifest.formats),
        words: output.manifest.words,
        bytes: total_bytes,
        credentialed: output.manifest.credentialed,
        later: params.later,
        excerpt: output.manifest.excerpt,
        why: output.manifest.why,
    })
}

#[allow(clippy::too_many_arguments)]
async fn reindex_archive_fts(
    state: &State,
    archive_id: &str,
    snapshot_id: &str,
    title: &str,
    site: &str,
    byline: &str,
    note: &str,
    body: &str,
) -> anyhow::Result<()> {
    let tags = tags_for_archive(state, archive_id).await?;
    let tags_str = tags.join(" ");
    sqlx::query("DELETE FROM web_archive_fts WHERE archive = ?")
        .bind(archive_id)
        .execute(state.pool())
        .await?;
    sqlx::query(
        "INSERT INTO web_archive_fts (snapshot, archive, title, site, byline, tags, note, body) \
         VALUES (?,?,?,?,?,?,?,?)",
    )
    .bind(snapshot_id)
    .bind(archive_id)
    .bind(title)
    .bind(site)
    .bind(byline)
    .bind(tags_str)
    .bind(note)
    .bind(body)
    .execute(state.pool())
    .await?;
    Ok(())
}

async fn tags_for_archive(state: &State, archive_id: &str) -> anyhow::Result<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT tag FROM web_archive_tags WHERE archive_id = ? AND deleted = 0 ORDER BY tag ASC",
    )
    .bind(archive_id)
    .fetch_all(state.pool())
    .await?;
    Ok(rows.into_iter().map(|(t,)| t).collect())
}

/// Build an FTS5 MATCH expression safely from user free text.
fn build_fts_query(raw: &str) -> Option<String> {
    let terms: Vec<String> = raw
        .split_whitespace()
        .filter_map(|tok| {
            let clean: String = tok
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            (!clean.is_empty()).then(|| format!("\"{clean}\"*"))
        })
        .collect();
    (!terms.is_empty()).then(|| terms.join(" AND "))
}

/// List and search archives from the replicated index + FTS5 (252 §7.2, §8.3, §12.2).
pub async fn list_archives(
    state: &State,
    filter: ListFilter,
) -> anyhow::Result<WebArchiveListResult> {
    let limit = filter.limit.clamp(1, 200);
    let offset = filter.offset;

    // Fetch all tags grouped by archive_id (fast, small replicated table).
    let tag_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.archive_id, t.tag \
         FROM web_archive_tags t \
         INNER JOIN web_archives a ON a.id = t.archive_id AND a.deleted = 0 \
         WHERE t.deleted = 0 \
         ORDER BY t.tag ASC",
    )
    .fetch_all(state.pool())
    .await?;
    let mut tags_by_archive: HashMap<String, Vec<String>> = HashMap::new();
    let mut tag_counts_map: HashMap<String, u32> = HashMap::new();
    for (aid, tag) in tag_rows {
        *tag_counts_map.entry(tag.clone()).or_insert(0) += 1;
        tags_by_archive.entry(aid).or_default().push(tag);
    }
    let mut tag_counts: Vec<WebArchiveTagCount> = tag_counts_map
        .into_iter()
        .map(|(tag, count)| WebArchiveTagCount { tag, count })
        .collect();
    tag_counts.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.tag.cmp(&b.tag)));

    // Optional FTS5 query → archive_id -> (rank, snippet).
    let fts_hits: Option<HashMap<String, (f64, Option<String>)>> =
        if let Some(q) = filter.query.as_deref().and_then(build_fts_query) {
            let rows = sqlx::query(
                "SELECT archive, bm25(web_archive_fts) AS score, \
                        snippet(web_archive_fts, 7, '', '', '…', 24) AS snip \
                 FROM web_archive_fts WHERE web_archive_fts MATCH ?",
            )
            .bind(&q)
            .fetch_all(state.pool())
            .await
            .unwrap_or_default();
            let mut m = HashMap::new();
            for r in rows {
                let aid: String = r.get(0);
                let score: f64 = r.get(1);
                let snip: Option<String> = r.get(2);
                m.insert(aid, (score, snip.filter(|s| !s.trim().is_empty())));
            }
            Some(m)
        } else {
            None
        };

    // Read all non-deleted archives joined with their latest snapshot.
    let rows = sqlx::query(
        "SELECT a.id, a.url, a.url_key, a.title, a.site, a.excerpt, a.lang, a.thumb_blob, \
                a.latest_snapshot, a.snapshots, a.bytes, a.later, a.read_at, a.note, a.project, \
                a.offline_pin, a.updated_at, \
                s.call_id, s.engine, s.captured_at, s.credentialed, s.status, s.formats \
         FROM web_archives a \
         LEFT JOIN web_archive_snapshots s ON s.id = a.latest_snapshot AND s.deleted = 0 \
         WHERE a.deleted = 0 \
         ORDER BY COALESCE(s.captured_at, a.updated_at, 0) DESC, a.id DESC",
    )
    .fetch_all(state.pool())
    .await?;

    let mut counts = WebArchiveCounts::default();
    let mut matched: Vec<(f64, WebArchiveListItem)> = Vec::new();
    let req_tags: Vec<String> = filter
        .tags
        .iter()
        .filter_map(|t| normalize_tag(t))
        .collect();
    let query_lower = filter
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    for r in rows {
        let id: String = r.get(0);
        let url: String = r.get::<Option<String>, _>(1).unwrap_or_default();
        let url_key: String = r.get::<Option<String>, _>(2).unwrap_or_default();
        let title: String = r
            .get::<Option<String>, _>(3)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| url.clone());
        let site: String = r.get::<Option<String>, _>(4).unwrap_or_default();
        let excerpt: Option<String> = r.get(5);
        let lang: Option<String> = r.get(6);
        let thumb_blob: Option<String> = r.get(7);
        let latest_snapshot: Option<String> = r.get(8);
        let snapshots = u32::try_from(r.get::<Option<i64>, _>(9).unwrap_or(0)).unwrap_or(0);
        let bytes = u64::try_from(r.get::<Option<i64>, _>(10).unwrap_or(0)).unwrap_or(0);
        let later = r.get::<Option<i64>, _>(11).unwrap_or(0) != 0;
        let read_at: Option<i64> = r.get(12);
        let note: Option<String> = r.get(13);
        let project: Option<String> = r.get(14);
        let offline_pin = r.get::<Option<i64>, _>(15).unwrap_or(0) != 0;
        let updated_at = r.get::<Option<i64>, _>(16).unwrap_or(0);
        let latest_call_id: Option<String> = r.get(17);
        let engine: String = r
            .get::<Option<String>, _>(18)
            .unwrap_or_else(|| "local".to_owned());
        let captured_at = r.get::<Option<i64>, _>(19).unwrap_or(updated_at);
        let credentialed = r.get::<Option<i64>, _>(20).unwrap_or(0) != 0;
        let status: String = r
            .get::<Option<String>, _>(21)
            .unwrap_or_else(|| "ok".to_owned());
        let formats_str: Option<String> = r.get(22);
        let formats: Formats = formats_str
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let why = formats
            .reader_md
            .reason
            .clone()
            .or_else(|| formats.page_html.reason.clone());
        let tags = tags_by_archive.remove(&id).unwrap_or_default();
        let offline_here = is_offline_here(&state.dir, &formats);

        counts.all += 1;
        if later {
            counts.later += 1;
        }
        if read_at.is_none() {
            counts.unread += 1;
        }
        match status.as_str() {
            "ok" => counts.preserved += 1,
            "partial" => counts.partial += 1,
            "failed" => counts.failed += 1,
            _ => {}
        }

        // Apply filters.
        if let Some(want_later) = filter.later
            && later != want_later
        {
            continue;
        }
        if let Some(want_unread) = filter.unread
            && read_at.is_none() != want_unread
        {
            continue;
        }
        if let Some(st) = filter
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let ok = match st {
                "ok" | "preserved" => status == "ok",
                "partial" => status == "partial",
                "failed" => status == "failed",
                "pending" | "capturing" => status == "pending",
                "credentialed" => credentialed,
                "later" => later,
                "unread" => read_at.is_none(),
                "read" => read_at.is_some(),
                other => status == other,
            };
            if !ok {
                continue;
            }
        }
        if let Some(site_f) = filter
            .site
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !site
                .to_ascii_lowercase()
                .contains(&site_f.to_ascii_lowercase())
        {
            continue;
        }
        if let Some(proj_f) = filter
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && project.as_deref() != Some(proj_f)
        {
            continue;
        }
        if let Some(since) = filter.since
            && captured_at < since
        {
            continue;
        }
        if let Some(until) = filter.until
            && captured_at > until
        {
            continue;
        }
        if filter.offline_only && !offline_here {
            continue;
        }
        if !req_tags.is_empty() && !req_tags.iter().all(|rt| tags.iter().any(|t| t == rt)) {
            continue;
        }

        let (rank, snippet) = if let Some(hits) = &fts_hits {
            if let Some((score, snip)) = hits.get(&id) {
                (*score, snip.clone())
            } else if let Some(ql) = &query_lower {
                // Fallback metadata match for engines that replicated index rows without local FTS body yet.
                let hay = format!(
                    "{} {} {} {} {}",
                    title,
                    site,
                    excerpt.as_deref().unwrap_or(""),
                    note.as_deref().unwrap_or(""),
                    tags.join(" ")
                )
                .to_ascii_lowercase();
                if hay.contains(ql) {
                    (0.0, excerpt.clone())
                } else {
                    continue;
                }
            } else {
                continue;
            }
        } else {
            (0.0, None)
        };

        matched.push((
            rank,
            WebArchiveListItem {
                id,
                url,
                url_key,
                title,
                site,
                excerpt,
                lang,
                thumb_blob,
                latest_snapshot,
                latest_call_id,
                snapshots,
                bytes,
                later,
                read_at,
                note,
                project,
                offline_pin,
                tags,
                status,
                credentialed,
                captured_at,
                engine,
                formats,
                offline_here,
                snippet,
                why,
            },
        ));
    }

    if fts_hits.is_some() {
        matched.sort_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.captured_at.cmp(&a.1.captured_at))
        });
    }

    let total = u32::try_from(matched.len()).unwrap_or(u32::MAX);
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    let page_items: Vec<WebArchiveListItem> = matched
        .into_iter()
        .skip(start)
        .take(limit as usize)
        .map(|(_, item)| item)
        .collect();
    let next_offset = if start.saturating_add(page_items.len()) < total as usize {
        Some(offset.saturating_add(limit))
    } else {
        None
    };

    Ok(WebArchiveListResult {
        items: page_items,
        total,
        counts,
        tags: tag_counts,
        next_offset,
    })
}

/// Resolve any user/agent reference (`arc_…`, `theuth://archives/<id>`, snapshot id, artifact `call_id`, or URL)
/// to an `(archive_id, optional_snapshot_id)` pair.
pub async fn resolve_ref(state: &State, raw_ref: &str) -> anyhow::Result<(String, Option<String>)> {
    let r = raw_ref.trim();
    let r = r
        .strip_prefix("theuth://archives/")
        .or_else(|| r.strip_prefix("/archives/"))
        .unwrap_or(r);
    let (base, frag_snap) = match r.split_once('#') {
        Some((b, f)) => (b, f.strip_prefix("snapshot=").map(str::to_owned)),
        None => (r, None),
    };

    // 1. Direct archive id match.
    if let Some((aid,)) =
        sqlx::query_as::<_, (String,)>("SELECT id FROM web_archives WHERE id = ? AND deleted = 0")
            .bind(base)
            .fetch_optional(state.pool())
            .await?
    {
        return Ok((aid, frag_snap));
    }

    // 2. Snapshot id match.
    if let Some((aid, sid)) = sqlx::query_as::<_, (String, String)>(
        "SELECT archive_id, id FROM web_archive_snapshots WHERE id = ? AND deleted = 0",
    )
    .bind(base)
    .fetch_optional(state.pool())
    .await?
    {
        return Ok((aid, Some(sid)));
    }

    // 3. Artifact `call_id` match.
    if let Some((aid, sid)) = sqlx::query_as::<_, (String, String)>(
        "SELECT archive_id, id FROM web_archive_snapshots WHERE call_id = ? AND deleted = 0 LIMIT 1",
    )
    .bind(base)
    .fetch_optional(state.pool())
    .await?
    {
        return Ok((aid, Some(sid)));
    }

    // 4. URL match via canonical key.
    if base.starts_with("http://") || base.starts_with("https://") {
        let key = canonical_url_key(base);
        if let Some((aid,)) = sqlx::query_as::<_, (String,)>(
            "SELECT id FROM web_archives WHERE url_key = ? AND deleted = 0 LIMIT 1",
        )
        .bind(key)
        .fetch_optional(state.pool())
        .await?
        {
            return Ok((aid, frag_snap));
        }
    }

    anyhow::bail!("web archive not found: {raw_ref}")
}

/// Fetch one blob from local storage, falling back to the mesh (NEVER the live internet, 252 §7.3).
pub async fn read_blob_offline_or_mesh(
    state: &State,
    blob_name: &str,
    owner_engine: &str,
) -> anyhow::Result<Vec<u8>> {
    let local = state.dir.join(blob_name);
    if tokio::fs::try_exists(&local).await.unwrap_or(false) {
        return Ok(tokio::fs::read(&local).await?);
    }
    match crate::mesh::fetch_blob(&state.dir, blob_name, None).await {
        Ok(path) => Ok(tokio::fs::read(&path).await?),
        Err(_) => anyhow::bail!("unavailable: {owner_engine} offline"),
    }
}

/// Load a snapshot's manifest JSON from local storage (or mesh), never touching the live internet.
pub async fn read_manifest(
    state: &State,
    snapshot_id: &str,
    owner_engine: &str,
) -> anyhow::Result<Manifest> {
    let blob_name = format!("{snapshot_id}.json");
    let bytes = read_blob_offline_or_mesh(state, &blob_name, owner_engine).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Get full archive details + snapshot history + selected manifest (252 §8.2).
pub async fn get_archive(
    state: &State,
    raw_ref: &str,
    snapshot_override: Option<&str>,
) -> anyhow::Result<WebArchiveDetail> {
    let (archive_id, resolved_snap) = resolve_ref(state, raw_ref).await?;
    let wanted_snap = snapshot_override.map(str::to_owned).or(resolved_snap);

    let list = list_archives(
        state,
        ListFilter {
            limit: 200,
            ..ListFilter::default()
        },
    )
    .await?;
    let item = list
        .items
        .into_iter()
        .find(|i| i.id == archive_id)
        .ok_or_else(|| anyhow::anyhow!("web archive not found: {archive_id}"))?;

    let snap_rows = sqlx::query(
        "SELECT id, archive_id, call_id, session, engine, captured_at, checked_at, source, \
                credentialed, status, formats, words, bytes \
         FROM web_archive_snapshots \
         WHERE archive_id = ? AND deleted = 0 \
         ORDER BY captured_at DESC, id DESC",
    )
    .bind(&archive_id)
    .fetch_all(state.pool())
    .await?;

    let mut snapshots: Vec<WebArchiveSnapshotRow> = Vec::with_capacity(snap_rows.len());
    for r in snap_rows {
        let formats_str: Option<String> = r.get(10);
        let formats: Formats = formats_str
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let offline_here = is_offline_here(&state.dir, &formats);
        snapshots.push(WebArchiveSnapshotRow {
            id: r.get(0),
            archive_id: r.get(1),
            call_id: r.get::<Option<String>, _>(2).unwrap_or_default(),
            session: r.get(3),
            engine: r
                .get::<Option<String>, _>(4)
                .unwrap_or_else(|| "local".to_owned()),
            captured_at: r.get::<Option<i64>, _>(5).unwrap_or(0),
            checked_at: r.get(6),
            source: r
                .get::<Option<String>, _>(7)
                .unwrap_or_else(|| "url".to_owned()),
            credentialed: r.get::<Option<i64>, _>(8).unwrap_or(0) != 0,
            status: r
                .get::<Option<String>, _>(9)
                .unwrap_or_else(|| "ok".to_owned()),
            formats,
            words: r
                .get::<Option<i64>, _>(11)
                .and_then(|v| u32::try_from(v).ok()),
            bytes: u64::try_from(r.get::<Option<i64>, _>(12).unwrap_or(0)).unwrap_or(0),
            word_delta: None,
            offline_here,
        });
    }

    // Compute word deltas against each snapshot's immediate predecessor (older entry).
    for i in 0..snapshots.len() {
        if let (Some(curr), Some(prev)) = (
            snapshots[i].words,
            snapshots.get(i + 1).and_then(|s| s.words),
        ) {
            snapshots[i].word_delta = Some(i64::from(curr) - i64::from(prev));
        }
    }

    let target_snap = wanted_snap
        .as_deref()
        .and_then(|id| snapshots.iter().find(|s| s.id == id))
        .or_else(|| snapshots.first());

    let manifest = if let Some(s) = target_snap {
        read_manifest(state, &s.id, &s.engine).await.ok()
    } else {
        None
    };

    Ok(WebArchiveDetail {
        item,
        snapshots,
        manifest,
    })
}

/// Read one captured format of an archive/snapshot from local blobs or mesh (NEVER live network).
pub async fn read_format(
    state: &State,
    raw_ref: &str,
    format: &str,
    snapshot_override: Option<&str>,
) -> anyhow::Result<WebArchiveFormatPayload> {
    let detail = get_archive(state, raw_ref, snapshot_override).await?;
    let snap = snapshot_override
        .and_then(|id| detail.snapshots.iter().find(|s| s.id == id))
        .or_else(|| detail.snapshots.first())
        .ok_or_else(|| anyhow::anyhow!("archive has no snapshots"))?;

    let (entry, mime, is_text, csp) = match format {
        "reader_md" | "reader" => (&snap.formats.reader_md, "text/markdown", true, None),
        "reader_html" => (&snap.formats.reader_html, "text/html", true, None),
        "page_html" | "page" => (
            &snap.formats.page_html,
            "text/html",
            true,
            Some(STRICT_CSP.to_owned()),
        ),
        "shot" | "screenshot" => (&snap.formats.shot, "image/jpeg", false, None),
        "thumb" | "thumbnail" => (&snap.formats.thumb, "image/jpeg", false, None),
        "pdf" => (&snap.formats.pdf, "application/pdf", false, None),
        "image" => {
            let img = snap
                .formats
                .image
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("format image not present"))?;
            let mime = img
                .blob
                .as_deref()
                .map(|b| crate::kind::mime(Kind::Image, b))
                .unwrap_or_else(|| "image/jpeg".to_owned());
            let blob_name = img
                .blob
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("format image unavailable ({})", img.status.0))?;
            let bytes = read_blob_offline_or_mesh(state, blob_name, &snap.engine).await?;
            return Ok(WebArchiveFormatPayload {
                format: "image".to_owned(),
                mime,
                encoding: "base64".to_owned(),
                bytes: bytes.len() as u64,
                data: BASE64.encode(&bytes),
                csp: None,
                truncated: None,
                w: img.w,
                h: img.h,
            });
        }
        other => anyhow::bail!("unknown format '{other}'"),
    };

    let blob_name = entry
        .blob
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("format {format} unavailable ({})", entry.status.0))?;
    let bytes = read_blob_offline_or_mesh(state, blob_name, &snap.engine).await?;
    let byte_len = bytes.len() as u64;
    let (encoding, data) = if is_text {
        let mut s = String::from_utf8_lossy(&bytes).into_owned();
        if csp.is_some() && !s.contains(STRICT_CSP) {
            s = webarchive::inject_strict_csp(&s);
        }
        ("utf8".to_owned(), s)
    } else {
        ("base64".to_owned(), BASE64.encode(&bytes))
    };

    Ok(WebArchiveFormatPayload {
        format: format.to_owned(),
        mime: mime.to_owned(),
        encoding,
        data,
        bytes: byte_len,
        csp,
        truncated: entry.truncated,
        w: entry.w,
        h: entry.h,
    })
}

/// Update mutable archive metadata (`later`, `read`, `tags`, `note`, `project`, `offline_pin`).
pub async fn update_archive(
    state: &State,
    raw_ref: &str,
    params: UpdateParams,
) -> anyhow::Result<WebArchiveListItem> {
    let (archive_id, _) = resolve_ref(state, raw_ref).await?;
    let now = Utc::now().timestamp();

    if let Some(later) = params.later {
        sqlx::query("UPDATE web_archives SET later = ?, updated_at = ?, hlc = NULL WHERE id = ?")
            .bind(i64::from(later))
            .bind(now)
            .bind(&archive_id)
            .execute(state.pool())
            .await?;
    }
    if let Some(read) = params.read {
        let read_at = read.then_some(now);
        sqlx::query("UPDATE web_archives SET read_at = ?, updated_at = ?, hlc = NULL WHERE id = ?")
            .bind(read_at)
            .bind(now)
            .bind(&archive_id)
            .execute(state.pool())
            .await?;
    }
    if let Some(note) = &params.note {
        let val = (!note.trim().is_empty()).then(|| note.trim().to_owned());
        sqlx::query("UPDATE web_archives SET note = ?, updated_at = ?, hlc = NULL WHERE id = ?")
            .bind(val)
            .bind(now)
            .bind(&archive_id)
            .execute(state.pool())
            .await?;
    }
    if let Some(project) = &params.project {
        let val = (!project.trim().is_empty()).then(|| project.trim().to_owned());
        sqlx::query("UPDATE web_archives SET project = ?, updated_at = ?, hlc = NULL WHERE id = ?")
            .bind(val)
            .bind(now)
            .bind(&archive_id)
            .execute(state.pool())
            .await?;
    }
    if let Some(pin) = params.offline_pin {
        sqlx::query(
            "UPDATE web_archives SET offline_pin = ?, updated_at = ?, hlc = NULL WHERE id = ?",
        )
        .bind(i64::from(pin))
        .bind(now)
        .bind(&archive_id)
        .execute(state.pool())
        .await?;
    }
    for raw in &params.tags_add {
        if let Some(tag) = normalize_tag(raw) {
            let pk = tag_pk(&archive_id, &tag);
            sqlx::query(
                "INSERT INTO web_archive_tags (id, archive_id, tag, deleted, hlc) \
                 VALUES (?,?,?,0,NULL) \
                 ON CONFLICT(id) DO UPDATE SET deleted = 0, hlc = NULL",
            )
            .bind(pk)
            .bind(&archive_id)
            .bind(&tag)
            .execute(state.pool())
            .await?;
        }
    }
    for raw in &params.tags_remove {
        if let Some(tag) = normalize_tag(raw) {
            let pk = tag_pk(&archive_id, &tag);
            sqlx::query("UPDATE web_archive_tags SET deleted = 1, hlc = NULL WHERE id = ?")
                .bind(pk)
                .execute(state.pool())
                .await?;
        }
    }

    // Refresh FTS tags/note if changed.
    if !params.tags_add.is_empty() || !params.tags_remove.is_empty() || params.note.is_some() {
        let detail = get_archive(state, &archive_id, None).await?;
        if let Some(snap_id) = detail.item.latest_snapshot.as_deref() {
            let body = read_format(state, &archive_id, "reader_md", Some(snap_id))
                .await
                .map(|p| p.data)
                .unwrap_or_default();
            let byline = detail
                .manifest
                .as_ref()
                .and_then(|m| m.byline.as_deref())
                .unwrap_or("");
            let _ = reindex_archive_fts(
                state,
                &archive_id,
                snap_id,
                &detail.item.title,
                &detail.item.site,
                byline,
                detail.item.note.as_deref().unwrap_or(""),
                &body,
            )
            .await;
        }
        return Ok(detail.item);
    }

    Ok(get_archive(state, &archive_id, None).await?.item)
}

/// Tombstone one snapshot or an entire archive in the replicated tables and clean FTS5 (252 §7.5, §11).
pub async fn delete_archive(
    state: &State,
    raw_ref: &str,
    snapshot_id: Option<&str>,
) -> anyhow::Result<bool> {
    let (archive_id, resolved_snap) = resolve_ref(state, raw_ref).await?;
    let target_snap = snapshot_id.or(resolved_snap.as_deref());
    let now = Utc::now().timestamp();

    if let Some(snap_id) = target_snap {
        sqlx::query(
            "UPDATE web_archive_snapshots SET deleted = 1, hlc = NULL WHERE id = ? AND archive_id = ?",
        )
        .bind(snap_id)
        .bind(&archive_id)
        .execute(state.pool())
        .await?;

        let remaining: Option<(String, i64)> = sqlx::query_as(
            "SELECT id, bytes FROM web_archive_snapshots WHERE archive_id = ? AND deleted = 0 \
             ORDER BY captured_at DESC LIMIT 1",
        )
        .bind(&archive_id)
        .fetch_optional(state.pool())
        .await?;

        if let Some((next_snap, next_bytes)) = remaining {
            let cnt: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM web_archive_snapshots WHERE archive_id = ? AND deleted = 0",
            )
            .bind(&archive_id)
            .fetch_one(state.pool())
            .await?;
            sqlx::query(
                "UPDATE web_archives SET latest_snapshot = ?, snapshots = ?, bytes = ?, updated_at = ?, hlc = NULL WHERE id = ?",
            )
            .bind(next_snap)
            .bind(cnt)
            .bind(next_bytes)
            .bind(now)
            .bind(&archive_id)
            .execute(state.pool())
            .await?;
            return Ok(true);
        }
    }

    // Whole archive deletion (or last snapshot deleted): tombstone archive, snapshots, tags, and FTS.
    sqlx::query("UPDATE web_archives SET deleted = 1, updated_at = ?, hlc = NULL WHERE id = ?")
        .bind(now)
        .bind(&archive_id)
        .execute(state.pool())
        .await?;
    sqlx::query("UPDATE web_archive_snapshots SET deleted = 1, hlc = NULL WHERE archive_id = ?")
        .bind(&archive_id)
        .execute(state.pool())
        .await?;
    sqlx::query("UPDATE web_archive_tags SET deleted = 1, hlc = NULL WHERE archive_id = ?")
        .bind(&archive_id)
        .execute(state.pool())
        .await?;
    sqlx::query("DELETE FROM web_archive_fts WHERE archive = ?")
        .bind(&archive_id)
        .execute(state.pool())
        .await?;

    Ok(true)
}

/// Collect all blob stems referenced by non-deleted web archive snapshots and thumbnails for [`State::sweep`].
pub async fn live_blob_stems(pool: &sqlx::SqlitePool) -> anyhow::Result<HashSet<String>> {
    let mut live = HashSet::new();
    let snaps: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT id, formats FROM web_archive_snapshots WHERE deleted = 0")
            .fetch_all(pool)
            .await?;
    for (id, formats_json) in snaps {
        live.insert(id);
        if let Some(json) = formats_json
            && let Ok(formats) = serde_json::from_str::<Formats>(&json)
        {
            for blob in formats.blob_names() {
                if let Some(stem) = blob.split('.').next() {
                    live.insert(stem.to_owned());
                }
            }
        }
    }
    let thumbs: Vec<(Option<String>,)> = sqlx::query_as(
        "SELECT thumb_blob FROM web_archives WHERE deleted = 0 AND thumb_blob IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    for (thumb,) in thumbs {
        if let Some(t) = thumb
            && let Some(stem) = t.split('.').next()
        {
            live.insert(stem.to_owned());
        }
    }
    Ok(live)
}

/// Capture live DOM + stitched viewport screenshots from an open web view tile (252 §9.1, §13 P1).
pub async fn capture_tile_dom(
    rt: &runtime::Runtime,
    session: SessionId,
    view: &str,
    want_shot: bool,
) -> anyhow::Result<TileSnapshotInput> {
    let view_id = if view.eq_ignore_ascii_case("current") {
        crate::webview::latest_tile_for_session(session)
            .map(|(id, _)| id)
            .ok_or_else(|| anyhow::anyhow!("no web view tile is open in this session"))?
    } else {
        crate::webview::view_id(view)
            .ok_or_else(|| anyhow::anyhow!("invalid web view tile id '{view}'"))?
    };

    let script = format!("JSON.stringify({})", webarchive::SNAPSHOT_SCRIPT);
    let dom_out = crate::webview::call(
        rt,
        session,
        &view_id,
        false,
        crate::webview::WebViewOp::Script,
        serde_json::json!({ "source": script, "world": "page" }),
        Duration::from_secs(20),
    )
    .await;

    let snapshot_json = match dom_out {
        crate::webview::CallOutcome::Done { result, .. } => match result {
            serde_json::Value::String(s) => s,
            other => serde_json::to_string(&other)?,
        },
        crate::webview::CallOutcome::Failed(reason) => {
            anyhow::bail!("tile DOM capture failed: {reason}")
        }
        crate::webview::CallOutcome::NoClient => {
            anyhow::bail!("no connected client holds tile web:{view_id}")
        }
        crate::webview::CallOutcome::TimedOut => {
            anyhow::bail!("tile DOM capture timed out on web:{view_id}")
        }
    };

    let mut screenshots = Vec::new();
    if want_shot {
        // Measure page scroll height vs viewport height; capture up to 12 stitched viewport frames.
        let dims = crate::webview::call(
            rt,
            session,
            &view_id,
            false,
            crate::webview::WebViewOp::Script,
            serde_json::json!({
                "source": "(() => ({ scrollY: window.scrollY, vh: window.innerHeight || 800, sh: Math.max(document.documentElement.scrollHeight, document.body ? document.body.scrollHeight : 0) }))()",
                "world": "page"
            }),
            Duration::from_secs(5),
        )
        .await;
        let (orig_y, vh, sh) = match dims {
            crate::webview::CallOutcome::Done { result, .. } => (
                result["scrollY"].as_f64().unwrap_or(0.0),
                result["vh"].as_f64().unwrap_or(800.0).max(200.0),
                result["sh"].as_f64().unwrap_or(800.0).max(200.0),
            ),
            _ => (0.0, 800.0, 800.0),
        };
        let steps = ((sh / vh).ceil() as usize).clamp(1, 12);
        for i in 0..steps {
            if steps > 1 {
                let y = (i as f64) * vh;
                let _ = crate::webview::call(
                    rt,
                    session,
                    &view_id,
                    false,
                    crate::webview::WebViewOp::Script,
                    serde_json::json!({
                        "source": format!("window.scrollTo(0, {y}); true"),
                        "world": "page"
                    }),
                    Duration::from_secs(3),
                )
                .await;
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
            let snap = crate::webview::call(
                rt,
                session,
                &view_id,
                false,
                crate::webview::WebViewOp::Snapshot,
                serde_json::json!({}),
                Duration::from_secs(10),
            )
            .await;
            if let crate::webview::CallOutcome::Done { png: Some(b64), .. } = snap
                && let Ok(bytes) = BASE64.decode(b64.trim())
            {
                screenshots.push(bytes);
            }
        }
        if steps > 1 {
            let _ = crate::webview::call(
                rt,
                session,
                &view_id,
                false,
                crate::webview::WebViewOp::Script,
                serde_json::json!({
                    "source": format!("window.scrollTo(0, {orig_y}); true"),
                    "world": "page"
                }),
                Duration::from_secs(3),
            )
            .await;
        }
    }

    Ok(TileSnapshotInput {
        snapshot_json,
        screenshots,
    })
}

/// Read the thumbnail path of a `Kind::WebArchive` artifact for chat channel pictures (252 §6.1, §8.1).
pub async fn channel_thumbnail_path(artifact: &Artifact) -> Option<PathBuf> {
    if artifact.kind != Kind::WebArchive {
        return None;
    }
    if let Some(p) = &artifact.preview
        && tokio::fs::try_exists(p).await.unwrap_or(false)
    {
        return Some(p.clone());
    }
    let bytes = tokio::fs::read(&artifact.path).await.ok()?;
    let manifest: Manifest = serde_json::from_slice(&bytes).ok()?;
    let thumb = manifest.formats.thumb.blob?;
    let path = artifact.path.parent()?.join(thumb);
    tokio::fs::try_exists(&path).await.ok()?.then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::Runtime;
    use sha2::Digest as _;
    use webarchive::CaptureVia;

    fn sample_output(url: &str, title: &str, md: &str) -> CaptureOutput {
        let mut blobs = webarchive::CaptureBlobs::default();
        let md_bytes = md.as_bytes().to_vec();
        let md_sha = hex::encode(sha2::Sha256::digest(&md_bytes));
        let md_blob = format!("{}.md", &md_sha[..16]);
        blobs.reader_md = Some((md_blob.clone(), md_bytes.clone(), md_sha.clone()));

        let page_html = format!(
            "<!doctype html><html><head><meta http-equiv=\"Content-Security-Policy\" content=\"{STRICT_CSP}\"></head><body><h1>{title}</h1><p>{md}</p></body></html>"
        );
        let page_bytes = page_html.into_bytes();
        let page_sha = hex::encode(sha2::Sha256::digest(&page_bytes));
        let page_blob = format!("{}.html", &page_sha[..16]);
        blobs.page_html = Some((page_blob.clone(), page_bytes.clone(), page_sha.clone()));

        let formats = Formats {
            reader_md: webarchive::FormatEntry {
                status: FormatStatus::ok(),
                blob: Some(md_blob),
                bytes: Some(md_bytes.len() as u64),
                sha256: Some(md_sha),
                ..Default::default()
            },
            page_html: webarchive::FormatEntry {
                status: FormatStatus::ok(),
                blob: Some(page_blob),
                bytes: Some(page_bytes.len() as u64),
                sha256: Some(page_sha),
                ..Default::default()
            },
            ..Formats::default()
        };

        let mut manifest = Manifest {
            v: 1,
            url: url.to_owned(),
            final_url: url.to_owned(),
            canonical: url.to_owned(),
            url_key: canonical_url_key(url),
            title: title.to_owned(),
            site: "lwn.net".to_owned(),
            byline: Some("J. Corbet".to_owned()),
            lang: Some("en".to_owned()),
            published: None,
            modified: None,
            excerpt: Some(md.chars().take(120).collect()),
            words: md.split_whitespace().count() as u32,
            reading_min: 1,
            http: webarchive::HttpMeta {
                status: 200,
                content_type: "text/html".to_owned(),
            },
            captured_at: Utc::now().to_rfc3339(),
            engine: "test-engine".to_owned(),
            session: None,
            source: CaptureSource::Url,
            via: CaptureVia::Fetch,
            credentialed: false,
            formats,
            skipped: Vec::new(),
            skipped_truncated: None,
            links: Vec::new(),
            text_sha256: Some(webarchive::normalize_text_sha256(md)),
            prev: None,
            note: Some("read Friday".to_owned()),
            why: None,
        };
        let manifest_bytes = webarchive::enforce_manifest_budget(&mut manifest).unwrap();
        CaptureOutput {
            manifest,
            manifest_bytes,
            blobs,
        }
    }

    #[tokio::test]
    async fn persist_dedupe_fts_and_sweep_preserve_blobs_after_session_delete() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let state = Arc::new(State::open(dir.path(), rt, Vec::new()).await.unwrap());
        let session = SessionId::new();

        let out1 = sample_output(
            "https://lwn.net/Articles/42/?utm_source=rss",
            "Two-phase borrows in Rust",
            "Polonius solves the two-phase borrow loop problem cleanly.",
        );
        let params = StoreCaptureParams {
            session: Some(session),
            call_id: "call_1".into(),
            source: CaptureSource::Url,
            formats: RequestedFormats::default(),
            later: true,
            tags: vec!["#Rust".into(), "compilers".into()],
            note: Some("read Friday".into()),
            project: None,
            signed_in: None,
            force: false,
            restricted: false,
        };
        let sum1 = persist_capture(&state, true, out1, &params).await.unwrap();
        assert_eq!(sum1.status, "ok");

        // Re-capturing unchanged text with tracking params stripped returns "unchanged".
        let out_same = sample_output(
            "https://lwn.net/Articles/42/",
            "Two-phase borrows in Rust",
            "Polonius   solves\nthe two-phase borrow loop problem cleanly.",
        );
        let sum_same = persist_capture(
            &state,
            true,
            out_same,
            &StoreCaptureParams {
                call_id: "call_2".into(),
                ..params.clone()
            },
        )
        .await
        .unwrap();
        assert_eq!(sum_same.status, "unchanged");
        assert_eq!(sum_same.archive, sum1.archive);

        // FTS5 finds it by body keyword and tag.
        let found = list_archives(
            &state,
            ListFilter {
                query: Some("Polonius".into()),
                tags: vec!["rust".into()],
                later: Some(true),
                limit: 20,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(found.items.len(), 1);
        assert!(found.items[0].offline_here);

        // Deleting the chat session removes its artifact card row, but sweep MUST keep archive blobs alive (252 Q6).
        state.delete_session(session).await.unwrap();
        let removed = state.sweep().await.unwrap();
        assert_eq!(removed, 0, "sweep deleted live web archive blobs!");

        // Offline format read still works and returns strict CSP on page_html.
        let page = read_format(&state, &sum1.archive, "page_html", None)
            .await
            .unwrap();
        assert_eq!(page.csp.as_deref(), Some(STRICT_CSP));
        assert!(page.data.contains(STRICT_CSP));

        // Tombstoning the archive lets sweep clean its blobs.
        assert!(delete_archive(&state, &sum1.archive, None).await.unwrap());
        let removed_after = state.sweep().await.unwrap();
        assert!(
            removed_after >= 2,
            "expected deleted archive blobs to be swept"
        );
    }

    #[tokio::test]
    async fn replica_attach_accepts_web_archive_tables() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let state = Arc::new(State::open(dir.path(), rt, Vec::new()).await.unwrap());
        let replica_engine = replica::Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let _handle = replica_engine
            .attach(state.pool(), crate::webarchive::REPLICATED_TABLES)
            .await
            .expect("replica::attach must succeed on web archive tables");
    }

    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn two_engines_replicate_web_archive_index_and_fetch_reader_blob_over_mesh() {
        use replica::{
            ALPN_ARTIFACTS, ALPN_RECORDS, ALPN_RECORDS2, ByteStream, Engine, PeerEvent, PeerId,
            Transport,
        };
        use std::collections::HashMap;
        use std::sync::Mutex;
        use tokio::sync::{broadcast, mpsc};

        type Inbound = (PeerId, Box<dyn ByteStream>);

        #[derive(Default)]
        struct Switch {
            inboxes: Mutex<HashMap<(PeerId, String), mpsc::UnboundedSender<Inbound>>>,
            peers: Mutex<Vec<PeerId>>,
        }

        struct LoopTransport {
            me: PeerId,
            switch: Arc<Switch>,
            inboxes:
                Mutex<HashMap<String, Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>>>>,
            events: broadcast::Sender<PeerEvent>,
        }

        impl LoopTransport {
            fn new(name: &str, switch: &Arc<Switch>) -> Arc<Self> {
                let me = PeerId(name.to_owned());
                let mut rxs = HashMap::new();
                for alpn in [ALPN_RECORDS, ALPN_RECORDS2, ALPN_ARTIFACTS] {
                    let (tx, rx) = mpsc::unbounded_channel();
                    switch
                        .inboxes
                        .lock()
                        .unwrap()
                        .insert((me.clone(), alpn.to_owned()), tx);
                    rxs.insert(alpn.to_owned(), Arc::new(tokio::sync::Mutex::new(rx)));
                }
                switch.peers.lock().unwrap().push(me.clone());
                Arc::new(Self {
                    me,
                    switch: switch.clone(),
                    inboxes: Mutex::new(rxs),
                    events: broadcast::channel(32).0,
                })
            }
        }

        #[async_trait::async_trait]
        impl Transport for LoopTransport {
            fn peers(&self) -> Vec<PeerId> {
                self.switch
                    .peers
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|p| **p != self.me)
                    .cloned()
                    .collect()
            }

            async fn open(&self, peer: &PeerId, alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
                let (mine, theirs) = tokio::io::duplex(1 << 20);
                let to = self
                    .switch
                    .inboxes
                    .lock()
                    .unwrap()
                    .get(&(peer.clone(), alpn.to_owned()))
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("no inbox for {peer} {alpn}"))?;
                to.send((self.me.clone(), Box::new(theirs)))
                    .map_err(|_| anyhow::anyhow!("peer closed"))?;
                Ok(Box::new(mine))
            }

            async fn accept(&self, alpn: &str) -> anyhow::Result<Inbound> {
                let rx = self
                    .inboxes
                    .lock()
                    .unwrap()
                    .get(alpn)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("unsupported alpn {alpn}"))?;
                rx.lock()
                    .await
                    .recv()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("switch closed"))
            }

            fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
                self.events.subscribe()
            }
        }

        let switch = Arc::new(Switch::default());
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();

        let rt_a = Runtime::new(figment::Figment::new(), dir_a.path().to_path_buf());
        let rt_b = Runtime::new(figment::Figment::new(), dir_b.path().to_path_buf());

        let state_a = Arc::new(
            State::open(dir_a.path(), rt_a.clone(), Vec::new())
                .await
                .unwrap(),
        );
        let state_b = Arc::new(
            State::open(dir_b.path(), rt_b.clone(), Vec::new())
                .await
                .unwrap(),
        );

        let eng_a = Engine::open(&dir_a.path().join("replica.sqlite"))
            .await
            .unwrap();
        let eng_b = Engine::open(&dir_b.path().join("replica.sqlite"))
            .await
            .unwrap();
        let _h_a = eng_a
            .attach(state_a.pool(), crate::webarchive::REPLICATED_TABLES)
            .await
            .unwrap();
        let _h_b = eng_b
            .attach(state_b.pool(), crate::webarchive::REPLICATED_TABLES)
            .await
            .unwrap();

        let tr_a = LoopTransport::new("peer-a", &switch);
        let tr_b = LoopTransport::new("peer-b", &switch);
        eng_a.register_transport(tr_a.clone());
        eng_b.register_transport(tr_b.clone());

        // Start mesh artifact blob server on Engine A.
        let stores_a = Arc::new(crate::Stores::new(state_a.clone()));
        let server_task = tokio::spawn(crate::mesh::serve_on(rt_a.clone(), tr_a.clone(), stores_a));

        // Notify peers of connection.
        let _ = tr_a.events.send(PeerEvent::Connected(tr_b.me.clone()));
        let _ = tr_b.events.send(PeerEvent::Connected(tr_a.me.clone()));

        // Persist a web archive on Engine A only.
        let expected_md = "Replicated archive body fetched over the mesh without live internet.";
        let out = sample_output(
            "https://lwn.net/Articles/777/",
            "Replicated Web Archive",
            expected_md,
        );
        let params = StoreCaptureParams {
            session: Some(SessionId::new()),
            call_id: "call_rep_1".into(),
            source: CaptureSource::Url,
            formats: RequestedFormats::default(),
            later: true,
            tags: vec!["mesh".into()],
            note: None,
            project: None,
            signed_in: None,
            force: false,
            restricted: false,
        };
        let summary = persist_capture(&state_a, true, out, &params).await.unwrap();

        // Wait for Engine B to observe the replicated index row and snapshot.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let detail_b = loop {
            if let Ok(detail) = get_archive(&state_b, &summary.archive, None).await
                && !detail.snapshots.is_empty()
                && detail.item.tags.iter().any(|t| t == "mesh")
            {
                break detail;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "Engine B did not replicate web archive {} in time",
                summary.archive
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };

        assert_eq!(detail_b.item.title, "Replicated Web Archive");
        assert!(
            !detail_b.item.offline_here,
            "Engine B should not hold the blob locally before mesh fetch"
        );

        let reader_blob = detail_b.snapshots[0]
            .formats
            .reader_md
            .blob
            .as_deref()
            .expect("replicated snapshot has reader_md blob name");

        // Fetch reader_md blob from Engine A over the loopback mesh transport (no live network).
        let fetched_path = crate::mesh::fetch_blob_with_blobs(
            tr_b.as_ref(),
            &state_b.dir,
            reader_blob,
            Some(&tr_a.me),
            None,
        )
        .await
        .expect("mesh fetch_blob_with_blobs must transfer reader_md blob");

        let bytes = tokio::fs::read(&fetched_path).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&bytes), expected_md);

        // Now Engine B reads the format completely offline from its local cache.
        let payload = read_format(&state_b, &summary.archive, "reader_md", None)
            .await
            .unwrap();
        assert_eq!(payload.data, expected_md);

        rt_a.shutdown.cancel();
        let _ = server_task.await;
    }
}
