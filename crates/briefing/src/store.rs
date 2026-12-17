//! The `briefings` / `briefing_lines` tables in the roster sqlite (migration
//! `roster/migrations/0010_briefings.sql`).

use crate::ports::BriefingStore;
use crate::wire::{BriefingId, BriefingLogRow, BriefingState};
use sqlx::Row as _;
use sqlx::sqlite::SqlitePool;

fn enum_name<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn i(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// The sqlite store.
#[derive(Clone)]
pub struct SqliteStore {
    pool: SqlitePool,
}

impl SqliteStore {
    /// Open the roster store at `path` (runs its migrations).
    pub async fn open(path: &std::path::Path) -> anyhow::Result<Self> {
        let store = roster::store::Store::open(path).await?;
        Ok(Self {
            pool: store.pool().clone(),
        })
    }
}

#[async_trait::async_trait]
impl BriefingStore for SqliteStore {
    async fn save(&self, s: &BriefingState, ended_ms: Option<u64>) -> Result<(), String> {
        let items = serde_json::to_string(&s.items).map_err(|e| e.to_string())?;
        let heard = serde_json::to_string(&s.heard).map_err(|e| e.to_string())?;
        let recap = s
            .recap
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| e.to_string())?;
        sqlx::query(
            "INSERT INTO briefings (id, surface, status, started_ms, ended_ms, items, heard, recap)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (id) DO UPDATE SET surface = excluded.surface, status = excluded.status,
               ended_ms = excluded.ended_ms, items = excluded.items, heard = excluded.heard,
               recap = excluded.recap",
        )
        .bind(&s.id.0)
        .bind(enum_name(&s.surface))
        .bind(enum_name(&s.status))
        .bind(i(s.started_ms))
        .bind(ended_ms.map(i))
        .bind(items)
        .bind(heard)
        .bind(recap)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    async fn append(&self, id: &BriefingId, rows: &[BriefingLogRow]) -> Result<(), String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        for r in rows {
            let refs = serde_json::to_string(&r.refs).map_err(|e| e.to_string())?;
            sqlx::query(
                "INSERT INTO briefing_lines (briefing, seq, item, text, refs, model, validator, at_ms)
                 SELECT ?, ?, ?, ?, ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM briefings WHERE id = ?)",
            )
            .bind(&id.0)
            .bind(i64::from(r.seq))
            .bind(&r.item)
            .bind(&r.text)
            .bind(refs)
            .bind(&r.model)
            .bind(&r.validator)
            .bind(i(r.at_ms))
            .bind(&id.0)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        }
        tx.commit().await.map_err(|e| e.to_string())
    }

    async fn log(&self, id: &BriefingId) -> Result<Vec<BriefingLogRow>, String> {
        let rows = sqlx::query(
            "SELECT seq, item, text, refs, model, validator, at_ms FROM briefing_lines
             WHERE briefing = ? ORDER BY seq, rowid",
        )
        .bind(&id.0)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|r| BriefingLogRow {
                seq: u32::try_from(r.get::<i64, _>("seq")).unwrap_or(0),
                item: r.get("item"),
                text: r.get("text"),
                refs: serde_json::from_str(&r.get::<String, _>("refs")).unwrap_or_default(),
                model: r.get("model"),
                validator: r.get("validator"),
                at_ms: u64::try_from(r.get::<i64, _>("at_ms")).unwrap_or(0),
            })
            .collect())
    }
}
