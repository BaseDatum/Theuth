//! SQLite store for [`WidgetSpec`] records (`<data_dir>/widgets.sqlite`) with mesh sync
//! via `replica::attach`.
//!
//! - `widgets` table is replicated across the user's mesh (`hlc` left NULL on local writes;
//!   `replica` stamps it at capture).
//! - `widget_push_state` table is local-only operational telemetry (push rate limiting,
//!   daily budget counter, last resolved snapshot cache, last error).

use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use sqlx::Row as _;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};

use crate::model::{DAILY_PUSH_BUDGET, WidgetSnapshot, WidgetSpec, WidgetSummary};
use crate::snapshot::PushRateState;

/// SQLite filename under `<data_dir>`.
pub const DB: &str = "widgets.sqlite";

/// Replicated tables passed to `replica::attach`.
pub const REPLICATED_TABLES: &[&str] = &["widgets", "widget_push_tokens"];

/// Registered WidgetKit push token for one `(device_id, widget_id)` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WidgetPushTokenRow {
    pub device_id: String,
    pub widget_id: String,
    pub push_token: String,
    pub app_id: String,
    pub sandbox: bool,
    pub updated_ms: u64,
}

/// Local operational telemetry for one widget.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalPushState {
    pub rate: PushRateState,
    pub last_snapshot_ms: Option<u64>,
    pub latest_snapshot: Option<WidgetSnapshot>,
    pub last_error: Option<String>,
}

/// Handle to `<data_dir>/widgets.sqlite`. Cheap to clone (`SqlitePool` is `Arc`-backed).
#[derive(Clone)]
pub struct WidgetStore {
    pool: SqlitePool,
}

impl WidgetStore {
    /// Open or create `<data_dir>/widgets.sqlite` and run migrations.
    pub async fn open(data_dir: &Path) -> anyhow::Result<Self> {
        tokio::fs::create_dir_all(data_dir)
            .await
            .with_context(|| format!("create {}", data_dir.display()))?;
        let path = data_dir.join(DB);
        Self::open_path(&path).await
    }

    /// Open or create the SQLite database at an explicit file path (used in tests).
    pub async fn open_path(path: &Path) -> anyhow::Result<Self> {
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
        platform::startup::migrate::run("widgets", &sqlx::migrate!("./migrations"), &pool)
            .await
            .context("run widgets migrations")?;
        if let Err(e) =
            platform::startup::ensure_incremental_auto_vacuum(&pool, path, "widgets").await
        {
            tracing::warn!("widgets: auto_vacuum migration failed: {e:#}; continuing");
        }
        Ok(Self { pool })
    }

    /// Underlying pool (`replica::attach` takes this).
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Insert or update a [`WidgetSpec`] in the replicated `widgets` table.
    /// Leaves `hlc` NULL so `replica` stamps it at capture.
    pub async fn put_spec(&self, spec: &WidgetSpec) -> anyhow::Result<()> {
        let spec_json = serde_json::to_string(spec).context("serialize WidgetSpec")?;
        let deck_id = spec.data.as_ref().and_then(|d| d.deck_id());
        sqlx::query(
            "INSERT INTO widgets (id, name, rev, spec_json, deck_id, created_by, updated_ms, hlc)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                rev = excluded.rev,
                spec_json = excluded.spec_json,
                deck_id = excluded.deck_id,
                created_by = excluded.created_by,
                updated_ms = excluded.updated_ms,
                hlc = NULL",
        )
        .bind(&spec.id)
        .bind(&spec.name)
        .bind(i64::try_from(spec.rev).unwrap_or(i64::MAX))
        .bind(spec_json)
        .bind(deck_id)
        .bind(&spec.created_by)
        .bind(i64::try_from(spec.updated_ms).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await
        .context("upsert widget spec")?;
        Ok(())
    }

    /// Load one [`WidgetSpec`] by id.
    pub async fn get_spec(&self, id: &str) -> anyhow::Result<Option<WidgetSpec>> {
        let row = sqlx::query("SELECT spec_json FROM widgets WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .context("select widget spec")?;
        let Some(row) = row else {
            return Ok(None);
        };
        let raw: Option<String> = row.try_get("spec_json")?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let spec: WidgetSpec =
            serde_json::from_str(&raw).context("deserialize stored WidgetSpec")?;
        Ok(Some(spec))
    }

    /// List all stored [`WidgetSpec`]s ordered by `updated_ms DESC, id ASC`.
    pub async fn list_specs(&self) -> anyhow::Result<Vec<WidgetSpec>> {
        let rows = sqlx::query(
            "SELECT spec_json FROM widgets WHERE spec_json IS NOT NULL ORDER BY updated_ms DESC, id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .context("list widget specs")?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let raw: String = row.try_get("spec_json")?;
            match serde_json::from_str::<WidgetSpec>(&raw) {
                Ok(spec) => out.push(spec),
                Err(e) => tracing::warn!("widgets: skipping corrupt widget spec row: {e}"),
            }
        }
        Ok(out)
    }

    /// List all widgets bound to `deck_id`.
    pub async fn list_specs_for_deck(&self, deck_id: &str) -> anyhow::Result<Vec<WidgetSpec>> {
        let rows = sqlx::query(
            "SELECT spec_json FROM widgets WHERE deck_id = ?1 AND spec_json IS NOT NULL ORDER BY id ASC",
        )
        .bind(deck_id)
        .fetch_all(&self.pool)
        .await
        .context("list widgets for deck")?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let raw: String = row.try_get("spec_json")?;
            if let Ok(spec) = serde_json::from_str::<WidgetSpec>(&raw) {
                out.push(spec);
            }
        }
        Ok(out)
    }

    /// Distinct deck IDs currently referenced by at least one widget.
    pub async fn bound_deck_ids(&self) -> anyhow::Result<Vec<String>> {
        let rows = sqlx::query(
            "SELECT DISTINCT deck_id FROM widgets WHERE deck_id IS NOT NULL AND deck_id != ''",
        )
        .fetch_all(&self.pool)
        .await
        .context("list bound deck ids")?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let deck_id: String = row.try_get("deck_id")?;
            out.push(deck_id);
        }
        Ok(out)
    }

    /// Delete a widget by id (replicated tombstone in `widgets`, plus cleanup of local push state).
    /// Returns `true` if a row existed and was deleted.
    pub async fn delete_spec(&self, id: &str) -> anyhow::Result<bool> {
        let res = sqlx::query("DELETE FROM widgets WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await
            .context("delete widget spec")?;
        let _ = sqlx::query("DELETE FROM widget_push_state WHERE widget_id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await;
        Ok(res.rows_affected() > 0)
    }

    /// Read local push/snapshot telemetry for one widget.
    pub async fn get_push_state(&self, widget_id: &str) -> anyhow::Result<LocalPushState> {
        let row = sqlx::query(
            "SELECT last_push_ms, push_day_key, pushes_today, last_content_hash,
                    last_snapshot_ms, last_snapshot_json, last_error
             FROM widget_push_state WHERE widget_id = ?1",
        )
        .bind(widget_id)
        .fetch_optional(&self.pool)
        .await
        .context("select widget_push_state")?;
        let Some(row) = row else {
            return Ok(LocalPushState::default());
        };
        let last_push_ms: Option<i64> = row.try_get("last_push_ms")?;
        let push_day_key: i64 = row.try_get("push_day_key")?;
        let pushes_today: i64 = row.try_get("pushes_today")?;
        let last_content_hash: Option<String> = row.try_get("last_content_hash")?;
        let last_snapshot_ms: Option<i64> = row.try_get("last_snapshot_ms")?;
        let last_snapshot_json: Option<String> = row.try_get("last_snapshot_json")?;
        let last_error: Option<String> = row.try_get("last_error")?;

        let latest_snapshot = last_snapshot_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<WidgetSnapshot>(s).ok());
        Ok(LocalPushState {
            rate: PushRateState {
                last_push_ms: last_push_ms.and_then(|v| u64::try_from(v).ok()),
                push_day_key: u64::try_from(push_day_key).unwrap_or(0),
                pushes_today: u32::try_from(pushes_today).unwrap_or(0),
                last_content_hash,
            },
            last_snapshot_ms: last_snapshot_ms.and_then(|v| u64::try_from(v).ok()),
            latest_snapshot,
            last_error,
        })
    }

    /// Persist updated local push/snapshot state for one widget.
    pub async fn save_push_state(
        &self,
        widget_id: &str,
        state: &LocalPushState,
    ) -> anyhow::Result<()> {
        let snap_json = state
            .latest_snapshot
            .as_ref()
            .and_then(|s| serde_json::to_string(s).ok());
        sqlx::query(
            "INSERT INTO widget_push_state (
                widget_id, last_push_ms, push_day_key, pushes_today,
                last_content_hash, last_snapshot_ms, last_snapshot_json, last_error
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(widget_id) DO UPDATE SET
                last_push_ms = excluded.last_push_ms,
                push_day_key = excluded.push_day_key,
                pushes_today = excluded.pushes_today,
                last_content_hash = excluded.last_content_hash,
                last_snapshot_ms = excluded.last_snapshot_ms,
                last_snapshot_json = excluded.last_snapshot_json,
                last_error = excluded.last_error",
        )
        .bind(widget_id)
        .bind(state.rate.last_push_ms.and_then(|v| i64::try_from(v).ok()))
        .bind(i64::try_from(state.rate.push_day_key).unwrap_or(0))
        .bind(i64::from(state.rate.pushes_today))
        .bind(&state.rate.last_content_hash)
        .bind(state.last_snapshot_ms.and_then(|v| i64::try_from(v).ok()))
        .bind(snap_json)
        .bind(&state.last_error)
        .execute(&self.pool)
        .await
        .context("upsert widget_push_state")?;
        Ok(())
    }

    /// Build a [`WidgetSummary`] combining a spec with its local push telemetry at `now_ms`.
    pub async fn summarize(&self, spec: WidgetSpec, now_ms: u64) -> anyhow::Result<WidgetSummary> {
        let local = self.get_push_state(&spec.id).await?;
        Ok(WidgetSummary {
            pushes_today: local.rate.pushes_for_day(now_ms),
            daily_budget: DAILY_PUSH_BUDGET,
            last_push_ms: local.rate.last_push_ms,
            last_snapshot_ms: local.last_snapshot_ms,
            last_error: local.last_error,
            latest_snapshot: local.latest_snapshot,
            spec,
        })
    }

    /// List all widgets as [`WidgetSummary`] entries.
    pub async fn list_summaries(&self, now_ms: u64) -> anyhow::Result<Vec<WidgetSummary>> {
        let specs = self.list_specs().await?;
        let mut out = Vec::with_capacity(specs.len());
        for spec in specs {
            out.push(self.summarize(spec, now_ms).await?);
        }
        Ok(out)
    }

    /// Upsert a WidgetKit push token for `(device_id, widget_id)` (or `widget_id = "*"`).
    pub async fn put_push_token(&self, row: &WidgetPushTokenRow) -> anyhow::Result<()> {
        let id = format!("{}:{}", row.device_id, row.widget_id);
        sqlx::query(
            "INSERT INTO widget_push_tokens (id, device_id, widget_id, push_token, app_id, sandbox, updated_ms, hlc)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)
             ON CONFLICT(id) DO UPDATE SET
                push_token = excluded.push_token,
                app_id = excluded.app_id,
                sandbox = excluded.sandbox,
                updated_ms = excluded.updated_ms,
                hlc = NULL",
        )
        .bind(id)
        .bind(&row.device_id)
        .bind(&row.widget_id)
        .bind(&row.push_token)
        .bind(&row.app_id)
        .bind(i64::from(row.sandbox))
        .bind(i64::try_from(row.updated_ms).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await
        .context("upsert widget push token")?;
        Ok(())
    }

    /// List registered WidgetKit push tokens applicable to `widget_id` (exact match or `"*"`).
    pub async fn list_push_tokens_for_widget(
        &self,
        widget_id: &str,
    ) -> anyhow::Result<Vec<WidgetPushTokenRow>> {
        let rows = sqlx::query(
            "SELECT device_id, widget_id, push_token, app_id, sandbox, updated_ms
             FROM widget_push_tokens
             WHERE (widget_id = ?1 OR widget_id = '*') AND push_token IS NOT NULL",
        )
        .bind(widget_id)
        .fetch_all(&self.pool)
        .await
        .context("list widget push tokens")?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let device_id: Option<String> = row.try_get("device_id")?;
            let wid: Option<String> = row.try_get("widget_id")?;
            let push_token: Option<String> = row.try_get("push_token")?;
            let app_id: Option<String> = row.try_get("app_id")?;
            let sandbox: Option<i64> = row.try_get("sandbox")?;
            let updated_ms: Option<i64> = row.try_get("updated_ms")?;
            if let (Some(device_id), Some(wid), Some(push_token), Some(app_id)) =
                (device_id, wid, push_token, app_id)
            {
                out.push(WidgetPushTokenRow {
                    device_id,
                    widget_id: wid,
                    push_token,
                    app_id,
                    sandbox: sandbox.unwrap_or(0) != 0,
                    updated_ms: updated_ms.and_then(|v| u64::try_from(v).ok()).unwrap_or(0),
                });
            }
        }
        Ok(out)
    }

    /// Remove a WidgetKit push token for `(device_id, widget_id)`.
    pub async fn delete_push_token(
        &self,
        device_id: &str,
        widget_id: &str,
    ) -> anyhow::Result<bool> {
        let id = format!("{device_id}:{widget_id}");
        let res = sqlx::query("DELETE FROM widget_push_tokens WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await
            .context("delete widget push token")?;
        Ok(res.rows_affected() > 0)
    }
}
