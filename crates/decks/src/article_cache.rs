//! Engine-local article cache at `<data_dir>/cache/articles.sqlite` (design doc 249 §9.7, D12)
//! and per-host live request pacing (§9.8).
//!
//! Separate from both the Deck checkpoint (512 KiB cap) and the front-page store.
//! Holds only anonymous GET results (no cookies, D18), zstd-compressed, bounded to
//! 256 MiB with LRU eviction and 1 MiB max text per entry.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use scrape::{ArticleImage, ArticleLink, ArticleStatus};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use tokio::sync::Mutex;
use tokio::time::Instant;

/// Maximum uncompressed article text stored per cache entry (1 MiB, 249 §9.7).
pub const MAX_ARTICLE_TEXT_BYTES: usize = 1 << 20;
/// Maximum total cache size on disk/entries before LRU eviction (256 MiB, 249 §9.7).
pub const MAX_ARTICLE_CACHE_BYTES: i64 = 256 * 1024 * 1024;
/// Default minimum gap between live requests to the same host (2 s, 249 §9.8).
pub const DEFAULT_HOST_GAP: Duration = Duration::from_secs(2);

/// Compact article status summary embedded in `frontpage_get` / `frontpage_search` rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArticleStatusBadge {
    /// Cached `ArticleStatus` string (`ok`, `paywalled`, `not_found`, …).
    pub status: ArticleStatus,
    /// RFC 3339 timestamp when the article was fetched.
    pub fetched_at: String,
}

/// One cached article record stored in `<data_dir>/cache/articles.sqlite`.
#[derive(Clone, Debug)]
pub struct CachedArticle {
    /// `sha256` of the canonical URL (`web::feed::url_cache_key`).
    pub url_key: String,
    pub url: String,
    pub final_url: String,
    pub canonical: Option<String>,
    pub status: ArticleStatus,
    pub title: Option<String>,
    pub byline: Option<String>,
    pub published: Option<String>,
    pub site: Option<String>,
    pub lang: Option<String>,
    /// Uncompressed main-content Markdown (capped at 1 MiB).
    pub text: String,
    pub chars: usize,
    pub links: Vec<ArticleLink>,
    pub images: Vec<ArticleImage>,
    pub issue: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub tier: String,
    pub fetched_at: String,
}

/// Freshness TTL per [`ArticleStatus`] (249 §9.7).
#[must_use]
pub fn freshness_ttl(status: ArticleStatus) -> chrono::Duration {
    match status {
        ArticleStatus::Ok | ArticleStatus::Partial | ArticleStatus::NotArticle => {
            chrono::Duration::days(7)
        }
        ArticleStatus::Paywalled
        | ArticleStatus::Login
        | ArticleStatus::Gone
        | ArticleStatus::NotFound
        | ArticleStatus::Blocked
        | ArticleStatus::TooLarge => chrono::Duration::hours(24),
        ArticleStatus::Timeout | ArticleStatus::Error => chrono::Duration::minutes(15),
    }
}

/// Whether `fetched_at` is still fresh for `status` at `now`.
#[must_use]
pub fn is_fresh(status: ArticleStatus, fetched_at: &str, now: DateTime<Utc>) -> bool {
    let Ok(ts) = DateTime::parse_from_rfc3339(fetched_at) else {
        return false;
    };
    let age = now.signed_duration_since(ts.with_timezone(&Utc));
    age >= chrono::Duration::zero() && age < freshness_ttl(status)
}

fn parse_status(s: &str) -> ArticleStatus {
    match s {
        "ok" => ArticleStatus::Ok,
        "partial" => ArticleStatus::Partial,
        "paywalled" => ArticleStatus::Paywalled,
        "login" => ArticleStatus::Login,
        "blocked" => ArticleStatus::Blocked,
        "not_found" => ArticleStatus::NotFound,
        "gone" => ArticleStatus::Gone,
        "timeout" => ArticleStatus::Timeout,
        "not_article" => ArticleStatus::NotArticle,
        "too_large" => ArticleStatus::TooLarge,
        _ => ArticleStatus::Error,
    }
}

/// Engine-local SQLite article cache at `<data_dir>/cache/articles.sqlite`.
#[derive(Clone)]
pub struct ArticleCache {
    pool: SqlitePool,
    path: PathBuf,
    max_bytes: i64,
}

impl ArticleCache {
    /// Open or create `<data_dir>/cache/articles.sqlite`.
    pub async fn open(data_dir: &Path) -> Result<Self> {
        Self::open_with_cap(data_dir, MAX_ARTICLE_CACHE_BYTES).await
    }

    /// Open with a custom byte cap (used in LRU eviction tests).
    pub async fn open_with_cap(data_dir: &Path, max_bytes: i64) -> Result<Self> {
        let dir = data_dir.join("cache");
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let path = dir.join("articles.sqlite");
        let opts = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", path.display()))?;
        let cache = Self {
            pool,
            path,
            max_bytes: max_bytes.max(4096),
        };
        cache.migrate().await?;
        Ok(cache)
    }

    /// Path to `articles.sqlite`.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    async fn migrate(&self) -> Result<()> {
        for sql in [
            "CREATE TABLE IF NOT EXISTS article_entries (
                url_key TEXT PRIMARY KEY,
                url TEXT NOT NULL,
                final_url TEXT NOT NULL,
                canonical TEXT,
                status TEXT NOT NULL,
                title TEXT,
                byline TEXT,
                published TEXT,
                site TEXT,
                lang TEXT,
                text_zstd BLOB NOT NULL,
                chars INTEGER NOT NULL,
                links_json TEXT NOT NULL DEFAULT '[]',
                images_json TEXT NOT NULL DEFAULT '[]',
                issue TEXT,
                etag TEXT,
                last_modified TEXT,
                tier TEXT NOT NULL DEFAULT 'fetch',
                fetched_at TEXT NOT NULL,
                last_accessed_at TEXT NOT NULL,
                size_bytes INTEGER NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS idx_article_entries_lru
                ON article_entries (last_accessed_at ASC)",
            "CREATE TABLE IF NOT EXISTS article_items (
                url_key TEXT NOT NULL,
                deck_id TEXT NOT NULL,
                item_id TEXT NOT NULL,
                PRIMARY KEY (url_key, deck_id, item_id)
            )",
            "CREATE INDEX IF NOT EXISTS idx_article_items_deck_item
                ON article_items (deck_id, item_id)",
        ] {
            sqlx::query(sql).execute(&self.pool).await?;
        }
        Ok(())
    }

    /// Look up a cached article by `url_key`, updating `last_accessed_at` on hit.
    pub async fn get(&self, url_key: &str) -> Result<Option<CachedArticle>> {
        let row = sqlx::query(
            "SELECT url_key, url, final_url, canonical, status, title, byline, published, site, lang,
                    text_zstd, chars, links_json, images_json, issue, etag, last_modified, tier, fetched_at
             FROM article_entries WHERE url_key = ?1",
        )
        .bind(url_key)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let compressed: Vec<u8> = row.get("text_zstd");
        let text = if compressed.is_empty() {
            String::new()
        } else {
            let bytes = zstd::bulk::decompress(&compressed, MAX_ARTICLE_TEXT_BYTES + 1024)
                .context("decompress cached article text")?;
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let links: Vec<ArticleLink> =
            serde_json::from_str(row.get::<&str, _>("links_json")).unwrap_or_default();
        let images: Vec<ArticleImage> =
            serde_json::from_str(row.get::<&str, _>("images_json")).unwrap_or_default();
        let now = Utc::now().to_rfc3339();
        let _ = sqlx::query("UPDATE article_entries SET last_accessed_at = ?2 WHERE url_key = ?1")
            .bind(url_key)
            .bind(&now)
            .execute(&self.pool)
            .await;
        Ok(Some(CachedArticle {
            url_key: row.get("url_key"),
            url: row.get("url"),
            final_url: row.get("final_url"),
            canonical: row.get("canonical"),
            status: parse_status(row.get::<&str, _>("status")),
            title: row.get("title"),
            byline: row.get("byline"),
            published: row.get("published"),
            site: row.get("site"),
            lang: row.get("lang"),
            text,
            chars: usize::try_from(row.get::<i64, _>("chars")).unwrap_or(0),
            links,
            images,
            issue: row.get("issue"),
            etag: row.get("etag"),
            last_modified: row.get("last_modified"),
            tier: row.get("tier"),
            fetched_at: row.get("fetched_at"),
        }))
    }

    /// Store or update a cached article entry, compressing text with zstd and enforcing
    /// the 1 MiB text cap and 256 MiB LRU cache bound (249 §9.7).
    pub async fn put(&self, entry: &CachedArticle) -> Result<()> {
        let bounded_text = cap_utf8_bytes(&entry.text, MAX_ARTICLE_TEXT_BYTES);
        let compressed = if bounded_text.is_empty() {
            Vec::new()
        } else {
            zstd::bulk::compress(bounded_text.as_bytes(), 3)
                .context("compress cached article text")?
        };
        let links_json = serde_json::to_string(&entry.links)?;
        let images_json = serde_json::to_string(&entry.images)?;
        let size_bytes = i64::try_from(
            compressed.len()
                + links_json.len()
                + images_json.len()
                + entry.url.len()
                + entry.final_url.len()
                + 256,
        )
        .unwrap_or(i64::MAX);
        let now = Utc::now().to_rfc3339();
        let chars = i64::try_from(bounded_text.chars().count()).unwrap_or(i64::MAX);

        let mut conn = self.pool.acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
        let res: Result<()> = async {
            sqlx::query(
                "INSERT INTO article_entries
                 (url_key, url, final_url, canonical, status, title, byline, published, site, lang,
                  text_zstd, chars, links_json, images_json, issue, etag, last_modified, tier,
                  fetched_at, last_accessed_at, size_bytes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)
                 ON CONFLICT(url_key) DO UPDATE SET
                   url = excluded.url,
                   final_url = excluded.final_url,
                   canonical = excluded.canonical,
                   status = excluded.status,
                   title = excluded.title,
                   byline = excluded.byline,
                   published = excluded.published,
                   site = excluded.site,
                   lang = excluded.lang,
                   text_zstd = excluded.text_zstd,
                   chars = excluded.chars,
                   links_json = excluded.links_json,
                   images_json = excluded.images_json,
                   issue = excluded.issue,
                   etag = COALESCE(excluded.etag, article_entries.etag),
                   last_modified = COALESCE(excluded.last_modified, article_entries.last_modified),
                   tier = excluded.tier,
                   fetched_at = excluded.fetched_at,
                   last_accessed_at = excluded.last_accessed_at,
                   size_bytes = excluded.size_bytes",
            )
            .bind(&entry.url_key)
            .bind(&entry.url)
            .bind(&entry.final_url)
            .bind(&entry.canonical)
            .bind(entry.status.as_str())
            .bind(&entry.title)
            .bind(&entry.byline)
            .bind(&entry.published)
            .bind(&entry.site)
            .bind(&entry.lang)
            .bind(&compressed)
            .bind(chars)
            .bind(&links_json)
            .bind(&images_json)
            .bind(&entry.issue)
            .bind(&entry.etag)
            .bind(&entry.last_modified)
            .bind(&entry.tier)
            .bind(&entry.fetched_at)
            .bind(&now)
            .bind(size_bytes)
            .execute(&mut *conn)
            .await?;

            // LRU eviction when total cached size exceeds max_bytes.
            let mut total: i64 =
                sqlx::query_scalar("SELECT COALESCE(SUM(size_bytes), 0) FROM article_entries")
                    .fetch_one(&mut *conn)
                    .await?;
            if total > self.max_bytes {
                let victims: Vec<(String, i64)> = sqlx::query_as(
                    "SELECT url_key, size_bytes FROM article_entries
                     WHERE url_key != ?1
                     ORDER BY last_accessed_at ASC",
                )
                .bind(&entry.url_key)
                .fetch_all(&mut *conn)
                .await?;
                for (victim_key, sz) in victims {
                    if total <= self.max_bytes {
                        break;
                    }
                    sqlx::query("DELETE FROM article_entries WHERE url_key = ?1")
                        .bind(&victim_key)
                        .execute(&mut *conn)
                        .await?;
                    sqlx::query("DELETE FROM article_items WHERE url_key = ?1")
                        .bind(&victim_key)
                        .execute(&mut *conn)
                        .await?;
                    total -= sz;
                }
            }
            Ok(())
        }
        .await;
        match res {
            Ok(()) => {
                sqlx::query("COMMIT").execute(&mut *conn).await?;
                Ok(())
            }
            Err(e) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                Err(e)
            }
        }
    }

    /// Touch `fetched_at` (e.g. after a 304 conditional revalidation) without rewriting text.
    pub async fn mark_revalidated(&self, url_key: &str, fetched_at: &str) -> Result<()> {
        sqlx::query(
            "UPDATE article_entries SET fetched_at = ?2, last_accessed_at = ?2 WHERE url_key = ?1",
        )
        .bind(url_key)
        .bind(fetched_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record a binding between a cached URL key and a front-page `(deck_id, item_id)`.
    pub async fn bind_item(&self, url_key: &str, deck_id: &str, item_id: &str) -> Result<()> {
        sqlx::query(
            "INSERT OR IGNORE INTO article_items (url_key, deck_id, item_id) VALUES (?1, ?2, ?3)",
        )
        .bind(url_key)
        .bind(deck_id)
        .bind(item_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Look up cached article badge `{status, fetched_at}` for a front-page item (or its URL).
    pub async fn badge_for_item(
        &self,
        deck_id: &str,
        item_id: &str,
        url: Option<&str>,
    ) -> Result<Option<ArticleStatusBadge>> {
        let row = sqlx::query(
            "SELECT e.status, e.fetched_at
             FROM article_items i
             JOIN article_entries e ON e.url_key = i.url_key
             WHERE i.deck_id = ?1 AND i.item_id = ?2
             ORDER BY e.fetched_at DESC
             LIMIT 1",
        )
        .bind(deck_id)
        .bind(item_id)
        .fetch_optional(&self.pool)
        .await?;
        if let Some(r) = row {
            return Ok(Some(ArticleStatusBadge {
                status: parse_status(r.get::<&str, _>("status")),
                fetched_at: r.get("fetched_at"),
            }));
        }
        if let Some(u) = url {
            let key = web::feed::url_cache_key(u);
            let row2 =
                sqlx::query("SELECT status, fetched_at FROM article_entries WHERE url_key = ?1")
                    .bind(&key)
                    .fetch_optional(&self.pool)
                    .await?;
            if let Some(r) = row2 {
                return Ok(Some(ArticleStatusBadge {
                    status: parse_status(r.get::<&str, _>("status")),
                    fetched_at: r.get("fetched_at"),
                }));
            }
        }
        Ok(None)
    }

    /// Drop a deleted deck's `article_items` bindings without touching shared entries (249 §9.7).
    pub async fn delete_deck_bindings(&self, deck_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM article_items WHERE deck_id = ?1")
            .bind(deck_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

fn cap_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Per-host minimum gap pacer for live `article_read` requests (2 s default, 249 §9.8).
#[derive(Clone)]
pub struct HostPacer {
    gap: Duration,
    last: Arc<Mutex<HashMap<String, Instant>>>,
}

impl Default for HostPacer {
    fn default() -> Self {
        Self::new(DEFAULT_HOST_GAP)
    }
}

impl HostPacer {
    /// Create a pacer enforcing `gap` between consecutive live requests to the same host.
    #[must_use]
    pub fn new(gap: Duration) -> Self {
        Self {
            gap,
            last: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Wait until at least `gap` has elapsed since the previous live request to `host`.
    pub async fn wait(&self, host: &str) {
        if self.gap.is_zero() {
            return;
        }
        let key = host.to_ascii_lowercase();
        let sleep_for = {
            let mut map = self.last.lock().await;
            let now = Instant::now();
            match map.get(&key).copied() {
                Some(prev) if now < prev + self.gap => {
                    let target = prev + self.gap;
                    map.insert(key, target);
                    Some(target.saturating_duration_since(now))
                }
                _ => {
                    map.insert(key, now);
                    None
                }
            }
        };
        if let Some(d) = sleep_for {
            tokio::time::sleep(d).await;
        }
    }
}
