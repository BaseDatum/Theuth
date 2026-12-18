//! Agent tools for web archiving: `archive_page`, `archive_list`, `archive_read` (design doc 252 §7).
//!
//! Per owner sign-off (2026-12-18 01:20, §14 Q2), captures NEVER ask for approval — including
//! captures using the user's signed-in session and captures an agent starts on its own.
//! `archive_page` therefore has `Risk::ReadOnly` and `CREDENTIALED = false`.
//! Contacts, A2A peers and restricted sessions (`!tools::egress::lan()`) still get anonymous
//! fetches only and no tile access.

use std::sync::Arc;
use std::time::Duration;

use chrono::DateTime;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};
use webarchive::{CaptureInput, CaptureSource, RequestedFormats};

use super::store::{
    CaptureSummary, ListFilter, StoreCaptureParams, capture_and_store, capture_tile_dom,
    get_archive, list_archives, read_format,
};
use crate::store::Stores;

/// Maximum URLs accepted in one batch `archive_page(urls=[...])` call in Phase 1 (252 §13 P1).
pub const MAX_BATCH_URLS: usize = 10;

/// Maximum time `archive_page(wait=true)` waits before returning `pending` (252 §7.1, §9.5).
const WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Arguments of `archive_page` (design doc 252 §7.1).
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ArchivePageArgs {
    /// A single `http(s)` URL to archive.
    #[serde(default)]
    pub url: Option<String>,
    /// A batch of `http(s)` URLs to archive (≤ 10 in Phase 1).
    #[serde(default)]
    pub urls: Option<Vec<String>>,
    /// Open web view tile to capture: `"web:<id>"` (from `web_views()`) or `"current"` (the
    /// tile this session opened most recently).
    #[serde(default)]
    pub view: Option<String>,
    /// Formats to capture: default `["reader", "page", "shot"]`; `"minimal"` = reader + thumbnail only.
    #[serde(default)]
    pub formats: Option<Vec<String>>,
    /// Mark as "Saved for later" (`later=True`).
    #[serde(default)]
    pub later: bool,
    /// Optional lower-case tags (without `#`).
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Optional user note (e.g. `"remind me Friday"`).
    #[serde(default)]
    pub note: Option<String>,
    /// `None` = auto (use shared profile on wall or tile); `Some(false)` = strictly anonymous;
    /// `Some(true)` = include shared profile cookies for the page's registrable domain.
    #[serde(default)]
    pub signed_in: Option<bool>,
    /// Keep a new snapshot even when the reader text is unchanged since the latest snapshot.
    #[serde(default)]
    pub force: bool,
    /// `true` (default): wait up to 60 s for completion; `false`: start in background and return `pending`.
    #[serde(default = "default_wait")]
    pub wait: bool,
}

fn default_wait() -> bool {
    true
}

/// `archive_page`: capture one URL, a batch of URLs, or the user's open web view tile (252 §7.1).
pub struct ArchivePageTool {
    /// Durable + private artifact stores.
    pub stores: Arc<Stores>,
}

#[async_trait::async_trait]
impl Tool for ArchivePageTool {
    const NAME: &'static str = "archive_page";
    /// Read-only per design doc 252 §7.1 & owner sign-off Q2 (2026-12-18): writes only into
    /// theuth's own archive store and performs GETs; captures never ask for approval.
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    const CREDENTIALED: bool = false;
    type Args = ArchivePageArgs;

    fn description(&self) -> String {
        "Archive a web page (or batch of up to 10 URLs, or the page in the user's open `show_web` \
         tile via `view=\"current\"` or `view=\"web:<id>\"`) as an offline `webarchive` artifact \
         (reader markdown + HTML, single-file HTML with assets inlined, thumbnail, and tile \
         screenshot). Pass `later=True` for \"save this for later\", optional `tags`, `note`, \
         `formats` (default `[\"reader\",\"page\",\"shot\"]`, or `[\"minimal\"]`), `signed_in` \
         (`False` for anonymous), `force=True` to keep a new snapshot even when text is unchanged, \
         and `wait=False` to run in the background."
            .into()
    }

    async fn call(&self, args: ArchivePageArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let restricted = !tools::egress::lan();
        let formats = RequestedFormats::from_names(args.formats.as_deref());
        let tags = args.tags.unwrap_or_default();

        // Validate exactly one target source (`view`, `url`, or `urls`).
        let targets = usize::from(args.view.is_some())
            + usize::from(args.url.is_some())
            + usize::from(args.urls.as_ref().is_some_and(|u| !u.is_empty()));
        if targets == 0 {
            return Ok(ToolOutput::err(
                "archive_page: pass `url`, `urls`, or `view` (\"current\" or \"web:<id>\")",
            ));
        }
        if targets > 1 {
            return Ok(ToolOutput::err(
                "archive_page: pass only one of `url`, `urls`, or `view`",
            ));
        }

        // Batch capture (`urls`).
        if let Some(urls) = args.urls {
            if urls.len() > MAX_BATCH_URLS {
                return Ok(ToolOutput::err(format!(
                    "archive_page: batch size {} exceeds maximum of {MAX_BATCH_URLS} URLs",
                    urls.len()
                )));
            }
            let job_id = format!("archjob_{}", uuid::Uuid::now_v7());
            let mut handles = Vec::with_capacity(urls.len());
            for (idx, url) in urls.iter().enumerate() {
                let stores = self.stores.clone();
                let params = StoreCaptureParams {
                    session: Some(cx.session),
                    call_id: format!("{}-{}", cx.call_id, idx),
                    source: CaptureSource::Batch,
                    formats: formats.clone(),
                    later: args.later,
                    tags: tags.clone(),
                    note: args.note.clone(),
                    project: None,
                    signed_in: args.signed_in,
                    force: args.force,
                    restricted,
                };
                let url_owned = url.clone();
                let lan = !restricted;
                handles.push((
                    url_owned.clone(),
                    tokio::spawn(tools::egress::scope(lan, async move {
                        capture_and_store(
                            &stores,
                            CaptureInput::Url {
                                url: url_owned,
                                prefetched: None,
                            },
                            params,
                            None,
                        )
                        .await
                    })),
                ));
            }

            if !args.wait {
                let items: Vec<serde_json::Value> = urls
                    .iter()
                    .map(|u| serde_json::json!({ "status": "pending", "url": u }))
                    .collect();
                let payload = serde_json::json!({ "items": items, "job": job_id });
                return Ok(ToolOutput {
                    structured: Some(payload),
                    ..ToolOutput::ok(format!(
                        "started batch archive job {job_id} for {} URLs",
                        urls.len()
                    ))
                });
            }

            let mut results: Vec<serde_json::Value> = Vec::with_capacity(handles.len());
            let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
            for (url, handle) in handles {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    results.push(serde_json::json!({
                        "status": "pending",
                        "url": url,
                        "why": "still capturing in background"
                    }));
                    continue;
                }
                match tokio::time::timeout(remaining, handle).await {
                    Ok(Ok(Ok(summary))) => {
                        results.push(serde_json::to_value(&summary).unwrap_or_default());
                    }
                    Ok(Ok(Err(e))) => {
                        results.push(serde_json::json!({
                            "status": "failed",
                            "url": url,
                            "why": format!("{e:#}")
                        }));
                    }
                    Ok(Err(e)) => {
                        results.push(serde_json::json!({
                            "status": "failed",
                            "url": url,
                            "why": format!("task panicked: {e}")
                        }));
                    }
                    Err(_) => {
                        results.push(serde_json::json!({
                            "status": "pending",
                            "url": url,
                            "why": "still capturing in background"
                        }));
                    }
                }
            }
            let ok_count = results
                .iter()
                .filter(|v| matches!(v["status"].as_str(), Some("ok" | "unchanged" | "partial")))
                .count();
            let payload = serde_json::json!({ "items": results, "job": job_id });
            return Ok(ToolOutput {
                structured: Some(payload),
                ..ToolOutput::ok(format!(
                    "archived {ok_count} of {} URLs (job {job_id})",
                    urls.len()
                ))
            });
        }

        // Single tile or URL capture.
        let (input, source) = if let Some(view) = args.view {
            if restricted {
                return Ok(ToolOutput::err(
                    "archive_page: web view tile capture is not allowed in restricted sessions",
                ));
            }
            let rt = self.stores.durable().rt.clone();
            match capture_tile_dom(&rt, cx.session, &view, formats.shot).await {
                Ok(tile) => (CaptureInput::Tile(tile), CaptureSource::Tile),
                Err(e) => return Ok(ToolOutput::err(format!("archive_page: {e:#}"))),
            }
        } else {
            let url = args.url.unwrap_or_default();
            (
                CaptureInput::Url {
                    url,
                    prefetched: None,
                },
                CaptureSource::Url,
            )
        };

        let params = StoreCaptureParams {
            session: Some(cx.session),
            call_id: cx.call_id.clone(),
            source,
            formats,
            later: args.later,
            tags,
            note: args.note,
            project: None,
            signed_in: args.signed_in,
            force: args.force,
            restricted,
        };

        let stores = self.stores.clone();
        let initial_url_hint = match &input {
            CaptureInput::Url { url, .. } => url.clone(),
            CaptureInput::Tile(_) => "tile".to_owned(),
        };

        let lan = !restricted;
        let task = tokio::spawn(tools::egress::scope(lan, async move {
            capture_and_store(&stores, input, params, None).await
        }));

        if !args.wait {
            let payload = serde_json::json!({
                "status": "pending",
                "call_id": cx.call_id,
                "url": initial_url_hint,
                "later": args.later,
            });
            return Ok(ToolOutput {
                structured: Some(payload),
                ..ToolOutput::ok(format!("archiving {initial_url_hint} in background"))
            });
        }

        match tokio::time::timeout(WAIT_TIMEOUT, task).await {
            Ok(Ok(Ok(summary))) => {
                let text = format_capture_receipt(&summary);
                let structured = serde_json::to_value(&summary).ok();
                Ok(ToolOutput {
                    structured,
                    ..ToolOutput::ok(text)
                })
            }
            Ok(Ok(Err(e))) => Ok(ToolOutput::err(format!("archive_page: {e:#}"))),
            Ok(Err(e)) => Ok(ToolOutput::err(format!("archive_page: task failed: {e}"))),
            Err(_) => {
                let payload = serde_json::json!({
                    "status": "pending",
                    "call_id": cx.call_id,
                    "url": initial_url_hint,
                    "later": args.later,
                    "why": "capture still running in background after 60 s",
                });
                Ok(ToolOutput {
                    structured: Some(payload),
                    ..ToolOutput::ok(format!(
                        "archive of {initial_url_hint} is still running in the background"
                    ))
                })
            }
        }
    }
}

fn format_capture_receipt(s: &CaptureSummary) -> String {
    let mut line = format!(
        "archived {} ({}) · status {} · {} · {} words · archive {}",
        s.title,
        s.site,
        s.status,
        platform::fmt::bytes(s.bytes),
        s.words,
        s.archive
    );
    if s.later {
        line.push_str(" · later");
    }
    if s.credentialed {
        line.push_str(" · signed-in");
    }
    if let Some(why) = &s.why {
        line.push_str(&format!(" · {why}"));
    }
    line
}

/// Arguments of `archive_list` (design doc 252 §7.2).
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ArchiveListArgs {
    /// Free-text query run against the full-text index (title, site, byline, tags, note, body).
    #[serde(default)]
    pub query: Option<String>,
    /// Required tags (lower-case, no `#`).
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Filter by site / host substring (e.g. `"lwn.net"`).
    #[serde(default)]
    pub site: Option<String>,
    /// Filter to items marked "Saved for later".
    #[serde(default)]
    pub later: Option<bool>,
    /// Filter to unread items.
    #[serde(default)]
    pub unread: Option<bool>,
    /// Filter by status (`ok`/`preserved`, `partial`, `failed`, `pending`, `credentialed`).
    #[serde(default)]
    pub status: Option<String>,
    /// RFC 3339 timestamp lower bound.
    #[serde(default)]
    pub since: Option<String>,
    /// RFC 3339 timestamp upper bound.
    #[serde(default)]
    pub until: Option<String>,
    /// Filter by project label.
    #[serde(default)]
    pub project: Option<String>,
    /// Maximum items to return (default 20, max 200).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Pagination cursor from a previous `archive_list` response (`next`).
    #[serde(default)]
    pub cursor: Option<String>,
}

/// `archive_list`: find saved web archives by text, tags, site, status, or Later/unread (252 §7.2).
pub struct ArchiveListTool {
    /// Durable + private artifact stores.
    pub stores: Arc<Stores>,
}

fn parse_ts(raw: Option<&str>) -> Option<i64> {
    let s = raw?.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    s.parse::<i64>().ok()
}

#[async_trait::async_trait]
impl Tool for ArchiveListTool {
    const NAME: &'static str = "archive_list";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    type Args = ArchiveListArgs;

    fn description(&self) -> String {
        "Search and list saved offline web archives by full-text `query`, `tags`, `site`, \
         `later`, `unread`, `status`, `since`, `until`, or `project`. Use this before `read_url` \
         when the user asks about an article or page they saved."
            .into()
    }

    async fn call(&self, args: ArchiveListArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let state = self.stores.durable();
        let offset = args
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<u32>().ok())
            .unwrap_or(0);
        let filter = ListFilter {
            query: args.query,
            tags: args.tags.unwrap_or_default(),
            site: args.site,
            later: args.later,
            unread: args.unread,
            status: args.status,
            project: args.project,
            since: parse_ts(args.since.as_deref()),
            until: parse_ts(args.until.as_deref()),
            offline_only: false,
            limit: args.limit.unwrap_or(20),
            offset,
        };
        let res = match list_archives(state, filter).await {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(format!("archive_list: {e:#}"))),
        };

        let items_json: Vec<serde_json::Value> = res
            .items
            .iter()
            .map(|i| {
                let captured = DateTime::from_timestamp(i.captured_at, 0)
                    .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                    .unwrap_or_default();
                serde_json::json!({
                    "archive": i.id,
                    "url": i.url,
                    "title": i.title,
                    "site": i.site,
                    "tags": i.tags,
                    "later": i.later,
                    "read": i.read_at.is_some(),
                    "captured_at": captured,
                    "snapshots": i.snapshots,
                    "status": i.status,
                    "excerpt": i.snippet.as_ref().or(i.excerpt.as_ref()),
                    "offline_here": i.offline_here,
                })
            })
            .collect();
        let next = res.next_offset.map(|n| n.to_string());
        let structured = serde_json::json!({
            "items": items_json,
            "next": next,
            "total": res.total,
        });

        let summary = if res.items.is_empty() {
            "no saved web archives matched".to_owned()
        } else {
            let mut lines = Vec::with_capacity(res.items.len() + 1);
            lines.push(format!(
                "{} of {} saved archive(s):",
                res.items.len(),
                res.total
            ));
            for i in &res.items {
                lines.push(format!(
                    "- {} — {} ({}) [{} · {}]",
                    i.id,
                    i.title,
                    i.site,
                    i.status,
                    if i.offline_here { "offline" } else { "remote" }
                ));
            }
            lines.join("\n")
        };

        Ok(ToolOutput {
            structured: Some(structured),
            ..ToolOutput::ok(summary)
        })
    }
}

/// Arguments of `archive_read` (design doc 252 §7.3).
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ArchiveReadArgs {
    /// Archive id (`arc_…`), snapshot id, URL, or `theuth://archives/<id>` link.
    #[serde(rename = "ref")]
    pub reference: String,
    /// `"reader"` (markdown, default), `"text"` (plain text), or `"meta"` (manifest without blob names).
    #[serde(default = "default_read_format")]
    pub format: String,
    /// Specific snapshot manifest id; omit for the latest snapshot.
    #[serde(default)]
    pub snapshot: Option<String>,
    /// Character offset for paging `reader` / `text`.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum characters to return per call (default 20000).
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
}

fn default_read_format() -> String {
    "reader".to_owned()
}

fn default_max_chars() -> usize {
    20_000
}

/// `archive_read`: read the saved offline copy without touching the live network (252 §7.3).
pub struct ArchiveReadTool {
    /// Durable + private artifact stores.
    pub stores: Arc<Stores>,
}

#[async_trait::async_trait]
impl Tool for ArchiveReadTool {
    const NAME: &'static str = "archive_read";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    type Args = ArchiveReadArgs;

    fn description(&self) -> String {
        "Read a saved web archive completely offline (never fetches the live page). `ref` accepts \
         an archive id (`arc_…`), snapshot id, URL, or `theuth://archives/<id>`. `format` is \
         \"reader\" (markdown, default), \"text\" (plain text), or \"meta\" (manifest metadata \
         without internal blob paths). Supports `snapshot`, `offset`, and `max_chars` (default 20000)."
            .into()
    }

    async fn call(&self, args: ArchiveReadArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let state = self.stores.durable();
        let format = args.format.trim().to_ascii_lowercase();
        let detail = match get_archive(state, &args.reference, args.snapshot.as_deref()).await {
            Ok(d) => d,
            Err(e) => return Ok(ToolOutput::err(format!("archive_read: {e:#}"))),
        };

        if format == "meta" {
            let Some(manifest) = detail.manifest else {
                return Ok(ToolOutput::err(format!(
                    "unavailable: {} offline",
                    detail.item.engine
                )));
            };
            let meta = manifest.redacted_meta();
            let pretty = serde_json::to_string_pretty(&meta).unwrap_or_default();
            return Ok(ToolOutput {
                structured: Some(meta),
                ..ToolOutput::ok(pretty)
            });
        }

        if format != "reader" && format != "text" {
            return Ok(ToolOutput::err(format!(
                "archive_read: unsupported format '{format}' (use \"reader\", \"text\", or \"meta\")"
            )));
        }

        let payload = match read_format(
            state,
            &detail.item.id,
            "reader_md",
            args.snapshot.as_deref(),
        )
        .await
        {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("{e:#}"))),
        };

        let max_chars = args.max_chars.clamp(500, 100_000);
        let offset = args.offset.unwrap_or(0);
        let fetch_fmt = if format == "text" {
            web::fetch::FetchFormat::Text
        } else {
            web::fetch::FetchFormat::Markdown
        };
        let finished = web::fetch::finish(
            &payload.data,
            fetch_fmt,
            &web::fetch::PageOptions {
                max_chars,
                offset,
                compact: false,
            },
        );
        let snap_id = args
            .snapshot
            .or_else(|| detail.item.latest_snapshot.clone())
            .unwrap_or_default();
        let structured = serde_json::json!({
            "archive": detail.item.id,
            "snapshot": snap_id,
            "url": detail.item.url,
            "title": detail.item.title,
            "site": detail.item.site,
            "format": format,
            "content": finished.content,
            "next_offset": finished.cut.next_offset,
            "truncated": finished.cut.next_offset.is_some(),
        });
        let header = format!(
            "# {} ({})\nSource: {} · snapshot {}\n\n",
            detail.item.title, detail.item.site, detail.item.url, snap_id
        );
        Ok(ToolOutput {
            structured: Some(structured),
            ..ToolOutput::ok(format!("{header}{}", finished.content))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::State;
    use runtime::Runtime;

    #[test]
    fn archive_page_is_read_only_and_never_gates_on_credentials() {
        const {
            assert!(!ArchivePageTool::CREDENTIALED);
            assert!(ArchivePageTool::DIRECT);
        }
        assert_eq!(ArchivePageTool::RISK, Risk::ReadOnly);
        assert_eq!(ArchiveListTool::RISK, Risk::ReadOnly);
        assert_eq!(ArchiveReadTool::RISK, Risk::ReadOnly);
    }

    #[tokio::test]
    async fn archive_read_answers_unavailable_without_touching_network() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let state = Arc::new(State::open(dir.path(), rt, Vec::new()).await.unwrap());
        let stores = Arc::new(Stores::new(state.clone()));

        // Insert a replicated index row whose blobs belong to a remote offline engine.
        let formats = webarchive::Formats {
            reader_md: webarchive::FormatEntry {
                status: webarchive::FormatStatus::ok(),
                blob: Some("deadbeef00112233.md".into()),
                bytes: Some(123),
                ..Default::default()
            },
            ..Default::default()
        };
        sqlx::query(
            "INSERT INTO web_archives (id, url_key, url, title, site, latest_snapshot, snapshots, bytes, created_at, updated_at, deleted) \
             VALUES ('arc_remote', 'key1', 'https://example.invalid/offline', 'Remote Article', 'example.invalid', 'snap_remote', 1, 123, 100, 100, 0)",
        )
        .execute(state.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO web_archive_snapshots (id, archive_id, call_id, engine, captured_at, source, credentialed, status, formats, bytes, deleted) \
             VALUES ('snap_remote', 'arc_remote', 'call_r', 'engine-333', 100, 'url', 0, 'ok', ?, 123, 0)",
        )
        .bind(serde_json::to_string(&formats).unwrap())
        .execute(state.pool())
        .await
        .unwrap();

        let tool = ArchiveReadTool { stores };
        let out = tool
            .call(
                ArchiveReadArgs {
                    reference: "arc_remote".into(),
                    format: "reader".into(),
                    snapshot: None,
                    offset: None,
                    max_chars: 20_000,
                },
                ToolCx {
                    session: runtime::SessionId::new(),
                    call_id: "call_test_batch".to_owned(),
                    quiet: false,
                    resources: tools::SessionResources::durable_arc(dir.path()),
                    cancel: tools::CancellationToken::new(),
                    promote_after: None,
                },
            )
            .await
            .unwrap();
        assert!(out.is_error, "expected offline error, got: {}", out.content);
        assert!(
            out.content.contains("unavailable: engine-333 offline"),
            "got: {}",
            out.content
        );
    }
}
