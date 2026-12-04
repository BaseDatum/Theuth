//! SQLite store (`<data_dir>/webhooks.sqlite`) for received events, MAC-authenticated grants,
//! per-endpoint counters, and secret-rotation timestamps (design doc 231 §2).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::Row as _;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteRow,
    SqliteSynchronous,
};

use crate::grants::Grant;
use crate::wire::Match;

/// Deduplication window: 24 hours in milliseconds.
pub const DEDUPE_WINDOW_MS: u64 = 24 * 3600 * 1000;

/// Retention age cap: 7 days in milliseconds.
pub const RETENTION_MAX_AGE_MS: u64 = 7 * 24 * 3600 * 1000;

/// Retention row cap per endpoint.
pub const RETENTION_MAX_ROWS: i64 = 1000;

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Generate an event id of the form `"ev_<26-char Crockford Base32 ULID>"`.
pub fn generate_event_id(now_ms: u64) -> String {
    let rand_bytes: [u8; 10] = rand::random();
    let mut raw = [0u8; 16];
    // 48-bit big-endian millisecond timestamp
    let ts = now_ms & 0xFFFF_FFFF_FFFF;
    raw[0] = ((ts >> 40) & 0xFF) as u8;
    raw[1] = ((ts >> 32) & 0xFF) as u8;
    raw[2] = ((ts >> 24) & 0xFF) as u8;
    raw[3] = ((ts >> 16) & 0xFF) as u8;
    raw[4] = ((ts >> 8) & 0xFF) as u8;
    raw[5] = (ts & 0xFF) as u8;
    raw[6..16].copy_from_slice(&rand_bytes);

    let mut val = u128::from_be_bytes(raw);
    let mut chars = [0u8; 26];
    for i in (0..26).rev() {
        chars[i] = CROCKFORD[(val & 0x1F) as usize];
        val >>= 5;
    }
    let mut out = String::with_capacity(29);
    out.push_str("ev_");
    out.push_str(std::str::from_utf8(&chars).expect("Crockford Base32 is ASCII"));
    out
}

/// One persisted webhook event (metadata + matched routines; raw body omitted from wire summary).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EventRecord {
    /// Event identifier (`"ev_<ulid>"`).
    pub id: String,
    /// Endpoint name.
    pub endpoint: String,
    /// Delivery identifier (from header/JSON or body SHA-256).
    pub delivery_id: String,
    /// Extracted event type (or `""`).
    pub event_type: String,
    /// Receipt timestamp in Unix milliseconds.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub received_ms: u64,
    /// Visitor IP address (from PROXY v2).
    pub visitor_ip: String,
    /// Raw body length in bytes.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub bytes: u64,
    /// Routine matches from dispatch.
    pub matched: Vec<Match>,
    /// Lifecycle status (`"accepted"` | `"dispatched"` | `"dispatch_error"`).
    pub status: String,
}

/// Persisted event including its raw payload bytes (for dry-run and replay).
#[derive(Clone, Debug)]
pub struct StoredEvent {
    /// Metadata and dispatch results.
    pub record: EventRecord,
    /// Raw HTTP request body bytes.
    pub body: Vec<u8>,
}

/// Input to insert a newly verified event.
#[derive(Clone, Debug)]
pub struct NewEvent<'a> {
    /// Event identifier (`"ev_<ulid>"`).
    pub id: &'a str,
    /// Endpoint name.
    pub endpoint: &'a str,
    /// Delivery identifier.
    pub delivery_id: &'a str,
    /// Event type.
    pub event_type: &'a str,
    /// Receipt timestamp in Unix milliseconds.
    pub received_ms: u64,
    /// Visitor IP string.
    pub visitor_ip: &'a str,
    /// Raw body bytes.
    pub body: &'a [u8],
}

/// Outcome of [`Store::record_or_dedupe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertOutcome {
    /// New event persisted.
    Inserted,
    /// Duplicate `(endpoint, delivery_id)` seen within 24 hours.
    Duplicate,
}

/// Per-endpoint traffic counters (design 231 §2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EndpointCounters {
    /// Accepted (non-duplicate) events.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub accepted: u64,
    /// Rejections keyed by reason (e.g. `"unauthorized"`, `"ip_denied"`, `"rate_limited"`).
    pub rejected: BTreeMap<String, u64>,
    /// Total accepted body bytes.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub bytes: u64,
    /// Timestamp (Unix ms) of the last accepted event, if any.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub last_ms: Option<u64>,
}

/// Persistent SQLite store for `webhooks`.
#[derive(Clone, Debug)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    /// Open or create `<path>` and run the `webhooks` migrations.
    pub async fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create dir {}", parent.display()))?;
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .pragma("auto_vacuum", "INCREMENTAL")
            .pragma("temp_store", "MEMORY")
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", path.display()))?;
        platform::startup::migrate::run("webhooks", &sqlx::migrate!("./migrations"), &pool)
            .await
            .context("run webhooks migrations")?;
        if let Err(e) =
            platform::startup::ensure_incremental_auto_vacuum(&pool, path, "webhooks").await
        {
            tracing::warn!("webhooks: auto_vacuum migration failed: {e:#}; continuing");
        }
        Ok(Self { pool })
    }

    /// Underlying pool (useful for testing tamper scenarios).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    // ---- Grants ----

    /// Fetch the stored grant for `name`, if any.
    pub async fn get_grant(&self, name: &str) -> anyhow::Result<Option<Grant>> {
        let row = sqlx::query(
            "SELECT name, sha256, approved_at, approved_via, mac FROM grants WHERE name = ?1",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Grant {
            name: r.get("name"),
            sha256: r.get("sha256"),
            approved_at: r.get("approved_at"),
            approved_via: r.get("approved_via"),
            mac: r.get("mac"),
        }))
    }

    /// Fetch all stored grants keyed by endpoint name.
    pub async fn list_grants(&self) -> anyhow::Result<BTreeMap<String, Grant>> {
        let rows = sqlx::query("SELECT name, sha256, approved_at, approved_via, mac FROM grants")
            .fetch_all(&self.pool)
            .await?;
        let mut out = BTreeMap::new();
        for r in rows {
            let g = Grant {
                name: r.get("name"),
                sha256: r.get("sha256"),
                approved_at: r.get("approved_at"),
                approved_via: r.get("approved_via"),
                mac: r.get("mac"),
            };
            out.insert(g.name.clone(), g);
        }
        Ok(out)
    }

    /// Insert or replace a signed grant row.
    pub async fn put_grant(&self, grant: &Grant) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO grants (name, sha256, approved_at, approved_via, mac)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(name) DO UPDATE SET
                sha256 = excluded.sha256,
                approved_at = excluded.approved_at,
                approved_via = excluded.approved_via,
                mac = excluded.mac",
        )
        .bind(&grant.name)
        .bind(&grant.sha256)
        .bind(&grant.approved_at)
        .bind(&grant.approved_via)
        .bind(&grant.mac)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Delete a grant row (revoke).
    pub async fn delete_grant(&self, name: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM grants WHERE name = ?1")
            .bind(name)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ---- Events ----

    /// Atomically deduplicate (24 h window) and persist a new event, then apply retention
    /// (7 days or 1000 rows per endpoint, whichever is smaller).
    pub async fn record_or_dedupe(&self, ev: &NewEvent<'_>) -> anyhow::Result<InsertOutcome> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT received_ms FROM events WHERE endpoint = ?1 AND delivery_id = ?2",
        )
        .bind(ev.endpoint)
        .bind(ev.delivery_id)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(prev_ms) = existing {
            let prev = u64::try_from(prev_ms).unwrap_or(0);
            if ev.received_ms.saturating_sub(prev) <= DEDUPE_WINDOW_MS {
                tx.commit().await?;
                return Ok(InsertOutcome::Duplicate);
            }
            // Older than 24h: allow re-delivery with the same delivery_id by replacing the stale row.
            sqlx::query("DELETE FROM events WHERE endpoint = ?1 AND delivery_id = ?2")
                .bind(ev.endpoint)
                .bind(ev.delivery_id)
                .execute(&mut *tx)
                .await?;
        }

        let bytes_len = i64::try_from(ev.body.len()).unwrap_or(i64::MAX);
        let received = i64::try_from(ev.received_ms).unwrap_or(i64::MAX);
        sqlx::query(
            "INSERT INTO events (id, endpoint, delivery_id, type, received_ms, visitor_ip, bytes, body, matched, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '[]', 'accepted')",
        )
        .bind(ev.id)
        .bind(ev.endpoint)
        .bind(ev.delivery_id)
        .bind(ev.event_type)
        .bind(received)
        .bind(ev.visitor_ip)
        .bind(bytes_len)
        .bind(ev.body)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        self.prune_endpoint(ev.endpoint, ev.received_ms).await?;
        Ok(InsertOutcome::Inserted)
    }

    /// Enforce retention on one endpoint: drop rows older than 7 days and keep at most 1000 rows.
    pub async fn prune_endpoint(&self, endpoint: &str, now_ms: u64) -> anyhow::Result<u64> {
        let cutoff = i64::try_from(now_ms.saturating_sub(RETENTION_MAX_AGE_MS)).unwrap_or(0);
        let r1 = sqlx::query("DELETE FROM events WHERE endpoint = ?1 AND received_ms < ?2")
            .bind(endpoint)
            .bind(cutoff)
            .execute(&self.pool)
            .await?
            .rows_affected();
        let r2 = sqlx::query(
            "DELETE FROM events
             WHERE endpoint = ?1
               AND id NOT IN (
                   SELECT id FROM events
                   WHERE endpoint = ?1
                   ORDER BY received_ms DESC, id DESC
                   LIMIT ?2
               )",
        )
        .bind(endpoint)
        .bind(RETENTION_MAX_ROWS)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(r1 + r2)
    }

    /// Update an event's dispatch `matched` JSON and `status`.
    pub async fn update_event_dispatch(
        &self,
        id: &str,
        matched: &[Match],
        status: &str,
    ) -> anyhow::Result<()> {
        let json = serde_json::to_string(matched)?;
        sqlx::query("UPDATE events SET matched = ?1, status = ?2 WHERE id = ?3")
            .bind(json)
            .bind(status)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Load one event including its raw body bytes.
    pub async fn get_event(&self, id: &str) -> anyhow::Result<Option<StoredEvent>> {
        let row = sqlx::query(
            "SELECT id, endpoint, delivery_id, type, received_ms, visitor_ip, bytes, body, matched, status
             FROM events WHERE id = ?1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(row_to_stored_event))
    }

    /// List recent events (newest first), optionally filtered to one endpoint.
    pub async fn list_events(
        &self,
        endpoint: Option<&str>,
        limit: u32,
    ) -> anyhow::Result<Vec<EventRecord>> {
        let lim = i64::from(limit.clamp(1, 500));
        let rows = match endpoint {
            Some(ep) => {
                sqlx::query(
                    "SELECT id, endpoint, delivery_id, type, received_ms, visitor_ip, bytes, matched, status
                     FROM events WHERE endpoint = ?1
                     ORDER BY received_ms DESC, id DESC
                     LIMIT ?2",
                )
                .bind(ep)
                .bind(lim)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    "SELECT id, endpoint, delivery_id, type, received_ms, visitor_ip, bytes, matched, status
                     FROM events
                     ORDER BY received_ms DESC, id DESC
                     LIMIT ?1",
                )
                .bind(lim)
                .fetch_all(&self.pool)
                .await?
            }
        };
        Ok(rows.into_iter().map(row_to_event_record).collect())
    }

    // ---- Counters ----

    /// Increment accepted count, bytes, and `last_ms` for `endpoint`.
    pub async fn record_accepted(
        &self,
        endpoint: &str,
        bytes: u64,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        let b = i64::try_from(bytes).unwrap_or(i64::MAX);
        let ts = i64::try_from(now_ms).unwrap_or(i64::MAX);
        sqlx::query(
            "INSERT INTO counters (endpoint, accepted, rejected, bytes, last_ms)
             VALUES (?1, 1, '{}', ?2, ?3)
             ON CONFLICT(endpoint) DO UPDATE SET
                accepted = counters.accepted + 1,
                bytes = counters.bytes + excluded.bytes,
                last_ms = CASE
                    WHEN counters.last_ms IS NULL OR excluded.last_ms > counters.last_ms
                    THEN excluded.last_ms
                    ELSE counters.last_ms
                END",
        )
        .bind(endpoint)
        .bind(b)
        .bind(ts)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Increment one rejection reason counter for `endpoint`.
    pub async fn record_rejected(&self, endpoint: &str, reason: &str) -> anyhow::Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing: Option<String> =
            sqlx::query_scalar("SELECT rejected FROM counters WHERE endpoint = ?1")
                .bind(endpoint)
                .fetch_optional(&mut *tx)
                .await?;
        let mut map: BTreeMap<String, u64> = existing
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        *map.entry(reason.to_owned()).or_insert(0) += 1;
        let json = serde_json::to_string(&map)?;
        sqlx::query(
            "INSERT INTO counters (endpoint, accepted, rejected, bytes, last_ms)
             VALUES (?1, 0, ?2, 0, NULL)
             ON CONFLICT(endpoint) DO UPDATE SET rejected = excluded.rejected",
        )
        .bind(endpoint)
        .bind(json)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Read counters for one endpoint (defaults to zeroes if unseen).
    pub async fn get_counters(&self, endpoint: &str) -> anyhow::Result<EndpointCounters> {
        let row = sqlx::query(
            "SELECT accepted, rejected, bytes, last_ms FROM counters WHERE endpoint = ?1",
        )
        .bind(endpoint)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(row_to_counters).unwrap_or_default())
    }

    /// Read counters for all endpoints.
    pub async fn all_counters(&self) -> anyhow::Result<BTreeMap<String, EndpointCounters>> {
        let rows = sqlx::query("SELECT endpoint, accepted, rejected, bytes, last_ms FROM counters")
            .fetch_all(&self.pool)
            .await?;
        let mut out = BTreeMap::new();
        for r in rows {
            let ep: String = r.get("endpoint");
            out.insert(ep, row_to_counters(r));
        }
        Ok(out)
    }

    /// Sum of accepted `bytes` across all endpoints.
    pub async fn total_bytes(&self) -> anyhow::Result<u64> {
        let total: Option<i64> = sqlx::query_scalar("SELECT SUM(bytes) FROM counters")
            .fetch_one(&self.pool)
            .await?;
        Ok(total.and_then(|v| u64::try_from(v).ok()).unwrap_or(0))
    }

    // ---- Endpoint rotation metadata ----

    /// Get the recorded `rotated_ms` for `endpoint`, if any.
    pub async fn get_rotated_ms(&self, endpoint: &str) -> anyhow::Result<Option<u64>> {
        let val: Option<Option<i64>> =
            sqlx::query_scalar("SELECT rotated_ms FROM endpoint_meta WHERE endpoint = ?1")
                .bind(endpoint)
                .fetch_optional(&self.pool)
                .await?;
        Ok(val.flatten().and_then(|v| u64::try_from(v).ok()))
    }

    /// Record the latest observed vault secret version for `endpoint`; if the version increased
    /// from a previously observed non-zero version, stamp `rotated_ms = now_ms`.
    /// Returns the effective `rotated_ms`.
    pub async fn observe_secret_version(
        &self,
        endpoint: &str,
        current_version: u32,
        now_ms: u64,
    ) -> anyhow::Result<Option<u64>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row =
            sqlx::query("SELECT secret_version, rotated_ms FROM endpoint_meta WHERE endpoint = ?1")
                .bind(endpoint)
                .fetch_optional(&mut *tx)
                .await?;

        let (prev_v, prev_rot): (u32, Option<u64>) = match row {
            Some(r) => {
                let v: i64 = r.get("secret_version");
                let rot: Option<i64> = r.get("rotated_ms");
                (
                    u32::try_from(v).unwrap_or(0),
                    rot.and_then(|x| u64::try_from(x).ok()),
                )
            }
            None => (0, None),
        };

        let new_rot = if prev_v != 0 && current_version != prev_v {
            Some(now_ms)
        } else {
            prev_rot
        };

        if prev_v != current_version || prev_rot != new_rot {
            sqlx::query(
                "INSERT INTO endpoint_meta (endpoint, secret_version, rotated_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(endpoint) DO UPDATE SET
                    secret_version = excluded.secret_version,
                    rotated_ms = excluded.rotated_ms",
            )
            .bind(endpoint)
            .bind(i64::from(current_version))
            .bind(new_rot.map(|x| i64::try_from(x).unwrap_or(i64::MAX)))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(new_rot)
    }

    /// Explicitly set `rotated_ms` for `endpoint` (e.g. when rotating or in tests).
    pub async fn set_rotated_ms(&self, endpoint: &str, rotated_ms: u64) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO endpoint_meta (endpoint, secret_version, rotated_ms)
             VALUES (?1, 0, ?2)
             ON CONFLICT(endpoint) DO UPDATE SET rotated_ms = excluded.rotated_ms",
        )
        .bind(endpoint)
        .bind(i64::try_from(rotated_ms).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

fn row_to_event_record(r: SqliteRow) -> EventRecord {
    let matched_raw: String = r.get("matched");
    let matched: Vec<Match> = serde_json::from_str(&matched_raw).unwrap_or_default();
    let received_ms: i64 = r.get("received_ms");
    let bytes: i64 = r.get("bytes");
    EventRecord {
        id: r.get("id"),
        endpoint: r.get("endpoint"),
        delivery_id: r.get("delivery_id"),
        event_type: r.get("type"),
        received_ms: u64::try_from(received_ms).unwrap_or(0),
        visitor_ip: r.get("visitor_ip"),
        bytes: u64::try_from(bytes).unwrap_or(0),
        matched,
        status: r.get("status"),
    }
}

fn row_to_stored_event(r: SqliteRow) -> StoredEvent {
    let body: Vec<u8> = r.get("body");
    let record = row_to_event_record(r);
    StoredEvent { record, body }
}

fn row_to_counters(r: SqliteRow) -> EndpointCounters {
    let accepted: i64 = r.get("accepted");
    let rejected_raw: String = r.get("rejected");
    let bytes: i64 = r.get("bytes");
    let last_ms: Option<i64> = r.get("last_ms");
    EndpointCounters {
        accepted: u64::try_from(accepted).unwrap_or(0),
        rejected: serde_json::from_str(&rejected_raw).unwrap_or_default(),
        bytes: u64::try_from(bytes).unwrap_or(0),
        last_ms: last_ms.and_then(|v| u64::try_from(v).ok()),
    }
}
