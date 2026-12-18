//! `feed_fetch` (design doc 249 §4.1, §9.2): read-only conditional HTTP GET
//! plus RSS 0.9x/1.0/2.0, Atom and JSON Feed parsing in Rust.
//!
//! One registration serves both ordinary agent sessions and Deck scripts.
//! HTTP/parse/network/policy outcomes are returned as structured data
//! (`outcome: ...`, `is_error: false`) rather than raising exceptions.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tools::{Risk, Tool, ToolCx, ToolOutput};
use url::Url;

use crate::fetch::{FetchError, Fetcher, RawFeedResponse, collapse_ws};

/// Maximum response body size in bytes (1 MiB, 249 §4.1).
pub const MAX_BYTES: usize = 1 << 20;
/// Whole-call deadline including redirects and optional discovery hop.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Default item cap when `max_items` is omitted.
pub const DEFAULT_MAX_ITEMS: usize = 60;
/// Hard ceiling on returned items per call.
pub const MAX_ITEMS_CAP: usize = 200;
/// Maximum plain-text summary characters per item (249 §4.1).
pub const MAX_SUMMARY_CHARS: usize = 1_500;

/// User-Agent sent by `feed_fetch` (249 §4.1).
#[must_use]
pub fn feed_user_agent() -> String {
    format!(
        "theuth-feeds/{} (+https://theuth.io)",
        platform::version::get()
    )
}

/// Arguments for [`FeedFetchTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct FeedFetchArgs {
    /// Absolute http(s) feed URL (or site URL when `discover` is true).
    pub url: String,
    /// Previous `ETag` validator, sent as `If-None-Match`.
    #[serde(default)]
    pub etag: Option<String>,
    /// Previous `Last-Modified` validator, sent as `If-Modified-Since`.
    #[serde(default)]
    pub last_modified: Option<String>,
    /// Maximum items returned, newest first (default 60, max 200).
    #[serde(default)]
    pub max_items: Option<usize>,
    /// When true, resolve an HTML site URL via `<link rel="alternate">` discovery.
    #[serde(default)]
    pub discover: Option<bool>,
}

/// Structured outcome of a `feed_fetch` call (249 §4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedOutcome {
    /// Parsed feed returned in `feed` and `items`.
    Ok,
    /// Server returned `304 Not Modified`.
    NotModified,
    /// Server returned `429` or `503` with `Retry-After`.
    RateLimited,
    /// Server returned `410 Gone`.
    Gone,
    /// Server returned `404 Not Found`.
    NotFound,
    /// Server returned `401` or `403`.
    Forbidden,
    /// Server returned `5xx` or a transport/DNS error occurred.
    ServerError,
    /// Request timed out.
    Timeout,
    /// Target returned a non-feed document (e.g. HTML without a discoverable feed).
    NotAFeed,
    /// Feed document was malformed and could not be parsed.
    ParseError,
    /// Response body exceeded 1 MiB.
    TooLarge,
    /// Blocked by SSRF guard, invalid URL/scheme, or session egress policy.
    Blocked,
}

/// Feed-level metadata returned on `outcome: "ok"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeedMeta {
    /// One of `"rss2"`, `"rss1"`, `"atom"`, `"jsonfeed"`.
    pub kind: String,
    /// Feed title, if present.
    pub title: Option<String>,
    /// Feed homepage link (`http(s)`), if present.
    pub link: Option<String>,
    /// Feed language tag, if present.
    pub lang: Option<String>,
}

/// One parsed feed item (249 §4.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeedItem {
    /// Explicit `guid` / Atom `id` / JSON Feed `id` when present in the feed.
    pub guid: Option<String>,
    /// Item article link (`http(s)`), resolved against the feed URL when relative.
    pub link: Option<String>,
    /// Plain-text title.
    pub title: Option<String>,
    /// Plain-text summary (HTML stripped, entities decoded, ≤ 1 500 chars).
    pub summary: String,
    /// First author name, if present.
    pub author: Option<String>,
    /// Publication timestamp in RFC 3339, if present and parseable.
    pub published: Option<String>,
    /// Last-updated timestamp in RFC 3339, if present and parseable.
    pub updated: Option<String>,
    /// Distinct non-empty category labels.
    pub categories: Vec<String>,
    /// True when the feed provided only a summary/teaser rather than full content.
    pub summary_only: bool,
}

/// Structured reply of `feed_fetch` (249 §4.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeedFetchResponse {
    /// Requested URL.
    pub url: String,
    /// Final URL after redirects (or discovered feed URL when `discover=true`).
    pub final_url: String,
    /// HTTP status code, or `null` when no HTTP response was received.
    pub status: Option<u16>,
    /// Final URL when all hops in a non-empty redirect chain were `301`/`308`.
    pub permanent_redirect: Option<String>,
    /// Structured outcome; never raises for HTTP/parse/network/policy outcomes.
    pub outcome: FeedOutcome,
    /// Parsed `Retry-After` delay in seconds when present.
    pub retry_after_secs: Option<u64>,
    /// Response `ETag` header, if present.
    pub etag: Option<String>,
    /// Response `Last-Modified` header, if present.
    pub last_modified: Option<String>,
    /// Feed polling hint in minutes from `<ttl>` or `sy:updatePeriod`/`sy:updateFrequency`.
    pub ttl_min: Option<u64>,
    /// Parsed feed metadata when `outcome == ok`.
    pub feed: Option<FeedMeta>,
    /// Parsed items, newest first, capped by `max_items`.
    pub items: Vec<FeedItem>,
}

/// `feed_fetch`: read-only conditional GET and RSS/Atom/JSON Feed parser.
pub struct FeedFetchTool {
    /// Dedicated fetcher configured with [`feed_user_agent`], [`MAX_BYTES`] and [`TIMEOUT`].
    pub fetcher: Arc<Fetcher>,
    /// Whole-call deadline ([`TIMEOUT`] in production).
    pub deadline: Duration,
}

// ---------------------------------------------------------------------------
// Shared item identity & URL canonicalization helpers (249 §4.3, §9.3, §9.7)
// ---------------------------------------------------------------------------

/// Canonicalise an `http(s)` URL using the shared `web::url::canonicalize` rules
/// (lowercased scheme/host, fragment dropped, tracking params including `utm_*`,
/// `fbclid`, `gclid`, `ref` stripped, non-root trailing `/` normalised, sorted query).
#[must_use]
pub fn canonical_article_url(raw: &str) -> Option<String> {
    crate::url::canonicalize(raw).map(|c| c.key)
}

/// SHA-256 hex key for the canonical URL (249 §9.7 article cache key).
#[must_use]
pub fn url_cache_key(raw: &str) -> String {
    let key = canonical_article_url(raw).unwrap_or_else(|| raw.trim().to_owned());
    sha256_hex(key.as_bytes())
}

/// 64-char SHA-256 hex identity hash of a feed item (249 §4.3):
/// 1. `guid` when present, scoped by `feed_url`: `sha256(feed_url + "\n" + guid)`
/// 2. otherwise canonical `link`: `sha256(canonical_url)`
/// 3. otherwise `sha256(feed_url + title + published)`
#[must_use]
pub fn item_identity_hash(
    feed_url: &str,
    guid: Option<&str>,
    link: Option<&str>,
    title: Option<&str>,
    published: Option<&str>,
) -> String {
    if let Some(g) = guid.map(str::trim).filter(|s| !s.is_empty()) {
        let mut h = Sha256::new();
        h.update(feed_url.trim().as_bytes());
        h.update(b"\n");
        h.update(g.as_bytes());
        return hex::encode(h.finalize());
    }
    if let Some(canon) = link.and_then(canonical_article_url) {
        return sha256_hex(canon.as_bytes());
    }
    let mut h = Sha256::new();
    h.update(feed_url.trim().as_bytes());
    h.update(title.unwrap_or("").trim().as_bytes());
    h.update(published.unwrap_or("").trim().as_bytes());
    hex::encode(h.finalize())
}

/// Stable item id `it-` + first 16 hex chars of [`item_identity_hash`] (249 §9.3).
#[must_use]
pub fn item_id(
    feed_url: &str,
    guid: Option<&str>,
    link: Option<&str>,
    title: Option<&str>,
    published: Option<&str>,
) -> String {
    let hash = item_identity_hash(feed_url, guid, link, title, published);
    format!("it-{}", &hash[..16])
}

/// Material content hash `sha256(title + "\n" + summary)` (249 §4.3).
#[must_use]
pub fn content_hash(title: &str, summary: &str) -> String {
    let mut h = Sha256::new();
    h.update(title.as_bytes());
    h.update(b"\n");
    h.update(summary.as_bytes());
    hex::encode(h.finalize())
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// ---------------------------------------------------------------------------
// Parsing, HTML stripping, discovery & response mapping
// ---------------------------------------------------------------------------

fn empty_response(url: &str, final_url: String, outcome: FeedOutcome) -> FeedFetchResponse {
    FeedFetchResponse {
        url: url.to_owned(),
        final_url,
        status: None,
        permanent_redirect: None,
        outcome,
        retry_after_secs: None,
        etag: None,
        last_modified: None,
        ttl_min: None,
        feed: None,
        items: Vec::new(),
    }
}

fn header_map(raw: &[(String, String)]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (k, v) in raw {
        let lower = k.to_ascii_lowercase();
        map.entry(lower)
            .and_modify(|existing: &mut String| {
                existing.push_str(", ");
                existing.push_str(v);
            })
            .or_insert_with(|| v.clone());
    }
    map
}

fn parse_retry_after(val: &str, now: DateTime<Utc>) -> Option<u64> {
    let trimmed = val.trim();
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs);
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        let delta = dt
            .with_timezone(&Utc)
            .signed_duration_since(now)
            .num_seconds();
        return Some(u64::try_from(delta.max(0)).unwrap_or(0));
    }
    None
}

fn primary_content_type(headers: &BTreeMap<String, String>) -> Option<String> {
    headers.get("content-type").map(|ct| {
        ct.split(';')
            .next()
            .unwrap_or(ct)
            .trim()
            .to_ascii_lowercase()
    })
}

fn looks_like_html_doc(ct: Option<&str>, body: &[u8]) -> bool {
    if matches!(ct, Some("text/html" | "application/xhtml+xml")) {
        return true;
    }
    let prefix = String::from_utf8_lossy(&body[..body.len().min(2048)]);
    let lower = prefix.trim_start().to_ascii_lowercase();
    lower.starts_with("<!doctype html")
        || lower.starts_with("<html")
        || (lower.contains("<head") && lower.contains("<body"))
}

static LINK_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<link\b[^>]*>").expect("valid link tag regex"));
static ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#)
        .expect("valid html attr regex")
});

/// Discover a feed URL from an HTML document's `<link rel="alternate">` tags.
#[must_use]
pub fn discover_feed_url(html: &str, base_url: &str) -> Option<String> {
    let base = Url::parse(base_url).ok()?;
    let mut best: Option<(u8, String)> = None;
    for m in LINK_TAG_RE.find_iter(html) {
        let tag = m.as_str();
        let mut rel = None;
        let mut mime = None;
        let mut href = None;
        for cap in ATTR_RE.captures_iter(tag) {
            let name = cap[1].to_ascii_lowercase();
            let val = cap
                .get(2)
                .or_else(|| cap.get(3))
                .or_else(|| cap.get(4))
                .map(|v| html_escape::decode_html_entities(v.as_str()).into_owned())
                .unwrap_or_default();
            match name.as_str() {
                "rel" => rel = Some(val.to_ascii_lowercase()),
                "type" => mime = Some(val.trim().to_ascii_lowercase()),
                "href" => href = Some(val.trim().to_owned()),
                _ => {}
            }
        }
        let Some(rel_val) = rel else { continue };
        if !rel_val.split_whitespace().any(|tok| tok == "alternate") {
            continue;
        }
        let Some(href_val) = href.filter(|h| !h.is_empty()) else {
            continue;
        };
        let priority = match mime
            .as_deref()
            .and_then(|t| t.split(';').next())
            .map(str::trim)
        {
            Some("application/atom+xml") => 1,
            Some("application/rss+xml") => 2,
            Some("application/feed+json") => 3,
            Some("application/json") => 4,
            Some("application/xml" | "text/xml")
                if href_val.contains("feed")
                    || href_val.contains("rss")
                    || href_val.contains("atom") =>
            {
                5
            }
            _ => continue,
        };
        let Ok(resolved) = base.join(&href_val) else {
            continue;
        };
        if !matches!(resolved.scheme(), "http" | "https") {
            continue;
        }
        if best.as_ref().is_none_or(|(p, _)| priority < *p) {
            best = Some((priority, resolved.to_string()));
        }
    }
    best.map(|(_, u)| u)
}

static SY_PERIOD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:[a-zA-Z0-9_-]+:)?updatePeriod>\s*([a-zA-Z]+)\s*</(?:[a-zA-Z0-9_-]+:)?updatePeriod>")
        .expect("valid sy:updatePeriod regex")
});
static SY_FREQ_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:[a-zA-Z0-9_-]+:)?updateFrequency>\s*([0-9]+)\s*</(?:[a-zA-Z0-9_-]+:)?updateFrequency>")
        .expect("valid sy:updateFrequency regex")
});

fn parse_sy_ttl_min(body: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(&body[..body.len().min(16_384)]);
    let period = SY_PERIOD_RE
        .captures(&text)?
        .get(1)?
        .as_str()
        .to_ascii_lowercase();
    let base_mins: u64 = match period.as_str() {
        "hourly" => 60,
        "daily" => 60 * 24,
        "weekly" => 60 * 24 * 7,
        "monthly" => 60 * 24 * 30,
        "yearly" => 60 * 24 * 365,
        _ => return None,
    };
    let freq: u64 = SY_FREQ_RE
        .captures(&text)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(1);
    Some((base_mins / freq).max(1))
}

static TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:script|style)\b[^>]*>.*?</(?:script|style)>|<[^>]+>")
        .expect("valid tag strip regex")
});

/// Strip HTML tags, decode HTML entities, collapse whitespace and truncate to `max_chars`
/// on a Unicode scalar boundary.
#[must_use]
pub fn clean_html_text(raw: &str, max_chars: usize) -> String {
    let stripped = TAG_RE.replace_all(raw, " ");
    let decoded = html_escape::decode_html_entities(&stripped);
    let collapsed = collapse_ws(&decoded);
    let trimmed = collapsed.trim();
    truncate_chars(trimmed, max_chars)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => s[..byte_idx].trim_end().to_owned(),
        None => s.to_owned(),
    }
}

fn resolve_http_link(raw: &str, base: Option<&Url>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed)
        .ok()
        .or_else(|| base.and_then(|b| b.join(trimmed).ok()))?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.to_string())
}

fn is_teaser_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.ends_with("...")
        || lower.ends_with('…')
        || lower.contains("continue reading")
        || lower.contains("read the full")
        || lower.contains("subscribe to read")
        || lower.contains("read more")
}

/// Parse raw feed bytes into `(FeedMeta, Vec<FeedItem>, ttl_min)`.
pub fn parse_feed_bytes(
    body: &[u8],
    base_url: &str,
    max_items: usize,
) -> Result<(FeedMeta, Vec<FeedItem>, Option<u64>), String> {
    let parser = feed_rs::parser::Builder::new()
        .base_uri(Some(base_url))
        // Empty generated id lets us distinguish an explicit guid/id from a synthesized one.
        .id_generator(|_, _, _| String::new())
        .build();
    let parsed = parser.parse(body).map_err(|e| e.to_string())?;
    let base = Url::parse(base_url).ok();

    let kind = match parsed.feed_type {
        feed_rs::model::FeedType::Atom => "atom",
        feed_rs::model::FeedType::JSON => "jsonfeed",
        feed_rs::model::FeedType::RSS1 => "rss1",
        feed_rs::model::FeedType::RSS0 | feed_rs::model::FeedType::RSS2 => "rss2",
    }
    .to_owned();

    let feed_title = parsed
        .title
        .map(|t| clean_html_text(&t.content, 300))
        .filter(|s| !s.is_empty());
    let feed_link = parsed
        .links
        .iter()
        .find_map(|l| resolve_http_link(&l.href, base.as_ref()));
    let feed_lang = parsed
        .language
        .map(|l| l.trim().to_owned())
        .filter(|s| !s.is_empty());

    let ttl_min = parsed
        .ttl
        .map(u64::from)
        .filter(|&m| m > 0)
        .or_else(|| parse_sy_ttl_min(body));

    let mut entries: Vec<(Option<i64>, usize, FeedItem)> = Vec::with_capacity(parsed.entries.len());
    for (idx, entry) in parsed.entries.into_iter().enumerate() {
        let guid = (!entry.id.trim().is_empty()).then(|| entry.id.trim().to_owned());
        let link = entry
            .links
            .iter()
            .find_map(|l| resolve_http_link(&l.href, base.as_ref()));
        let title = entry
            .title
            .map(|t| clean_html_text(&t.content, 500))
            .filter(|s| !s.is_empty());

        let summary_raw = entry
            .summary
            .as_ref()
            .map(|s| s.content.as_str())
            .unwrap_or("");
        let content_raw = entry
            .content
            .as_ref()
            .and_then(|c| c.body.as_deref())
            .unwrap_or("");

        let clean_summary = clean_html_text(summary_raw, usize::MAX);
        let clean_content = clean_html_text(content_raw, usize::MAX);

        let has_full_content = !clean_content.is_empty()
            && clean_content.chars().count() >= 600
            && !is_teaser_text(&clean_content);

        let chosen_full = if clean_content.chars().count() > clean_summary.chars().count() {
            &clean_content
        } else {
            &clean_summary
        };
        let summary_only =
            !has_full_content || chosen_full.chars().count() < 200 || is_teaser_text(chosen_full);
        let summary = truncate_chars(chosen_full, MAX_SUMMARY_CHARS);

        let author = entry
            .authors
            .into_iter()
            .filter_map(|p| p.name.as_deref().map(|n| clean_html_text(n, 200)))
            .find(|s| !s.is_empty());

        let pub_ts = entry.published;
        let upd_ts = entry.updated;
        let published = pub_ts.as_ref().map(|t| t.timestamp().to_string());
        let updated = upd_ts.as_ref().map(|t| t.timestamp().to_string());
        let sort_key = pub_ts.or(upd_ts).map(|t| t.timestamp().as_second());

        let mut seen_cats = BTreeSet::new();
        let mut categories = Vec::new();
        for c in entry.categories {
            let label = c
                .label
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&c.term);
            let cleaned = clean_html_text(label, 120);
            if !cleaned.is_empty() && seen_cats.insert(cleaned.to_ascii_lowercase()) {
                categories.push(cleaned);
            }
        }

        entries.push((
            sort_key,
            idx,
            FeedItem {
                guid,
                link,
                title,
                summary,
                author,
                published,
                updated,
                categories,
                summary_only,
            },
        ));
    }

    // Newest first; undated entries follow dated entries in feed order.
    entries.sort_by(|a, b| match (a.0, b.0) {
        (Some(ta), Some(tb)) => tb.cmp(&ta).then_with(|| a.1.cmp(&b.1)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.1.cmp(&b.1),
    });
    let cap = max_items.clamp(1, MAX_ITEMS_CAP);
    let items = entries.into_iter().take(cap).map(|(_, _, it)| it).collect();

    Ok((
        FeedMeta {
            kind,
            title: feed_title,
            link: feed_link,
            lang: feed_lang,
        },
        items,
        ttl_min,
    ))
}

fn map_fetch_error(url: &str, err: FetchError) -> FeedFetchResponse {
    match err {
        FetchError::Rejected(_) => empty_response(url, url.to_owned(), FeedOutcome::Blocked),
        FetchError::Failed(msg) => {
            let lower = msg.to_ascii_lowercase();
            let outcome = if lower.contains("timed out") || lower.contains("timeout") {
                FeedOutcome::Timeout
            } else if lower.contains("too large") {
                FeedOutcome::TooLarge
            } else {
                FeedOutcome::ServerError
            };
            empty_response(url, url.to_owned(), outcome)
        }
    }
}

fn classify_raw_response(
    requested_url: &str,
    raw: RawFeedResponse,
    max_items: usize,
) -> (FeedFetchResponse, Option<String>) {
    let headers = header_map(&raw.headers);
    let etag = headers.get("etag").cloned();
    let last_modified = headers.get("last-modified").cloned();
    let retry_after_secs = headers
        .get("retry-after")
        .and_then(|v| parse_retry_after(v, Utc::now()));

    let mut resp = FeedFetchResponse {
        url: requested_url.to_owned(),
        final_url: raw.url.clone(),
        status: Some(raw.status),
        permanent_redirect: raw.permanent_redirect,
        outcome: FeedOutcome::Ok,
        retry_after_secs,
        etag,
        last_modified,
        ttl_min: None,
        feed: None,
        items: Vec::new(),
    };

    if raw.status == 304 {
        resp.outcome = FeedOutcome::NotModified;
        return (resp, None);
    }
    if raw.status == 429 || (raw.status == 503 && retry_after_secs.is_some()) {
        resp.outcome = FeedOutcome::RateLimited;
        return (resp, None);
    }
    if raw.status == 410 {
        resp.outcome = FeedOutcome::Gone;
        return (resp, None);
    }
    if raw.status == 404 {
        resp.outcome = FeedOutcome::NotFound;
        return (resp, None);
    }
    if raw.status == 401 || raw.status == 403 {
        resp.outcome = FeedOutcome::Forbidden;
        return (resp, None);
    }
    if raw.status >= 500 || !(200..300).contains(&raw.status) {
        resp.outcome = FeedOutcome::ServerError;
        return (resp, None);
    }
    if raw.too_large {
        resp.outcome = FeedOutcome::TooLarge;
        return (resp, None);
    }

    let ct = primary_content_type(&headers);
    let is_html = looks_like_html_doc(ct.as_deref(), &raw.body);

    match parse_feed_bytes(&raw.body, &raw.url, max_items) {
        Ok((meta, items, ttl_min)) => {
            resp.outcome = FeedOutcome::Ok;
            resp.feed = Some(meta);
            resp.items = items;
            resp.ttl_min = ttl_min;
            (resp, None)
        }
        Err(_) => {
            if is_html {
                let html = String::from_utf8_lossy(&raw.body);
                let discovered = discover_feed_url(&html, &raw.url);
                resp.outcome = FeedOutcome::NotAFeed;
                (resp, discovered)
            } else {
                let looks_feed_ish = matches!(
                    ct.as_deref(),
                    Some(
                        "application/rss+xml"
                            | "application/atom+xml"
                            | "application/feed+json"
                            | "application/xml"
                            | "text/xml"
                            | "application/json"
                    )
                ) || {
                    let s = String::from_utf8_lossy(&raw.body[..raw.body.len().min(512)]);
                    let t = s.trim_start();
                    t.starts_with("<?xml")
                        || t.starts_with("<rss")
                        || t.starts_with("<feed")
                        || t.starts_with("<rdf:RDF")
                        || t.starts_with('{')
                };
                resp.outcome = if looks_feed_ish {
                    FeedOutcome::ParseError
                } else {
                    FeedOutcome::NotAFeed
                };
                (resp, None)
            }
        }
    }
}

fn summarize_response(r: &FeedFetchResponse) -> String {
    let status = r
        .status
        .map_or_else(|| "none".to_owned(), |s| s.to_string());
    let outcome = serde_json::to_value(r.outcome)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{:?}", r.outcome));
    match (&r.feed, r.outcome) {
        (Some(meta), FeedOutcome::Ok) => format!(
            "feed_fetch ok ({}, HTTP {status}): {} — {} items ({})",
            meta.kind,
            meta.title.as_deref().unwrap_or(&r.final_url),
            r.items.len(),
            r.final_url
        ),
        _ => format!("feed_fetch {outcome} (HTTP {status}) for {}", r.final_url),
    }
}

#[async_trait::async_trait]
impl Tool for FeedFetchTool {
    const NAME: &'static str = "feed_fetch";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = FeedFetchArgs;

    fn description(&self) -> String {
        "Fetch and parse an RSS, Atom, or JSON Feed with conditional GET (ETag / Last-Modified). \
         Returns structured {url, final_url, status, permanent_redirect, outcome, retry_after_secs, \
         etag, last_modified, ttl_min, feed, items}. Never raises for HTTP/parse/network outcomes: \
         304 returns outcome=\"not_modified\". Set discover=true on a site URL to follow <link rel=\"alternate\">."
            .to_owned()
    }

    async fn call(&self, a: FeedFetchArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let max_items = a
            .max_items
            .unwrap_or(DEFAULT_MAX_ITEMS)
            .clamp(1, MAX_ITEMS_CAP);
        let discover = a.discover.unwrap_or(false);
        let requested_url = a.url.trim().to_owned();

        let fut = crate::fetch::scope_session(cx.session, async {
            let raw = match self
                .fetcher
                .request_feed(
                    &requested_url,
                    a.etag.as_deref(),
                    a.last_modified.as_deref(),
                )
                .await
            {
                Ok(r) => r,
                Err(e) => return map_fetch_error(&requested_url, e),
            };
            let (resp, discovered) = classify_raw_response(&requested_url, raw, max_items);
            if discover
                && resp.outcome == FeedOutcome::NotAFeed
                && let Some(feed_url) = discovered
            {
                match self.fetcher.request_feed(&feed_url, None, None).await {
                    Ok(raw2) => {
                        let (mut resp2, _) = classify_raw_response(&requested_url, raw2, max_items);
                        resp2.url = requested_url.clone();
                        return resp2;
                    }
                    Err(e) => return map_fetch_error(&requested_url, e),
                }
            }
            resp
        });

        let resp = match tokio::time::timeout(self.deadline, fut).await {
            Ok(r) => r,
            Err(_) => empty_response(&requested_url, requested_url.clone(), FeedOutcome::Timeout),
        };
        let summary = summarize_response(&resp);
        Ok(ToolOutput {
            is_error: false,
            structured: serde_json::to_value(&resp).ok(),
            ..ToolOutput::ok(summary)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::SessionId;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_tool(allow: Option<std::net::SocketAddr>) -> FeedFetchTool {
        let mut fetcher = Fetcher::new_with_timeouts(
            &feed_user_agent(),
            MAX_BYTES,
            5,
            Duration::from_secs(5),
            Duration::from_secs(2),
        )
        .unwrap();
        if let Some(addr) = allow {
            fetcher = fetcher.allowing(vec![addr]);
        }
        FeedFetchTool {
            fetcher: Arc::new(fetcher),
            deadline: Duration::from_secs(5),
        }
    }

    fn cx() -> ToolCx {
        ToolCx {
            session: SessionId::new(),
            call_id: "c".into(),
            quiet: false,
            resources: tools::SessionResources::durable_arc(&std::env::temp_dir()),
            cancel: tools::CancellationToken::new(),
            promote_after: None,
        }
    }

    async fn run_fetch(tool: &FeedFetchTool, args: FeedFetchArgs) -> FeedFetchResponse {
        let out = tool.call(args, cx()).await.unwrap();
        assert!(!out.is_error, "feed_fetch must not raise: {}", out.content);
        serde_json::from_value(out.structured.expect("structured response")).unwrap()
    }

    #[tokio::test]
    async fn parses_rss2_with_cdata_bad_date_and_ttl() {
        let srv = MockServer::start().await;
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">
  <channel>
    <title>Orbit Weekly</title>
    <link>https://orbitweekly.example/</link>
    <language>en-us</language>
    <ttl>30</ttl>
    <item>
      <guid>item-older</guid>
      <title><![CDATA[Static &amp; Fire Test]]></title>
      <link>https://orbitweekly.example/static-fire</link>
      <description><![CDATA[<p>Hello <b>world</b> &amp; friends.</p>]]></description>
      <pubDate>Mon, 14 Dec 2026 10:00:00 GMT</pubDate>
      <category>Space</category>
    </item>
    <item>
      <guid>item-newer</guid>
      <title>Petrel Flies</title>
      <link>https://orbitweekly.example/petrel</link>
      <description>Short summary.</description>
      <pubDate>Wed, 16 Dec 2026 12:00:00 GMT</pubDate>
    </item>
    <item>
      <title>Bad Date Item</title>
      <link>https://orbitweekly.example/bad-date</link>
      <description>Still parsed despite invalid date.</description>
      <pubDate>not-a-valid-date-at-all</pubDate>
    </item>
  </channel>
</rss>"#;
        Mock::given(method("GET"))
            .and(path("/rss.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/rss+xml")
                    .insert_header("etag", "\"abc123\"")
                    .insert_header("last-modified", "Wed, 16 Dec 2026 13:02:11 GMT")
                    .set_body_string(xml),
            )
            .mount(&srv)
            .await;

        let tool = test_tool(Some(*srv.address()));
        let r = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/rss.xml", srv.uri()),
                ..Default::default()
            },
        )
        .await;

        assert_eq!(r.outcome, FeedOutcome::Ok);
        assert_eq!(r.status, Some(200));
        assert_eq!(r.etag.as_deref(), Some("\"abc123\""));
        assert_eq!(
            r.last_modified.as_deref(),
            Some("Wed, 16 Dec 2026 13:02:11 GMT")
        );
        assert_eq!(r.ttl_min, Some(30));
        let feed = r.feed.unwrap();
        assert_eq!(feed.kind, "rss2");
        assert_eq!(feed.title.as_deref(), Some("Orbit Weekly"));
        assert_eq!(feed.lang.as_deref(), Some("en-us"));
        assert_eq!(r.items.len(), 3);
        // Newest first, undated last.
        assert_eq!(r.items[0].guid.as_deref(), Some("item-newer"));
        assert_eq!(r.items[1].guid.as_deref(), Some("item-older"));
        assert_eq!(r.items[1].title.as_deref(), Some("Static & Fire Test"));
        assert_eq!(r.items[1].summary, "Hello world & friends.");
        assert_eq!(r.items[1].categories, vec!["Space"]);
        assert_eq!(r.items[2].title.as_deref(), Some("Bad Date Item"));
        assert_eq!(r.items[2].published, None);
        assert_eq!(r.items[2].guid, None);
    }

    #[tokio::test]
    async fn parses_rss091_and_rss1_rdf_with_sy_period() {
        let rss091 = r#"<?xml version="1.0"?>
<rss version="0.91">
  <channel>
    <title>Legacy Feed</title>
    <link>https://legacy.example/</link>
    <description>Old RSS</description>
    <item>
      <title>First</title>
      <link>https://legacy.example/1</link>
      <description>Desc 1</description>
    </item>
  </channel>
</rss>"#;
        let (meta, items, _) =
            parse_feed_bytes(rss091.as_bytes(), "https://legacy.example/rss", 60).unwrap();
        assert_eq!(meta.kind, "rss2");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title.as_deref(), Some("First"));

        let rss1 = r#"<?xml version="1.0" encoding="UTF-8"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
         xmlns="http://purl.org/rss/1.0/"
         xmlns:sy="http://purl.org/rss/1.0/modules/syndication/">
  <channel rdf:about="https://rdf.example/">
    <title>RDF Wire</title>
    <link>https://rdf.example/</link>
    <description>RDF feed</description>
    <sy:updatePeriod>hourly</sy:updatePeriod>
    <sy:updateFrequency>2</sy:updateFrequency>
    <items><rdf:Seq><rdf:li rdf:resource="https://rdf.example/a"/></rdf:Seq></items>
  </channel>
  <item rdf:about="https://rdf.example/a">
    <title>RDF Story</title>
    <link>https://rdf.example/a</link>
    <description>RDF body text.</description>
  </item>
</rdf:RDF>"#;
        let (meta1, items1, ttl) =
            parse_feed_bytes(rss1.as_bytes(), "https://rdf.example/index.rdf", 60).unwrap();
        assert_eq!(meta1.kind, "rss1");
        assert_eq!(ttl, Some(30));
        assert_eq!(items1.len(), 1);
        assert_eq!(items1[0].title.as_deref(), Some("RDF Story"));
    }

    #[tokio::test]
    async fn parses_atom_and_json_feed() {
        let srv = MockServer::start().await;
        let atom = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xml:lang="en">
  <title>Kestrel Science</title>
  <link href="https://kestrel.example/"/>
  <id>urn:uuid:kestrel</id>
  <updated>2026-12-16T12:00:00Z</updated>
  <entry>
    <title>Heat-shield wear</title>
    <id>urn:kestrel:42</id>
    <link href="/articles/42"/>
    <author><name>Ada Vance</name></author>
    <published>2026-12-16T11:30:00Z</published>
    <updated>2026-12-16T11:45:00Z</updated>
    <summary type="html">&lt;p&gt;Empty flight.&lt;/p&gt;</summary>
  </entry>
</feed>"#;
        let json_feed = r#"{
  "version": "https://jsonfeed.org/version/1.1",
  "title": "Open Source Wire",
  "home_page_url": "https://oswire.example/",
  "language": "en",
  "items": [
    {
      "id": "osw-1",
      "url": "https://oswire.example/rust-194",
      "title": "Rust 1.94",
      "content_text": "Async closures in traits stabilized.",
      "date_published": "2026-12-16T11:20:00Z",
      "tags": ["rust", "compilers"]
    }
  ]
}"#;
        Mock::given(method("GET"))
            .and(path("/atom.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/atom+xml")
                    .set_body_string(atom),
            )
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/feed.json"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/feed+json")
                    .set_body_string(json_feed),
            )
            .mount(&srv)
            .await;

        let tool = test_tool(Some(*srv.address()));
        let a = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/atom.xml", srv.uri()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(a.outcome, FeedOutcome::Ok);
        assert_eq!(a.feed.as_ref().unwrap().kind, "atom");
        assert_eq!(a.items.len(), 1);
        assert_eq!(a.items[0].guid.as_deref(), Some("urn:kestrel:42"));
        assert_eq!(a.items[0].author.as_deref(), Some("Ada Vance"));
        assert_eq!(a.items[0].summary, "Empty flight.");
        assert!(
            a.items[0]
                .link
                .as_deref()
                .unwrap()
                .ends_with("/articles/42")
        );

        let j = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/feed.json", srv.uri()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(j.outcome, FeedOutcome::Ok);
        assert_eq!(j.feed.as_ref().unwrap().kind, "jsonfeed");
        assert_eq!(j.items.len(), 1);
        assert_eq!(j.items[0].guid.as_deref(), Some("osw-1"));
        assert_eq!(j.items[0].categories, vec!["rust", "compilers"]);
    }

    #[tokio::test]
    async fn conditional_get_304_is_not_modified_not_error() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/feed"))
            .and(header("if-none-match", "\"v1\""))
            .respond_with(ResponseTemplate::new(304).insert_header("etag", "\"v1\""))
            .mount(&srv)
            .await;

        let tool = test_tool(Some(*srv.address()));
        let r = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/feed", srv.uri()),
                etag: Some("\"v1\"".into()),
                last_modified: Some("Wed, 16 Dec 2026 12:00:00 GMT".into()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.outcome, FeedOutcome::NotModified);
        assert_eq!(r.status, Some(304));
        assert_eq!(r.etag.as_deref(), Some("\"v1\""));
        assert!(r.items.is_empty());

        let reqs = srv.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0]
                .headers
                .get("if-modified-since")
                .and_then(|v| v.to_str().ok()),
            Some("Wed, 16 Dec 2026 12:00:00 GMT")
        );
        let ua = reqs[0]
            .headers
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ua.starts_with("theuth-feeds/"),
            "unexpected User-Agent: {ua}"
        );
    }

    #[tokio::test]
    async fn handles_410_429_301_too_large_and_discover() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/gone"))
            .respond_with(ResponseTemplate::new(410))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/limited"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/old"))
            .respond_with(ResponseTemplate::new(301).insert_header("location", "/new-feed.json"))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/new-feed.json"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/feed+json")
                    .set_body_string(r#"{"version":"https://jsonfeed.org/version/1.1","title":"Moved","items":[]}"#),
            )
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/huge"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/xml")
                    .set_body_bytes(vec![b'a'; 3 * 1024 * 1024]),
            )
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/site"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/html")
                    .set_body_string(
                        r#"<!doctype html><html><head><link rel="alternate" type="application/feed+json" href="/new-feed.json"></head><body>Hi</body></html>"#,
                    ),
            )
            .mount(&srv)
            .await;

        let tool = test_tool(Some(*srv.address()));

        let gone = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/gone", srv.uri()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(gone.outcome, FeedOutcome::Gone);
        assert_eq!(gone.status, Some(410));

        let lim = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/limited", srv.uri()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(lim.outcome, FeedOutcome::RateLimited);
        assert_eq!(lim.retry_after_secs, Some(120));

        let moved = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/old", srv.uri()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(moved.outcome, FeedOutcome::Ok);
        assert_eq!(
            moved.permanent_redirect.as_deref(),
            Some(format!("{}/new-feed.json", srv.uri()).as_str())
        );

        let huge = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/huge", srv.uri()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(huge.outcome, FeedOutcome::TooLarge);

        let no_disc = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/site", srv.uri()),
                discover: Some(false),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(no_disc.outcome, FeedOutcome::NotAFeed);

        let disc = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/site", srv.uri()),
                discover: Some(true),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(disc.outcome, FeedOutcome::Ok);
        assert_eq!(disc.feed.as_ref().unwrap().title.as_deref(), Some("Moved"));
    }

    #[tokio::test]
    async fn ssrf_refuses_loopback_when_private_network_disabled() {
        let srv = MockServer::start().await;
        let tool = test_tool(None);
        let r = run_fetch(
            &tool,
            FeedFetchArgs {
                url: format!("{}/feed.xml", srv.uri()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(r.outcome, FeedOutcome::Blocked);
    }

    #[test]
    fn item_identity_rules_match_spec() {
        // 1. guid scoped by feed
        let a = item_id("https://a.example/rss", Some("1"), None, None, None);
        let b = item_id("https://b.example/rss", Some("1"), None, None, None);
        assert!(a.starts_with("it-") && a.len() == 19);
        assert_ne!(a, b);

        // 2. canonical link strips utm/fbclid/gclid/ref/fragment/trailing slash
        let l1 = item_id(
            "https://a.example/rss",
            None,
            Some("HTTPS://Example.ORG/post/1/?utm_source=rss&fbclid=xyz&gclid=1&ref=hn#top"),
            None,
            None,
        );
        let l2 = item_id(
            "https://b.example/rss",
            None,
            Some("https://example.org/post/1"),
            None,
            None,
        );
        assert_eq!(l1, l2);

        // 3. fallback feed_url + title + published
        let f1 = item_id(
            "https://a.example/rss",
            None,
            None,
            Some("Hello"),
            Some("2026-12-16T10:00:00Z"),
        );
        let f2 = item_id(
            "https://a.example/rss",
            None,
            None,
            Some("Hello"),
            Some("2026-12-16T10:00:00Z"),
        );
        assert_eq!(f1, f2);
    }
}
