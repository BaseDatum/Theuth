//! Front-page store, link/ref grammar, `frontpage_record()` validation, D13 retention,
//! `frontpage_search`, and `frontpage_get` (design doc 249 §9.3, §9.4, §9.6, D13).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection, SqlitePool};
use url::Url;

use crate::article_cache::{ArticleCache, ArticleStatusBadge};

/// Maximum serialized payload accepted by `frontpage_record()` (512 KiB, 249 §9.4).
pub const MAX_FRONTPAGE_RECORD_BYTES: usize = 512 * 1024;
/// Retention age in days for editions and uncited items (249 §9.4, D13).
pub const FRONTPAGE_RETENTION_DAYS: i64 = 90;
/// Maximum items retained per deck before pruning oldest uncited items (249 §9.4, D13).
pub const FRONTPAGE_MAX_ITEMS_PER_DECK: usize = 5_000;
/// Default and maximum row counts for `frontpage_search`.
pub const DEFAULT_SEARCH_LIMIT: usize = 20;
pub const MAX_SEARCH_LIMIT: usize = 100;

// ---------------------------------------------------------------------------
// Stable ID & link grammar (249 §9.3)
// ---------------------------------------------------------------------------

/// Whether `s` is a valid story id: `st-` + 10 lowercase hex chars.
#[must_use]
pub fn is_valid_story_id(s: &str) -> bool {
    let Some(hex) = s.strip_prefix("st-") else {
        return false;
    };
    hex.len() == 10 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `s` is a valid item id: `it-` + 16 lowercase hex chars.
#[must_use]
pub fn is_valid_item_id(s: &str) -> bool {
    let Some(hex) = s.strip_prefix("it-") else {
        return false;
    };
    hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Canonical `theuth://decks/<deck>/editions/<n>` link.
#[must_use]
pub fn edition_link(deck_id: &str, edition_n: u64) -> String {
    format!("theuth://decks/{deck_id}/editions/{edition_n}")
}

/// Canonical `theuth://decks/<deck>/stories/<st-id>[@<n>]` link.
#[must_use]
pub fn story_link(deck_id: &str, story_id: &str, edition_n: Option<u64>) -> String {
    match edition_n {
        Some(n) => format!("theuth://decks/{deck_id}/stories/{story_id}@{n}"),
        None => format!("theuth://decks/{deck_id}/stories/{story_id}"),
    }
}

/// Canonical `theuth://decks/<deck>/items/<it-id>` link.
#[must_use]
pub fn item_link(deck_id: &str, item_id: &str) -> String {
    format!("theuth://decks/{deck_id}/items/{item_id}")
}

/// Target kind parsed from a front-page link, attachment id, or bare id (249 §9.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrontpageTarget {
    Edition {
        n: u64,
    },
    Story {
        id: String,
        edition: Option<u64>,
    },
    Item {
        id: String,
    },
}

/// Parsed front-page reference (optionally carrying a deck id).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedFrontpageRef {
    /// Deck id when present in the link/attachment form; `None` for bare `st-…` / `it-…`.
    pub deck_id: Option<String>,
    /// Target edition, story, or item.
    pub target: FrontpageTarget,
}

fn parse_story_segment(seg: &str) -> Option<(String, Option<u64>)> {
    let (id, ed) = match seg.split_once('@') {
        Some((i, e)) => {
            let n = e.parse::<u64>().ok().filter(|&v| v >= 1)?;
            (i, Some(n))
        }
        None => (seg, None),
    };
    is_valid_story_id(id).then(|| (id.to_owned(), ed))
}

/// Parse any accepted front-page reference form (249 §9.3):
/// - `theuth://decks/<deck>/(editions/<n> | stories/<st-id>[@<n>] | items/<it-id>)`
/// - `/decks/<deck>/(editions/<n> | stories/<st-id>[@<n>] | items/<it-id>)`
/// - `<deck>/(editions/<n> | stories/<st-id>[@<n>] | items/<it-id>)` (attachment id)
/// - bare `<st-id>[@<n>]` or `<it-id>`
#[must_use]
pub fn parse_frontpage_ref(raw: &str) -> Option<ParsedFrontpageRef> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    // Strip optional query/fragment? Only bare paths have no fragment; reject `#` inside subpaths.
    if trimmed.contains('#') || trimmed.contains("..") {
        return None;
    }

    // Bare `st-…[@n]` or `it-…`
    if !trimmed.contains('/') && !trimmed.contains(':') {
        if let Some((id, edition)) = parse_story_segment(trimmed) {
            return Some(ParsedFrontpageRef {
                deck_id: None,
                target: FrontpageTarget::Story { id, edition },
            });
        }
        if is_valid_item_id(trimmed) {
            return Some(ParsedFrontpageRef {
                deck_id: None,
                target: FrontpageTarget::Item {
                    id: trimmed.to_owned(),
                },
            });
        }
        return None;
    }

    let path = trimmed
        .strip_prefix("theuth://decks/")
        .or_else(|| trimmed.strip_prefix("/decks/"))
        .unwrap_or(trimmed);
    // Reject other schemes like `https://...`
    if path.contains("://") {
        return None;
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() != 3 {
        return None;
    }
    let deck_id = parts[0];
    if deck_id.is_empty()
        || !deck_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let target = match parts[1] {
        "editions" => {
            let n = parts[2].parse::<u64>().ok().filter(|&v| v >= 1)?;
            FrontpageTarget::Edition { n }
        }
        "stories" => {
            let (id, edition) = parse_story_segment(parts[2])?;
            FrontpageTarget::Story { id, edition }
        }
        "items" => {
            if !is_valid_item_id(parts[2]) {
                return None;
            }
            FrontpageTarget::Item {
                id: parts[2].to_owned(),
            }
        }
        _ => return None,
    };
    Some(ParsedFrontpageRef {
        deck_id: Some(deck_id.to_owned()),
        target,
    })
}

// ---------------------------------------------------------------------------
// Input / Output payloads for `frontpage_record`, `frontpage_search`, `frontpage_get`
// ---------------------------------------------------------------------------

/// Feed reference attached to a recorded item (249 §9.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FpFeedRef {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub url: String,
}

/// Source provenance entry on a recorded item (249 §9.6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FpItemSource {
    pub feed: String,
    pub link: String,
    #[serde(default)]
    pub guid: Option<String>,
    #[serde(default)]
    pub published: Option<String>,
    #[serde(default)]
    pub updated: Option<String>,
}

/// One feed item passed to `frontpage_record(items=...)` (249 §9.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordItemInput {
    pub id: String,
    #[serde(default)]
    pub feeds: Vec<FpFeedRef>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub sources: Vec<FpItemSource>,
    pub title: String,
    pub link: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub summary_only: bool,
    #[serde(default)]
    pub published: Option<String>,
    #[serde(default)]
    pub updated: Option<String>,
    #[serde(default)]
    pub first_seen: Option<String>,
}

/// One sentence in an edition's lead or story (249 §9.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordSentenceInput {
    pub text: String,
    /// Item ids cited by this sentence (accepts `"items"` or `"refs"`).
    #[serde(default, alias = "refs")]
    pub items: Vec<String>,
}

/// Lead or story block inside `frontpage_record(edition=...)` (249 §9.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordStoryInput {
    /// Stable story id `st-<10 hex>` (accepts `"id"` or `"cluster"`).
    #[serde(alias = "cluster")]
    pub id: String,
    pub headline: String,
    #[serde(default)]
    pub dek: Option<String>,
    #[serde(default)]
    pub sentences: Vec<RecordSentenceInput>,
    #[serde(default)]
    pub items: Vec<String>,
}

/// One brief line inside `frontpage_record(edition=...)` (249 §9.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordBriefInput {
    pub text: String,
    #[serde(default, alias = "refs")]
    pub items: Vec<String>,
}

/// One validated edition passed to `frontpage_record(edition=...)` (249 §9.4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RecordEditionInput {
    pub n: u64,
    pub at: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub lead: Option<RecordStoryInput>,
    #[serde(default)]
    pub stories: Vec<RecordStoryInput>,
    #[serde(default)]
    pub briefs: Vec<RecordBriefInput>,
    #[serde(default)]
    pub withheld: u32,
}

/// Summary returned by `frontpage_record()`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordReceipt {
    pub items_recorded: usize,
    pub edition_recorded: Option<u64>,
}

/// Filter options for `frontpage_search` (249 §9.6).
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct FrontpageSearchQuery {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub deck: Option<String>,
    /// `"item"` | `"story"` | `"edition"`; `None` searches items and stories.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub feed: Option<String>,
    /// RFC 3339 timestamp, or relative shorthand like `"24h"` or `"7d"`.
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub until: Option<String>,
    #[serde(default)]
    pub cited: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// One row returned by `frontpage_search` (249 §9.6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FrontpageSearchRow {
    #[serde(rename = "ref")]
    pub ref_link: String,
    pub kind: String,
    pub deck: String,
    pub title: String,
    pub feeds: Vec<String>,
    pub published: Option<String>,
    pub editions: Vec<u64>,
    pub link: Option<String>,
    pub snippet: String,
    pub article: Option<ArticleStatusBadge>,
}

/// Response of `frontpage_search` (249 §9.6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FrontpageSearchResult {
    pub rows: Vec<FrontpageSearchRow>,
    pub total: usize,
    pub searched: Vec<String>,
    pub kept_days: i64,
}

/// Resolved deck metadata in `frontpage_get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FpDeckHeader {
    pub id: String,
    pub title: String,
}

/// Resolved edition header in `frontpage_get` for a story.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FpEditionHeader {
    pub n: u64,
    pub at: String,
    pub model: Option<String>,
}

/// Item summary embedded in a story `frontpage_get` response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FpStoryItem {
    #[serde(rename = "ref")]
    pub ref_link: String,
    pub title: String,
    pub link: String,
    pub feed: String,
    pub published: Option<String>,
    pub summary: String,
    pub summary_only: bool,
    pub article: Option<ArticleStatusBadge>,
}

/// History entry for a story across editions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FpStoryHistoryEntry {
    pub edition: u64,
    pub headline: String,
}

/// Citation back-reference on an item in `frontpage_get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FpItemCitation {
    pub edition: u64,
    pub at: String,
    pub section: String,
    pub story: Option<String>,
    pub sentence: String,
}

/// Minimal feed info in item `frontpage_get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FpFeedInfo {
    pub name: String,
    pub url: String,
}

/// Structured response of `frontpage_get(ref)` (249 §9.6).
/// Never raises for not-found, forbidden, or invalid refs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum FrontpageGetResult {
    Story {
        status: String,
        kind: String,
        #[serde(rename = "ref")]
        ref_link: String,
        deck: FpDeckHeader,
        edition: FpEditionHeader,
        headline: String,
        dek: Option<String>,
        sentences: Vec<RecordSentenceInput>,
        items: Vec<FpStoryItem>,
        history: Vec<FpStoryHistoryEntry>,
    },
    Item {
        status: String,
        kind: String,
        #[serde(rename = "ref")]
        ref_link: String,
        title: String,
        link: String,
        alias_of: Option<String>,
        feeds: Vec<FpFeedInfo>,
        sources: Vec<FpItemSource>,
        published: Option<String>,
        first_seen: String,
        summary: String,
        summary_only: bool,
        cited_in: Vec<FpItemCitation>,
        article: Option<ArticleStatusBadge>,
    },
    Edition {
        status: String,
        kind: String,
        n: u64,
        at: String,
        model: Option<String>,
        cost_usd: Option<f64>,
        lead: Option<RecordStoryInput>,
        stories: Vec<RecordStoryInput>,
        briefs: Vec<RecordBriefInput>,
        withheld: u32,
    },
    Error {
        /// `"not_found"` | `"forbidden"` | `"invalid_ref"`
        status: String,
        #[serde(rename = "ref")]
        ref_link: String,
        why: String,
    },
}

impl FrontpageGetResult {
    /// Construct a structured non-raising error response.
    #[must_use]
    pub fn err(status: &str, ref_link: &str, why: impl Into<String>) -> Self {
        Self::Error {
            status: status.to_owned(),
            ref_link: ref_link.to_owned(),
            why: why.into(),
        }
    }
}

/// Resolved feed item lookup used by `article_read` for fallback summaries and item bindings.
#[derive(Clone, Debug)]
pub struct ResolvedItemBinding {
    pub deck_id: String,
    pub item_id: String,
    pub ref_link: String,
    pub link: String,
    pub feed_name: String,
    pub summary: String,
}

// ---------------------------------------------------------------------------
// Schema migration & deletion helpers (called by `DeckStore`)
// ---------------------------------------------------------------------------

pub(crate) const FRONTPAGE_DDL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS fp_editions (
        deck_id TEXT NOT NULL,
        edition_n INTEGER NOT NULL,
        at TEXT NOT NULL,
        model TEXT,
        cost_usd REAL,
        withheld INTEGER NOT NULL DEFAULT 0,
        lead_json TEXT,
        stories_json TEXT NOT NULL DEFAULT '[]',
        briefs_json TEXT NOT NULL DEFAULT '[]',
        created_at TEXT NOT NULL,
        PRIMARY KEY (deck_id, edition_n)
    )",
    "CREATE INDEX IF NOT EXISTS idx_fp_editions_deck_at
        ON fp_editions (deck_id, at DESC, edition_n DESC)",
    "CREATE TABLE IF NOT EXISTS fp_stories (
        deck_id TEXT NOT NULL,
        story_id TEXT NOT NULL,
        edition_n INTEGER NOT NULL,
        is_lead INTEGER NOT NULL DEFAULT 0,
        headline TEXT NOT NULL,
        dek TEXT,
        sentences_json TEXT NOT NULL DEFAULT '[]',
        item_ids_json TEXT NOT NULL DEFAULT '[]',
        at TEXT NOT NULL,
        PRIMARY KEY (deck_id, story_id, edition_n)
    )",
    "CREATE INDEX IF NOT EXISTS idx_fp_stories_deck_at
        ON fp_stories (deck_id, at DESC, edition_n DESC)",
    "CREATE TABLE IF NOT EXISTS fp_items (
        deck_id TEXT NOT NULL,
        item_id TEXT NOT NULL,
        title TEXT NOT NULL,
        link TEXT NOT NULL,
        canonical_url TEXT NOT NULL,
        summary TEXT NOT NULL DEFAULT '',
        summary_only INTEGER NOT NULL DEFAULT 0,
        feeds_json TEXT NOT NULL DEFAULT '[]',
        aliases_json TEXT NOT NULL DEFAULT '[]',
        sources_json TEXT NOT NULL DEFAULT '[]',
        published TEXT,
        updated TEXT,
        first_seen TEXT NOT NULL,
        recorded_at TEXT NOT NULL,
        PRIMARY KEY (deck_id, item_id)
    )",
    "CREATE INDEX IF NOT EXISTS idx_fp_items_deck_pub
        ON fp_items (deck_id, COALESCE(published, first_seen) DESC)",
    "CREATE INDEX IF NOT EXISTS idx_fp_items_canon
        ON fp_items (canonical_url)",
    "CREATE TABLE IF NOT EXISTS fp_item_aliases (
        deck_id TEXT NOT NULL,
        alias_id TEXT NOT NULL,
        item_id TEXT NOT NULL,
        PRIMARY KEY (deck_id, alias_id)
    )",
    "CREATE TABLE IF NOT EXISTS fp_cites (
        deck_id TEXT NOT NULL,
        edition_n INTEGER NOT NULL,
        section TEXT NOT NULL,
        story_id TEXT NOT NULL DEFAULT '',
        sentence_idx INTEGER NOT NULL,
        sentence_text TEXT NOT NULL DEFAULT '',
        item_id TEXT NOT NULL,
        PRIMARY KEY (deck_id, edition_n, section, story_id, sentence_idx, item_id)
    )",
    "CREATE INDEX IF NOT EXISTS idx_fp_cites_item
        ON fp_cites (deck_id, item_id, edition_n DESC)",
    "CREATE VIRTUAL TABLE IF NOT EXISTS fp_fts USING fts5(
        deck_id UNINDEXED,
        kind UNINDEXED,
        entity_id UNINDEXED,
        edition_n UNINDEXED,
        title,
        body,
        tokenize = 'porter unicode61'
    )",
];

pub(crate) const FRONTPAGE_DELETE_SQL: &[&str] = &[
    "DELETE FROM fp_cites WHERE deck_id = ?1",
    "DELETE FROM fp_stories WHERE deck_id = ?1",
    "DELETE FROM fp_editions WHERE deck_id = ?1",
    "DELETE FROM fp_item_aliases WHERE deck_id = ?1",
    "DELETE FROM fp_items WHERE deck_id = ?1",
    "DELETE FROM fp_fts WHERE deck_id = ?1",
];

// ---------------------------------------------------------------------------
// Validation & Recording (`frontpage_record`)
// ---------------------------------------------------------------------------

fn validate_http_url(raw: &str, field: &str) -> Result<String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).with_context(|| format!("{field} is not a valid URL: {raw:?}"))?;
    anyhow::ensure!(
        matches!(parsed.scheme(), "http" | "https"),
        "{field} must use http or https scheme, got {:?}",
        parsed.scheme()
    );
    Ok(parsed.to_string())
}

fn validate_story_input(story: &RecordStoryInput, label: &str) -> Result<Vec<String>> {
    anyhow::ensure!(
        is_valid_story_id(&story.id),
        "{label} story id {:?} does not match grammar `st-<10 hex>`",
        story.id
    );
    let mut cited = Vec::new();
    for (idx, sent) in story.sentences.iter().enumerate() {
        for it in &sent.items {
            anyhow::ensure!(
                is_valid_item_id(it),
                "{label} sentence {idx} cites invalid item id {it:?}"
            );
            cited.push(it.clone());
        }
    }
    for it in &story.items {
        anyhow::ensure!(
            is_valid_item_id(it),
            "{label} lists invalid item id {it:?}"
        );
        cited.push(it.clone());
    }
    Ok(cited)
}

/// Validate and persist items and/or an edition for `deck_id`, then apply D13 retention
/// (90 days or 5 000 items per deck, keeping items cited by kept editions).
pub async fn record_frontpage(
    pool: &SqlitePool,
    deck_id: &str,
    caller_session: Option<runtime::SessionId>,
    items: &[RecordItemInput],
    edition: Option<&RecordEditionInput>,
    raw_payload_bytes: usize,
) -> Result<RecordReceipt> {
    anyhow::ensure!(
        raw_payload_bytes <= MAX_FRONTPAGE_RECORD_BYTES,
        "frontpage_record payload ({raw_payload_bytes} bytes) exceeds cap ({MAX_FRONTPAGE_RECORD_BYTES} bytes)"
    );
    if let Some(sid) = caller_session {
        let owner_deck = tools::seat::deck_for_session(sid);
        anyhow::ensure!(
            owner_deck.as_deref() == Some(deck_id),
            "frontpage_record may only be called by deck `{deck_id}`'s own session"
        );
    }

    // Validate items first.
    let mut incoming_ids: HashSet<String> = HashSet::new();
    for item in items {
        anyhow::ensure!(
            is_valid_item_id(&item.id),
            "item id {:?} does not match grammar `it-<16 hex>`",
            item.id
        );
        let _ = validate_http_url(&item.link, "item.link")?;
        for alias in &item.aliases {
            anyhow::ensure!(
                is_valid_item_id(alias),
                "item alias {:?} does not match grammar `it-<16 hex>`",
                alias
            );
            incoming_ids.insert(alias.clone());
        }
        for feed in &item.feeds {
            if !feed.url.trim().is_empty() {
                let _ = validate_http_url(&feed.url, "feed.url")?;
            }
        }
        incoming_ids.insert(item.id.clone());
    }

    // Collect every cited item id from the edition for existence validation.
    let mut cited_ids: Vec<String> = Vec::new();
    if let Some(ed) = edition {
        anyhow::ensure!(ed.n >= 1, "edition.n must be >= 1");
        if let Some(lead) = &ed.lead {
            cited_ids.extend(validate_story_input(lead, "lead")?);
        }
        for (i, st) in ed.stories.iter().enumerate() {
            cited_ids.extend(validate_story_input(st, &format!("stories[{i}]"))?);
        }
        for (i, br) in ed.briefs.iter().enumerate() {
            for it in &br.items {
                anyhow::ensure!(
                    is_valid_item_id(it),
                    "briefs[{i}] cites invalid item id {it:?}"
                );
                cited_ids.push(it.clone());
            }
        }
    }

    let now = Utc::now();
    let now_rfc3339 = now.to_rfc3339();
    let mut conn = pool.acquire().await?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;

    let res: Result<RecordReceipt> = async {
        // Verify every cited item id exists in this call or already in the store for this deck.
        let mut alias_to_canonical: HashMap<String, String> = HashMap::new();
        for item in items {
            alias_to_canonical.insert(item.id.clone(), item.id.clone());
            for a in &item.aliases {
                alias_to_canonical.insert(a.clone(), item.id.clone());
            }
        }
        for cid in &cited_ids {
            if alias_to_canonical.contains_key(cid) {
                continue;
            }
            let direct: Option<String> = sqlx::query_scalar(
                "SELECT item_id FROM fp_items WHERE deck_id = ?1 AND item_id = ?2",
            )
            .bind(deck_id)
            .bind(cid)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(found) = direct {
                alias_to_canonical.insert(cid.clone(), found);
                continue;
            }
            let aliased: Option<String> = sqlx::query_scalar(
                "SELECT item_id FROM fp_item_aliases WHERE deck_id = ?1 AND alias_id = ?2",
            )
            .bind(deck_id)
            .bind(cid)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(found) = aliased {
                alias_to_canonical.insert(cid.clone(), found);
                continue;
            }
            anyhow::bail!("edition cites unknown item `{cid}` (not in call or store for deck `{deck_id}`)");
        }

        // Upsert items + aliases + FTS rows.
        for item in items {
            let clean_link = validate_http_url(&item.link, "item.link")?;
            let canonical_url = web::feed::canonical_article_url(&clean_link)
                .unwrap_or_else(|| clean_link.clone());
            let first_seen = item
                .first_seen
                .clone()
                .or_else(|| item.published.clone())
                .unwrap_or_else(|| now_rfc3339.clone());
            let summary = truncate_summary(&item.summary, web::feed::MAX_SUMMARY_CHARS);
            let sources = if item.sources.is_empty() {
                item.feeds
                    .iter()
                    .map(|f| FpItemSource {
                        feed: f.name.clone(),
                        link: clean_link.clone(),
                        guid: None,
                        published: item.published.clone(),
                        updated: item.updated.clone(),
                    })
                    .collect()
            } else {
                item.sources.clone()
            };
            let feeds_json = serde_json::to_string(&item.feeds)?;
            let aliases_json = serde_json::to_string(&item.aliases)?;
            let sources_json = serde_json::to_string(&sources)?;

            sqlx::query(
                "INSERT INTO fp_items
                 (deck_id, item_id, title, link, canonical_url, summary, summary_only,
                  feeds_json, aliases_json, sources_json, published, updated, first_seen, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                 ON CONFLICT(deck_id, item_id) DO UPDATE SET
                   title = excluded.title,
                   link = excluded.link,
                   canonical_url = excluded.canonical_url,
                   summary = excluded.summary,
                   summary_only = excluded.summary_only,
                   feeds_json = excluded.feeds_json,
                   aliases_json = excluded.aliases_json,
                   sources_json = excluded.sources_json,
                   published = COALESCE(excluded.published, fp_items.published),
                   updated = COALESCE(excluded.updated, fp_items.updated),
                   recorded_at = excluded.recorded_at",
            )
            .bind(deck_id)
            .bind(&item.id)
            .bind(&item.title)
            .bind(&clean_link)
            .bind(&canonical_url)
            .bind(&summary)
            .bind(i64::from(item.summary_only))
            .bind(&feeds_json)
            .bind(&aliases_json)
            .bind(&sources_json)
            .bind(&item.published)
            .bind(&item.updated)
            .bind(&first_seen)
            .bind(&now_rfc3339)
            .execute(&mut *conn)
            .await?;

            for alias in &item.aliases {
                if alias != &item.id {
                    sqlx::query(
                        "INSERT OR REPLACE INTO fp_item_aliases (deck_id, alias_id, item_id)
                         VALUES (?1, ?2, ?3)",
                    )
                    .bind(deck_id)
                    .bind(alias)
                    .bind(&item.id)
                    .execute(&mut *conn)
                    .await?;
                }
            }

            // Refresh FTS entry for this item.
            sqlx::query(
                "DELETE FROM fp_fts WHERE deck_id = ?1 AND kind = 'item' AND entity_id = ?2",
            )
            .bind(deck_id)
            .bind(&item.id)
            .execute(&mut *conn)
            .await?;
            sqlx::query(
                "INSERT INTO fp_fts (deck_id, kind, entity_id, edition_n, title, body)
                 VALUES (?1, 'item', ?2, 0, ?3, ?4)",
            )
            .bind(deck_id)
            .bind(&item.id)
            .bind(&item.title)
            .bind(&summary)
            .execute(&mut *conn)
            .await?;
        }

        // Persist optional edition + stories + cites + story FTS rows.
        let edition_recorded = if let Some(ed) = edition {
            let lead_json = ed.lead.as_ref().map(serde_json::to_string).transpose()?;
            let stories_json = serde_json::to_string(&ed.stories)?;
            let briefs_json = serde_json::to_string(&ed.briefs)?;

            sqlx::query(
                "INSERT OR REPLACE INTO fp_editions
                 (deck_id, edition_n, at, model, cost_usd, withheld, lead_json, stories_json, briefs_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .bind(deck_id)
            .bind(ed.n as i64)
            .bind(&ed.at)
            .bind(&ed.model)
            .bind(ed.cost_usd)
            .bind(i64::from(ed.withheld))
            .bind(&lead_json)
            .bind(&stories_json)
            .bind(&briefs_json)
            .bind(&now_rfc3339)
            .execute(&mut *conn)
            .await?;

            // Replace stories, cites, and FTS for this edition cleanly.
            sqlx::query("DELETE FROM fp_stories WHERE deck_id = ?1 AND edition_n = ?2")
                .bind(deck_id)
                .bind(ed.n as i64)
                .execute(&mut *conn)
                .await?;
            sqlx::query("DELETE FROM fp_cites WHERE deck_id = ?1 AND edition_n = ?2")
                .bind(deck_id)
                .bind(ed.n as i64)
                .execute(&mut *conn)
                .await?;
            sqlx::query(
                "DELETE FROM fp_fts WHERE deck_id = ?1 AND kind = 'story' AND edition_n = ?2",
            )
            .bind(deck_id)
            .bind(ed.n as i64)
            .execute(&mut *conn)
            .await?;

            let mut all_stories: Vec<(bool, &RecordStoryInput)> = Vec::new();
            if let Some(lead) = &ed.lead {
                all_stories.push((true, lead));
            }
            for st in &ed.stories {
                all_stories.push((false, st));
            }

            for (is_lead, st) in all_stories {
                let mut story_item_ids: Vec<String> = Vec::new();
                let mut seen_item = HashSet::new();
                for sent in &st.sentences {
                    for it in &sent.items {
                        let resolved = alias_to_canonical.get(it).cloned().unwrap_or_else(|| it.clone());
                        if seen_item.insert(resolved.clone()) {
                            story_item_ids.push(resolved);
                        }
                    }
                }
                for it in &st.items {
                    let resolved = alias_to_canonical.get(it).cloned().unwrap_or_else(|| it.clone());
                    if seen_item.insert(resolved.clone()) {
                        story_item_ids.push(resolved);
                    }
                }
                let sentences_json = serde_json::to_string(&st.sentences)?;
                let item_ids_json = serde_json::to_string(&story_item_ids)?;
                sqlx::query(
                    "INSERT OR REPLACE INTO fp_stories
                     (deck_id, story_id, edition_n, is_lead, headline, dek, sentences_json, item_ids_json, at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .bind(deck_id)
                .bind(&st.id)
                .bind(ed.n as i64)
                .bind(i64::from(is_lead))
                .bind(&st.headline)
                .bind(&st.dek)
                .bind(&sentences_json)
                .bind(&item_ids_json)
                .bind(&ed.at)
                .execute(&mut *conn)
                .await?;

                let section = if is_lead { "lead" } else { "stories" };
                for (sidx, sent) in st.sentences.iter().enumerate() {
                    for it in &sent.items {
                        let resolved = alias_to_canonical.get(it).cloned().unwrap_or_else(|| it.clone());
                        sqlx::query(
                            "INSERT OR REPLACE INTO fp_cites
                             (deck_id, edition_n, section, story_id, sentence_idx, sentence_text, item_id)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        )
                        .bind(deck_id)
                        .bind(ed.n as i64)
                        .bind(section)
                        .bind(&st.id)
                        .bind(sidx as i64)
                        .bind(&sent.text)
                        .bind(&resolved)
                        .execute(&mut *conn)
                        .await?;
                    }
                }

                let mut body = st.dek.clone().unwrap_or_default();
                for sent in &st.sentences {
                    if !body.is_empty() {
                        body.push(' ');
                    }
                    body.push_str(&sent.text);
                }
                sqlx::query(
                    "INSERT INTO fp_fts (deck_id, kind, entity_id, edition_n, title, body)
                     VALUES (?1, 'story', ?2, ?3, ?4, ?5)",
                )
                .bind(deck_id)
                .bind(&st.id)
                .bind(ed.n as i64)
                .bind(&st.headline)
                .bind(&body)
                .execute(&mut *conn)
                .await?;
            }

            for (bidx, br) in ed.briefs.iter().enumerate() {
                for it in &br.items {
                    let resolved = alias_to_canonical.get(it).cloned().unwrap_or_else(|| it.clone());
                    sqlx::query(
                        "INSERT OR REPLACE INTO fp_cites
                         (deck_id, edition_n, section, story_id, sentence_idx, sentence_text, item_id)
                         VALUES (?1, ?2, 'briefs', '', ?3, ?4, ?5)",
                    )
                    .bind(deck_id)
                    .bind(ed.n as i64)
                    .bind(bidx as i64)
                    .bind(&br.text)
                    .bind(&resolved)
                    .execute(&mut *conn)
                    .await?;
                }
            }
            Some(ed.n)
        } else {
            None
        };

        // Apply D13 retention: 90 days or 5 000 items per deck; items cited by kept editions stay.
        prune_retention_tx(&mut conn, deck_id, now).await?;

        Ok(RecordReceipt {
            items_recorded: items.len(),
            edition_recorded,
        })
    }
    .await;

    match res {
        Ok(r) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            Ok(r)
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e)
        }
    }
}

fn truncate_summary(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].trim_end().to_owned(),
        None => s.to_owned(),
    }
}

async fn prune_retention_tx(
    conn: &mut SqliteConnection,
    deck_id: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    let cutoff = (now - Duration::days(FRONTPAGE_RETENTION_DAYS)).to_rfc3339();

    // 1. Delete editions older than 90 days (plus their stories, cites, story FTS).
    let old_editions: Vec<i64> = sqlx::query_scalar(
        "SELECT edition_n FROM fp_editions WHERE deck_id = ?1 AND at < ?2",
    )
    .bind(deck_id)
    .bind(&cutoff)
    .fetch_all(&mut *conn)
    .await?;
    for ed_n in old_editions {
        sqlx::query("DELETE FROM fp_cites WHERE deck_id = ?1 AND edition_n = ?2")
            .bind(deck_id)
            .bind(ed_n)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM fp_stories WHERE deck_id = ?1 AND edition_n = ?2")
            .bind(deck_id)
            .bind(ed_n)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM fp_editions WHERE deck_id = ?1 AND edition_n = ?2")
            .bind(deck_id)
            .bind(ed_n)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM fp_fts WHERE deck_id = ?1 AND kind = 'story' AND edition_n = ?2")
            .bind(deck_id)
            .bind(ed_n)
            .execute(&mut *conn)
            .await?;
    }

    // 2. Delete uncited items older than 90 days.
    let expired_items: Vec<String> = sqlx::query_scalar(
        "SELECT item_id FROM fp_items
         WHERE deck_id = ?1
           AND COALESCE(published, first_seen) < ?2
           AND item_id NOT IN (SELECT DISTINCT item_id FROM fp_cites WHERE deck_id = ?1)",
    )
    .bind(deck_id)
    .bind(&cutoff)
    .fetch_all(&mut *conn)
    .await?;
    delete_items_tx(conn, deck_id, &expired_items).await?;

    // 3. Enforce 5 000 items cap per deck (evict oldest uncited items first).
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM fp_items WHERE deck_id = ?1")
        .bind(deck_id)
        .fetch_one(&mut *conn)
        .await?;
    if count as usize > FRONTPAGE_MAX_ITEMS_PER_DECK {
        let excess = (count as usize - FRONTPAGE_MAX_ITEMS_PER_DECK) as i64;
        let overflow_items: Vec<String> = sqlx::query_scalar(
            "SELECT item_id FROM fp_items
             WHERE deck_id = ?1
               AND item_id NOT IN (SELECT DISTINCT item_id FROM fp_cites WHERE deck_id = ?1)
             ORDER BY COALESCE(published, first_seen) ASC
             LIMIT ?2",
        )
        .bind(deck_id)
        .bind(excess)
        .fetch_all(&mut *conn)
        .await?;
        delete_items_tx(conn, deck_id, &overflow_items).await?;
    }
    Ok(())
}

async fn delete_items_tx(
    conn: &mut SqliteConnection,
    deck_id: &str,
    ids: &[String],
) -> Result<()> {
    for id in ids {
        sqlx::query("DELETE FROM fp_items WHERE deck_id = ?1 AND item_id = ?2")
            .bind(deck_id)
            .bind(id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM fp_item_aliases WHERE deck_id = ?1 AND item_id = ?2")
            .bind(deck_id)
            .bind(id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM fp_fts WHERE deck_id = ?1 AND kind = 'item' AND entity_id = ?2")
            .bind(deck_id)
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Search (`frontpage_search`) & Get (`frontpage_get`)
// ---------------------------------------------------------------------------

/// Parse `since` / `until`: accepts RFC 3339 timestamps or shorthand `"24h"`, `"7d"`, `"30m"`.
#[must_use]
pub fn parse_time_bound(raw: &str, now: DateTime<Utc>) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
        return Some(dt.with_timezone(&Utc).to_rfc3339());
    }
    let (num_str, unit) = t.split_at(t.len().saturating_sub(1));
    let n: i64 = num_str.parse().ok()?;
    if n < 0 {
        return None;
    }
    let dur = match unit {
        "m" => Duration::minutes(n),
        "h" => Duration::hours(n),
        "d" => Duration::days(n),
        "w" => Duration::weeks(n),
        _ => return None,
    };
    Some((now - dur).to_rfc3339())
}

fn sanitize_fts_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .filter(|s| !s.is_empty())
        .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

fn snippet_excerpt(text: &str, max_chars: usize) -> String {
    let cleaned = web::fetch::collapse_ws(text);
    let trimmed = cleaned.trim();
    match trimmed.char_indices().nth(max_chars) {
        Some((idx, _)) => format!("{}…", trimmed[..idx].trim_end()),
        None => trimmed.to_owned(),
    }
}

/// List all deck IDs that have at least one front-page item or edition.
pub async fn frontpage_deck_ids(pool: &SqlitePool) -> Result<Vec<String>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT deck_id FROM fp_items
         UNION
         SELECT DISTINCT deck_id FROM fp_editions
         ORDER BY deck_id",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Search across readable front-page decks (`readable_decks` maps `deck_id -> title`).
pub async fn search_frontpage(
    pool: &SqlitePool,
    article_cache: Option<&ArticleCache>,
    readable_decks: &BTreeMap<String, String>,
    q: &FrontpageSearchQuery,
) -> Result<FrontpageSearchResult> {
    let now = Utc::now();
    let since_iso = q.since.as_deref().and_then(|s| parse_time_bound(s, now));
    let until_iso = q.until.as_deref().and_then(|s| parse_time_bound(s, now));
    let limit = q
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);

    // Filter deck scope.
    let fp_decks: HashSet<String> = frontpage_deck_ids(pool).await?.into_iter().collect();
    let target_decks: Vec<String> = if let Some(raw_deck) = q.deck.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let did = raw_deck
            .strip_prefix("theuth://decks/")
            .or_else(|| raw_deck.strip_prefix("/decks/"))
            .or_else(|| raw_deck.strip_prefix("deck:"))
            .unwrap_or(raw_deck)
            .split(['#', '/'])
            .next()
            .unwrap_or(raw_deck);
        if readable_decks.contains_key(did) {
            vec![did.to_owned()]
        } else {
            Vec::new()
        }
    } else {
        readable_decks
            .keys()
            .filter(|id| fp_decks.contains(*id))
            .cloned()
            .collect()
    };

    if target_decks.is_empty() {
        return Ok(FrontpageSearchResult {
            rows: Vec::new(),
            total: 0,
            searched: Vec::new(),
            kept_days: FRONTPAGE_RETENTION_DAYS,
        });
    }

    let kind_filter = q
        .kind
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase());
    let include_items = matches!(kind_filter.as_deref(), None | Some("item"));
    let include_stories = matches!(kind_filter.as_deref(), None | Some("story"));
    let include_editions = matches!(kind_filter.as_deref(), Some("edition"));
    let feed_filter = q
        .feed
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let fts_query = q.query.as_deref().and_then(sanitize_fts_query);

    // Candidate scored rows: (score, timestamp_sort, FrontpageSearchRow).
    let mut candidates: Vec<(f64, String, FrontpageSearchRow)> = Vec::new();

    if let Some(ref fts) = fts_query {
        // FTS5 BM25 search across items and stories.
        let hits = sqlx::query(
            "SELECT deck_id, kind, entity_id, edition_n, bm25(fp_fts) AS rank,
                    snippet(fp_fts, 5, '', '', '…', 24) AS snip
             FROM fp_fts
             WHERE fp_fts MATCH ?1
             ORDER BY rank ASC
             LIMIT 400",
        )
        .bind(fts)
        .fetch_all(pool)
        .await?;

        let target_set: HashSet<&str> = target_decks.iter().map(String::as_str).collect();
        let mut seen_stories: HashSet<(String, String)> = HashSet::new();

        for hit in hits {
            let deck_id: String = hit.get("deck_id");
            if !target_set.contains(deck_id.as_str()) {
                continue;
            }
            let kind: String = hit.get("kind");
            let entity_id: String = hit.get("entity_id");
            let edition_n = hit.get::<i64, _>("edition_n") as u64;
            let bm25: f64 = hit.get("rank");
            let snip: String = hit.get("snip");
            let deck_title = readable_decks
                .get(&deck_id)
                .cloned()
                .unwrap_or_else(|| deck_id.clone());

            if kind == "item" && include_items {
                if let Some((ts, row)) = load_item_search_row(
                    pool,
                    article_cache,
                    &deck_id,
                    &deck_title,
                    &entity_id,
                    feed_filter.as_deref(),
                    since_iso.as_deref(),
                    until_iso.as_deref(),
                    q.cited,
                    Some(&snip),
                )
                .await?
                {
                    let score = (-bm25).max(0.01) + recency_boost(&ts, now);
                    candidates.push((score, ts, row));
                }
            } else if kind == "story"
                && include_stories
                && seen_stories.insert((deck_id.clone(), entity_id.clone()))
                && let Some((ts, row)) = load_story_search_row(
                    pool,
                    &deck_id,
                    &deck_title,
                    &entity_id,
                    Some(edition_n),
                    feed_filter.as_deref(),
                    since_iso.as_deref(),
                    until_iso.as_deref(),
                    Some(&snip),
                )
                .await?
            {
                let score = (-bm25).max(0.01) + recency_boost(&ts, now);
                candidates.push((score, ts, row));
            }
        }
        // Sort highest score first, then newest timestamp.
        candidates.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.cmp(&a.1))
        });
    } else {
        // No query: list newest first.
        for deck_id in &target_decks {
            let deck_title = readable_decks
                .get(deck_id)
                .cloned()
                .unwrap_or_else(|| deck_id.clone());
            if include_stories {
                // Latest occurrence of each story_id in this deck.
                let stories: Vec<(String, i64)> = sqlx::query_as(
                    "SELECT story_id, MAX(edition_n) AS max_ed
                     FROM fp_stories WHERE deck_id = ?1
                     GROUP BY story_id
                     ORDER BY MAX(at) DESC, max_ed DESC
                     LIMIT 200",
                )
                .bind(deck_id)
                .fetch_all(pool)
                .await?;
                for (st_id, ed_n) in stories {
                    if let Some((ts, row)) = load_story_search_row(
                        pool,
                        deck_id,
                        &deck_title,
                        &st_id,
                        Some(ed_n as u64),
                        feed_filter.as_deref(),
                        since_iso.as_deref(),
                        until_iso.as_deref(),
                        None,
                    )
                    .await?
                    {
                        candidates.push((0.0, ts, row));
                    }
                }
            }
            if include_items {
                let items: Vec<String> = sqlx::query_scalar(
                    "SELECT item_id FROM fp_items
                     WHERE deck_id = ?1
                     ORDER BY COALESCE(published, first_seen) DESC
                     LIMIT 200",
                )
                .bind(deck_id)
                .fetch_all(pool)
                .await?;
                for it_id in items {
                    if let Some((ts, row)) = load_item_search_row(
                        pool,
                        article_cache,
                        deck_id,
                        &deck_title,
                        &it_id,
                        feed_filter.as_deref(),
                        since_iso.as_deref(),
                        until_iso.as_deref(),
                        q.cited,
                        None,
                    )
                    .await?
                    {
                        candidates.push((0.0, ts, row));
                    }
                }
            }
            if include_editions {
                let eds = sqlx::query(
                    "SELECT edition_n, at, lead_json, stories_json
                     FROM fp_editions WHERE deck_id = ?1
                     ORDER BY edition_n DESC
                     LIMIT 100",
                )
                .bind(deck_id)
                .fetch_all(pool)
                .await?;
                for ed in eds {
                    let n = ed.get::<i64, _>("edition_n") as u64;
                    let at: String = ed.get("at");
                    if let Some(s) = since_iso.as_deref()
                        && at.as_str() < s
                    {
                        continue;
                    }
                    if let Some(u) = until_iso.as_deref()
                        && at.as_str() > u
                    {
                        continue;
                    }
                    let lead: Option<RecordStoryInput> = ed
                        .get::<Option<String>, _>("lead_json")
                        .and_then(|j| serde_json::from_str(&j).ok());
                    let stories: Vec<RecordStoryInput> =
                        serde_json::from_str(ed.get::<&str, _>("stories_json")).unwrap_or_default();
                    let snippet = lead
                        .as_ref()
                        .map(|l| l.headline.clone())
                        .unwrap_or_else(|| format!("{} stories", stories.len()));
                    let row = FrontpageSearchRow {
                        ref_link: edition_link(deck_id, n),
                        kind: "edition".to_owned(),
                        deck: deck_title.clone(),
                        title: format!("{deck_title}, edition {n}"),
                        feeds: Vec::new(),
                        published: Some(at.clone()),
                        editions: vec![n],
                        link: None,
                        snippet,
                        article: None,
                    };
                    candidates.push((0.0, at, row));
                }
            }
        }
        candidates.sort_by(|a, b| b.1.cmp(&a.1));
    }

    let total = candidates.len();
    let rows = candidates
        .into_iter()
        .take(limit)
        .map(|(_, _, r)| r)
        .collect();
    Ok(FrontpageSearchResult {
        rows,
        total,
        searched: target_decks,
        kept_days: FRONTPAGE_RETENTION_DAYS,
    })
}

fn recency_boost(ts: &str, now: DateTime<Utc>) -> f64 {
    let Ok(dt) = DateTime::parse_from_rfc3339(ts) else {
        return 0.0;
    };
    let hours = now
        .signed_duration_since(dt.with_timezone(&Utc))
        .num_hours()
        .max(0) as f64;
    1.0 / (1.0 + hours / 24.0)
}

#[allow(clippy::too_many_arguments)]
async fn load_item_search_row(
    pool: &SqlitePool,
    article_cache: Option<&ArticleCache>,
    deck_id: &str,
    deck_title: &str,
    item_id: &str,
    feed_filter: Option<&str>,
    since_iso: Option<&str>,
    until_iso: Option<&str>,
    cited_filter: Option<bool>,
    fts_snippet: Option<&str>,
) -> Result<Option<(String, FrontpageSearchRow)>> {
    let row = sqlx::query(
        "SELECT title, link, summary, feeds_json, published, first_seen
         FROM fp_items WHERE deck_id = ?1 AND item_id = ?2",
    )
    .bind(deck_id)
    .bind(item_id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else { return Ok(None) };

    let title: String = row.get("title");
    let link: String = row.get("link");
    let summary: String = row.get("summary");
    let feeds: Vec<FpFeedRef> =
        serde_json::from_str(row.get::<&str, _>("feeds_json")).unwrap_or_default();
    let published: Option<String> = row.get("published");
    let first_seen: String = row.get("first_seen");
    let ts = published.clone().unwrap_or(first_seen);

    if let Some(s) = since_iso
        && ts.as_str() < s
    {
        return Ok(None);
    }
    if let Some(u) = until_iso
        && ts.as_str() > u
    {
        return Ok(None);
    }
    if let Some(ff) = feed_filter {
        let matched = feeds.iter().any(|f| {
            f.name.to_ascii_lowercase().contains(ff) || f.url.to_ascii_lowercase().contains(ff)
        });
        if !matched {
            return Ok(None);
        }
    }

    let editions: Vec<u64> = sqlx::query_scalar::<_, i64>(
        "SELECT DISTINCT edition_n FROM fp_cites WHERE deck_id = ?1 AND item_id = ?2 ORDER BY edition_n ASC",
    )
    .bind(deck_id)
    .bind(item_id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|n| n as u64)
    .collect();

    if let Some(want_cited) = cited_filter
        && editions.is_empty() == want_cited
    {
        return Ok(None);
    }

    let feed_names: Vec<String> = feeds.into_iter().map(|f| f.name).collect();
    let article = match article_cache {
        Some(c) => c
            .badge_for_item(deck_id, item_id, Some(&link))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let snippet = fts_snippet
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| snippet_excerpt(&summary, 180));

    Ok(Some((
        ts,
        FrontpageSearchRow {
            ref_link: item_link(deck_id, item_id),
            kind: "item".to_owned(),
            deck: deck_title.to_owned(),
            title,
            feeds: feed_names,
            published,
            editions,
            link: Some(link),
            snippet,
            article,
        },
    )))
}

#[allow(clippy::too_many_arguments)]
async fn load_story_search_row(
    pool: &SqlitePool,
    deck_id: &str,
    deck_title: &str,
    story_id: &str,
    edition_n: Option<u64>,
    feed_filter: Option<&str>,
    since_iso: Option<&str>,
    until_iso: Option<&str>,
    fts_snippet: Option<&str>,
) -> Result<Option<(String, FrontpageSearchRow)>> {
    let row = match edition_n {
        Some(n) => {
            sqlx::query(
                "SELECT edition_n, headline, dek, sentences_json, item_ids_json, at
                 FROM fp_stories WHERE deck_id = ?1 AND story_id = ?2 AND edition_n = ?3",
            )
            .bind(deck_id)
            .bind(story_id)
            .bind(n as i64)
            .fetch_optional(pool)
            .await?
        }
        None => {
            sqlx::query(
                "SELECT edition_n, headline, dek, sentences_json, item_ids_json, at
                 FROM fp_stories WHERE deck_id = ?1 AND story_id = ?2
                 ORDER BY edition_n DESC LIMIT 1",
            )
            .bind(deck_id)
            .bind(story_id)
            .fetch_optional(pool)
            .await?
        }
    };
    let Some(row) = row else { return Ok(None) };

    let ed_n = row.get::<i64, _>("edition_n") as u64;
    let headline: String = row.get("headline");
    let dek: Option<String> = row.get("dek");
    let sentences: Vec<RecordSentenceInput> =
        serde_json::from_str(row.get::<&str, _>("sentences_json")).unwrap_or_default();
    let item_ids: Vec<String> =
        serde_json::from_str(row.get::<&str, _>("item_ids_json")).unwrap_or_default();
    let at: String = row.get("at");

    if let Some(s) = since_iso
        && at.as_str() < s
    {
        return Ok(None);
    }
    if let Some(u) = until_iso
        && at.as_str() > u
    {
        return Ok(None);
    }

    let mut feed_names = Vec::new();
    let mut feed_urls = Vec::new();
    let mut seen_feeds = BTreeSet::new();
    for it_id in &item_ids {
        if let Some(fj) = sqlx::query_scalar::<_, String>(
            "SELECT feeds_json FROM fp_items WHERE deck_id = ?1 AND item_id = ?2",
        )
        .bind(deck_id)
        .bind(it_id)
        .fetch_optional(pool)
        .await?
        {
            let feeds: Vec<FpFeedRef> = serde_json::from_str(&fj).unwrap_or_default();
            for f in feeds {
                feed_urls.push(f.url.to_ascii_lowercase());
                if seen_feeds.insert(f.name.clone()) {
                    feed_names.push(f.name);
                }
            }
        }
    }
    if let Some(ff) = feed_filter {
        let matched = feed_names
            .iter()
            .any(|n| n.to_ascii_lowercase().contains(ff))
            || feed_urls.iter().any(|u| u.contains(ff));
        if !matched {
            return Ok(None);
        }
    }

    let editions: Vec<u64> = sqlx::query_scalar::<_, i64>(
        "SELECT edition_n FROM fp_stories WHERE deck_id = ?1 AND story_id = ?2 ORDER BY edition_n ASC",
    )
    .bind(deck_id)
    .bind(story_id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|n| n as u64)
    .collect();

    let default_snip = sentences
        .first()
        .map(|s| s.text.as_str())
        .or(dek.as_deref())
        .unwrap_or("");
    let snippet = fts_snippet
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| snippet_excerpt(default_snip, 180));

    Ok(Some((
        at.clone(),
        FrontpageSearchRow {
            ref_link: story_link(deck_id, story_id, Some(ed_n)),
            kind: "story".to_owned(),
            deck: deck_title.to_owned(),
            title: headline,
            feeds: feed_names,
            published: Some(at),
            editions,
            link: None,
            snippet,
            article: None,
        },
    )))
}

/// Resolve a front-page ref (`theuth://…`, `/decks/…`, attachment id, or bare `st-`/`it-`)
/// against `readable_decks` (`deck_id -> title`, already filtered by deck read permissions).
/// If `deck_id` exists in the store (or `known_decks`) but is not in `readable_decks`,
/// returns `status: "forbidden"`. Never raises.
pub async fn get_frontpage(
    pool: &SqlitePool,
    article_cache: Option<&ArticleCache>,
    readable_decks: &BTreeMap<String, String>,
    all_deck_ids: &HashSet<String>,
    raw_ref: &str,
) -> Result<FrontpageGetResult> {
    let Some(parsed) = parse_frontpage_ref(raw_ref) else {
        return Ok(FrontpageGetResult::err(
            "invalid_ref",
            raw_ref,
            "expected theuth://decks/<deck>/(editions/<n>|stories/<st-id>[@<n>]|items/<it-id>), attachment id, or bare st-/it- id",
        ));
    };

    // Resolve deck id (explicit or inferred from bare st-/it- across readable decks).
    let deck_id = match parsed.deck_id {
        Some(did) => {
            if !readable_decks.contains_key(&did) {
                if all_deck_ids.contains(&did) {
                    return Ok(FrontpageGetResult::err(
                        "forbidden",
                        raw_ref,
                        format!("caller does not have read access to deck `{did}`"),
                    ));
                }
                return Ok(FrontpageGetResult::err(
                    "not_found",
                    raw_ref,
                    format!("deck `{did}` not found"),
                ));
            }
            did
        }
        None => {
            let matching = find_decks_for_bare_target(pool, readable_decks, &parsed.target).await?;
            match matching.as_slice() {
                [] => {
                    return Ok(FrontpageGetResult::err(
                        "not_found",
                        raw_ref,
                        "no readable front-page deck contains this id",
                    ));
                }
                [one] => one.clone(),
                many => {
                    return Ok(FrontpageGetResult::err(
                        "invalid_ref",
                        raw_ref,
                        format!(
                            "id is ambiguous across {} front-page decks ({}); pass a full deck link",
                            many.len(),
                            many.join(", ")
                        ),
                    ));
                }
            }
        }
    };

    let deck_title = readable_decks
        .get(&deck_id)
        .cloned()
        .unwrap_or_else(|| deck_id.clone());

    match parsed.target {
        FrontpageTarget::Edition { n } => {
            let row = sqlx::query(
                "SELECT at, model, cost_usd, withheld, lead_json, stories_json, briefs_json
                 FROM fp_editions WHERE deck_id = ?1 AND edition_n = ?2",
            )
            .bind(&deck_id)
            .bind(n as i64)
            .fetch_optional(pool)
            .await?;
            let Some(row) = row else {
                return Ok(FrontpageGetResult::err(
                    "not_found",
                    raw_ref,
                    format!("edition {n} not found in deck `{deck_id}`"),
                ));
            };
            let lead: Option<RecordStoryInput> = row
                .get::<Option<String>, _>("lead_json")
                .and_then(|j| serde_json::from_str(&j).ok());
            let stories: Vec<RecordStoryInput> =
                serde_json::from_str(row.get::<&str, _>("stories_json")).unwrap_or_default();
            let briefs: Vec<RecordBriefInput> =
                serde_json::from_str(row.get::<&str, _>("briefs_json")).unwrap_or_default();
            Ok(FrontpageGetResult::Edition {
                status: "ok".to_owned(),
                kind: "edition".to_owned(),
                n,
                at: row.get("at"),
                model: row.get("model"),
                cost_usd: row.get("cost_usd"),
                lead,
                stories,
                briefs,
                withheld: u32::try_from(row.get::<i64, _>("withheld")).unwrap_or(0),
            })
        }
        FrontpageTarget::Story { id, edition } => {
            let row = match edition {
                Some(n) => {
                    sqlx::query(
                        "SELECT edition_n, headline, dek, sentences_json, item_ids_json, at
                         FROM fp_stories WHERE deck_id = ?1 AND story_id = ?2 AND edition_n = ?3",
                    )
                    .bind(&deck_id)
                    .bind(&id)
                    .bind(n as i64)
                    .fetch_optional(pool)
                    .await?
                }
                None => {
                    sqlx::query(
                        "SELECT edition_n, headline, dek, sentences_json, item_ids_json, at
                         FROM fp_stories WHERE deck_id = ?1 AND story_id = ?2
                         ORDER BY edition_n DESC LIMIT 1",
                    )
                    .bind(&deck_id)
                    .bind(&id)
                    .fetch_optional(pool)
                    .await?
                }
            };
            let Some(row) = row else {
                return Ok(FrontpageGetResult::err(
                    "not_found",
                    raw_ref,
                    format!("story `{id}` not found in deck `{deck_id}`"),
                ));
            };
            let ed_n = row.get::<i64, _>("edition_n") as u64;
            let headline: String = row.get("headline");
            let dek: Option<String> = row.get("dek");
            let sentences: Vec<RecordSentenceInput> =
                serde_json::from_str(row.get::<&str, _>("sentences_json")).unwrap_or_default();
            let item_ids: Vec<String> =
                serde_json::from_str(row.get::<&str, _>("item_ids_json")).unwrap_or_default();
            let at: String = row.get("at");

            let model: Option<String> = sqlx::query_scalar(
                "SELECT model FROM fp_editions WHERE deck_id = ?1 AND edition_n = ?2",
            )
            .bind(&deck_id)
            .bind(ed_n as i64)
            .fetch_optional(pool)
            .await?
            .flatten();

            let mut items = Vec::with_capacity(item_ids.len());
            for it_id in &item_ids {
                if let Some(ir) = sqlx::query(
                    "SELECT title, link, summary, summary_only, feeds_json, published
                     FROM fp_items WHERE deck_id = ?1 AND item_id = ?2",
                )
                .bind(&deck_id)
                .bind(it_id)
                .fetch_optional(pool)
                .await?
                {
                    let link: String = ir.get("link");
                    let feeds: Vec<FpFeedRef> =
                        serde_json::from_str(ir.get::<&str, _>("feeds_json")).unwrap_or_default();
                    let feed = feeds
                        .first()
                        .map(|f| f.name.clone())
                        .unwrap_or_default();
                    let article = match article_cache {
                        Some(c) => c
                            .badge_for_item(&deck_id, it_id, Some(&link))
                            .await
                            .ok()
                            .flatten(),
                        None => None,
                    };
                    items.push(FpStoryItem {
                        ref_link: item_link(&deck_id, it_id),
                        title: ir.get("title"),
                        link,
                        feed,
                        published: ir.get("published"),
                        summary: ir.get("summary"),
                        summary_only: ir.get::<i64, _>("summary_only") != 0,
                        article,
                    });
                }
            }

            let history: Vec<FpStoryHistoryEntry> = sqlx::query(
                "SELECT edition_n, headline FROM fp_stories
                 WHERE deck_id = ?1 AND story_id = ?2
                 ORDER BY edition_n ASC",
            )
            .bind(&deck_id)
            .bind(&id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .map(|r| FpStoryHistoryEntry {
                edition: r.get::<i64, _>("edition_n") as u64,
                headline: r.get("headline"),
            })
            .collect();

            Ok(FrontpageGetResult::Story {
                status: "ok".to_owned(),
                kind: "story".to_owned(),
                ref_link: story_link(&deck_id, &id, Some(ed_n)),
                deck: FpDeckHeader {
                    id: deck_id,
                    title: deck_title,
                },
                edition: FpEditionHeader {
                    n: ed_n,
                    at,
                    model,
                },
                headline,
                dek,
                sentences,
                items,
                history,
            })
        }
        FrontpageTarget::Item { id } => {
            // Direct lookup or alias resolution (249 §9.3).
            let (resolved_id, alias_of) = {
                let exists: Option<String> = sqlx::query_scalar(
                    "SELECT item_id FROM fp_items WHERE deck_id = ?1 AND item_id = ?2",
                )
                .bind(&deck_id)
                .bind(&id)
                .fetch_optional(pool)
                .await?;
                if let Some(found) = exists {
                    (found, None)
                } else if let Some(target) = sqlx::query_scalar::<_, String>(
                    "SELECT item_id FROM fp_item_aliases WHERE deck_id = ?1 AND alias_id = ?2",
                )
                .bind(&deck_id)
                .bind(&id)
                .fetch_optional(pool)
                .await?
                {
                    (target.clone(), Some(item_link(&deck_id, &target)))
                } else {
                    return Ok(FrontpageGetResult::err(
                        "not_found",
                        raw_ref,
                        format!("item `{id}` not found in deck `{deck_id}`"),
                    ));
                }
            };

            let row = sqlx::query(
                "SELECT title, link, summary, summary_only, feeds_json, sources_json, published, first_seen
                 FROM fp_items WHERE deck_id = ?1 AND item_id = ?2",
            )
            .bind(&deck_id)
            .bind(&resolved_id)
            .fetch_optional(pool)
            .await?;
            let Some(row) = row else {
                return Ok(FrontpageGetResult::err(
                    "not_found",
                    raw_ref,
                    format!("item `{resolved_id}` not found in deck `{deck_id}`"),
                ));
            };

            let link: String = row.get("link");
            let feeds_raw: Vec<FpFeedRef> =
                serde_json::from_str(row.get::<&str, _>("feeds_json")).unwrap_or_default();
            let feeds: Vec<FpFeedInfo> = feeds_raw
                .into_iter()
                .map(|f| FpFeedInfo {
                    name: f.name,
                    url: f.url,
                })
                .collect();
            let sources: Vec<FpItemSource> =
                serde_json::from_str(row.get::<&str, _>("sources_json")).unwrap_or_default();

            let cited_in: Vec<FpItemCitation> = sqlx::query(
                "SELECT c.edition_n, COALESCE(e.at, '') AS at, c.section, c.story_id, c.sentence_text
                 FROM fp_cites c
                 LEFT JOIN fp_editions e ON e.deck_id = c.deck_id AND e.edition_n = c.edition_n
                 WHERE c.deck_id = ?1 AND c.item_id = ?2
                 ORDER BY c.edition_n ASC, c.sentence_idx ASC",
            )
            .bind(&deck_id)
            .bind(&resolved_id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .map(|r| {
                let ed = r.get::<i64, _>("edition_n") as u64;
                let st_id: String = r.get("story_id");
                FpItemCitation {
                    edition: ed,
                    at: r.get("at"),
                    section: r.get("section"),
                    story: (!st_id.is_empty()).then(|| story_link(&deck_id, &st_id, Some(ed))),
                    sentence: r.get("sentence_text"),
                }
            })
            .collect();

            let article = match article_cache {
                Some(c) => c
                    .badge_for_item(&deck_id, &resolved_id, Some(&link))
                    .await
                    .ok()
                    .flatten(),
                None => None,
            };

            Ok(FrontpageGetResult::Item {
                status: "ok".to_owned(),
                kind: "item".to_owned(),
                ref_link: item_link(&deck_id, &resolved_id),
                title: row.get("title"),
                link,
                alias_of,
                feeds,
                sources,
                published: row.get("published"),
                first_seen: row.get("first_seen"),
                summary: row.get("summary"),
                summary_only: row.get::<i64, _>("summary_only") != 0,
                cited_in,
                article,
            })
        }
    }
}

async fn find_decks_for_bare_target(
    pool: &SqlitePool,
    readable_decks: &BTreeMap<String, String>,
    target: &FrontpageTarget,
) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for deck_id in readable_decks.keys() {
        let hit = match target {
            FrontpageTarget::Story { id, edition } => match edition {
                Some(n) => sqlx::query_scalar::<_, i64>(
                    "SELECT 1 FROM fp_stories WHERE deck_id = ?1 AND story_id = ?2 AND edition_n = ?3 LIMIT 1",
                )
                .bind(deck_id)
                .bind(id)
                .bind(*n as i64)
                .fetch_optional(pool)
                .await?
                .is_some(),
                None => sqlx::query_scalar::<_, i64>(
                    "SELECT 1 FROM fp_stories WHERE deck_id = ?1 AND story_id = ?2 LIMIT 1",
                )
                .bind(deck_id)
                .bind(id)
                .fetch_optional(pool)
                .await?
                .is_some(),
            },
            FrontpageTarget::Item { id } => {
                let direct = sqlx::query_scalar::<_, i64>(
                    "SELECT 1 FROM fp_items WHERE deck_id = ?1 AND item_id = ?2 LIMIT 1",
                )
                .bind(deck_id)
                .bind(id)
                .fetch_optional(pool)
                .await?
                .is_some();
                if direct {
                    true
                } else {
                    sqlx::query_scalar::<_, i64>(
                        "SELECT 1 FROM fp_item_aliases WHERE deck_id = ?1 AND alias_id = ?2 LIMIT 1",
                    )
                    .bind(deck_id)
                    .bind(id)
                    .fetch_optional(pool)
                    .await?
                    .is_some()
                }
            }
            FrontpageTarget::Edition { .. } => false,
        };
        if hit {
            found.push(deck_id.clone());
        }
    }
    Ok(found)
}

/// Find a known feed item matching `url` (by canonical URL) across `readable_decks`.
/// Used by `article_read(url=...)` to populate `item` and `fallback` (249 §9.6).
pub async fn find_item_by_url(
    pool: &SqlitePool,
    readable_decks: &BTreeMap<String, String>,
    url: &str,
) -> Result<Option<ResolvedItemBinding>> {
    let canon = web::feed::canonical_article_url(url).unwrap_or_else(|| url.trim().to_owned());
    let rows = sqlx::query(
        "SELECT deck_id, item_id, link, summary, feeds_json
         FROM fp_items WHERE canonical_url = ?1
         ORDER BY recorded_at DESC",
    )
    .bind(&canon)
    .fetch_all(pool)
    .await?;
    for r in rows {
        let deck_id: String = r.get("deck_id");
        if !readable_decks.contains_key(&deck_id) {
            continue;
        }
        let item_id: String = r.get("item_id");
        let feeds: Vec<FpFeedRef> =
            serde_json::from_str(r.get::<&str, _>("feeds_json")).unwrap_or_default();
        let feed_name = feeds
            .first()
            .map(|f| f.name.clone())
            .unwrap_or_else(|| "feed".to_owned());
        return Ok(Some(ResolvedItemBinding {
            ref_link: item_link(&deck_id, &item_id),
            deck_id,
            item_id,
            link: r.get("link"),
            feed_name,
            summary: r.get("summary"),
        }));
    }
    Ok(None)
}

/// Resolve a story or item ref into the ordered item bindings for `article_read(ref=...)`.
/// Returns `(Option<story_ref>, Vec<ResolvedItemBinding>)` or a structured error status/message.
pub async fn resolve_ref_for_article_read(
    pool: &SqlitePool,
    readable_decks: &BTreeMap<String, String>,
    all_deck_ids: &HashSet<String>,
    raw_ref: &str,
) -> Result<Result<(Option<String>, Vec<ResolvedItemBinding>), (String, String)>> {
    let res = get_frontpage(pool, None, readable_decks, all_deck_ids, raw_ref).await?;
    match res {
        FrontpageGetResult::Story {
            ref_link,
            deck,
            items,
            ..
        } => {
            let bindings = items
                .into_iter()
                .take(6)
                .filter_map(|it| {
                    let parsed = parse_frontpage_ref(&it.ref_link)?;
                    let FrontpageTarget::Item { id } = parsed.target else {
                        return None;
                    };
                    Some(ResolvedItemBinding {
                        deck_id: deck.id.clone(),
                        item_id: id,
                        ref_link: it.ref_link,
                        link: it.link,
                        feed_name: it.feed,
                        summary: it.summary,
                    })
                })
                .collect();
            Ok(Ok((Some(ref_link), bindings)))
        }
        FrontpageGetResult::Item {
            ref_link,
            link,
            feeds,
            summary,
            ..
        } => {
            let parsed = parse_frontpage_ref(&ref_link).context("canonical item ref")?;
            let deck_id = parsed.deck_id.unwrap_or_default();
            let item_id = match parsed.target {
                FrontpageTarget::Item { id } => id,
                _ => String::new(),
            };
            let feed_name = feeds
                .first()
                .map(|f| f.name.clone())
                .unwrap_or_else(|| "feed".to_owned());
            Ok(Ok((
                None,
                vec![ResolvedItemBinding {
                    deck_id,
                    item_id,
                    ref_link,
                    link,
                    feed_name,
                    summary,
                }],
            )))
        }
        FrontpageGetResult::Edition { .. } => Ok(Err((
            "invalid_ref".to_owned(),
            "article_read takes an item or story ref, not an edition".to_owned(),
        ))),
        FrontpageGetResult::Error { status, why, .. } => Ok(Err((status, why))),
    }
}
