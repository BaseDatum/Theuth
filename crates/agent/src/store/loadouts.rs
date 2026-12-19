//! 245: SQLite persistence for frozen per-session profile loadouts (`session_loadouts`)
//! and on-request group load events (`session_loadout_events`).
//!
//! Both tables are node-local (not in `store::capture::ATTACHED`), so
//! `SESSIONS_WIRE_SCHEMA` stays unchanged.

use anyhow::Context;
use runtime::SessionId;
use tools::SessionLoadout;

use super::Store;
use crate::profiles::SessionLoadoutEvent;

impl Store {
    /// Persist (or replace) the frozen [`SessionLoadout`] for `session`.
    pub async fn save_session_loadout(
        &self,
        session: SessionId,
        loadout: &SessionLoadout,
    ) -> anyhow::Result<()> {
        let sid = session.to_string();
        let json = serde_json::to_string(loadout).context("serialize session loadout")?;
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT INTO session_loadouts (session_id, loadout_json, frozen_at_ms) \
             VALUES (?, ?, ?) \
             ON CONFLICT(session_id) DO UPDATE SET \
               loadout_json = excluded.loadout_json, \
               frozen_at_ms = excluded.frozen_at_ms",
        )
        .bind(&sid)
        .bind(&json)
        .bind(loadout.frozen_at_ms)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Load the persisted frozen [`SessionLoadout`] for `session`, if one was saved.
    pub async fn session_loadout(
        &self,
        session: SessionId,
    ) -> anyhow::Result<Option<SessionLoadout>> {
        let sid = session.to_string();
        let row: Option<(String,)> =
            sqlx::query_as("SELECT loadout_json FROM session_loadouts WHERE session_id = ?")
                .bind(&sid)
                .fetch_optional(&self.read)
                .await?;
        match row {
            Some((json,)) => {
                let parsed: SessionLoadout =
                    serde_json::from_str(&json).context("parse session_loadouts.loadout_json")?;
                Ok(Some(parsed))
            }
            None => Ok(None),
        }
    }

    /// Record a logged on-request group load event in `session_loadout_events`.
    pub async fn record_loadout_event(
        &self,
        session: SessionId,
        group_name: &str,
        event_kind: &str,
        loaded_at_ms: i64,
        detail: Option<&str>,
    ) -> anyhow::Result<i64> {
        let sid = session.to_string();
        let mut tx = self.begin_write().await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO session_loadout_events \
             (session_id, group_name, event_kind, loaded_at_ms, detail) \
             VALUES (?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(&sid)
        .bind(group_name)
        .bind(event_kind)
        .bind(loaded_at_ms)
        .bind(detail)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Read all logged loadout events for `session` in chronological order.
    pub async fn session_loadout_events(
        &self,
        session: SessionId,
    ) -> anyhow::Result<Vec<SessionLoadoutEvent>> {
        let sid = session.to_string();
        let rows: Vec<(i64, String, String, i64, Option<String>)> = sqlx::query_as(
            "SELECT id, group_name, event_kind, loaded_at_ms, detail \
             FROM session_loadout_events WHERE session_id = ? ORDER BY loaded_at_ms, id",
        )
        .bind(&sid)
        .fetch_all(&self.read)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, group_name, event_kind, loaded_at_ms, detail)| SessionLoadoutEvent {
                    id,
                    group_name,
                    event_kind,
                    loaded_at_ms,
                    detail,
                },
            )
            .collect())
    }

    /// Whether the owner switched on "subagents may exceed this session" for `session`
    /// (`session_subagent_exceed`).
    pub async fn session_subagents_exceed(&self, session: SessionId) -> anyhow::Result<bool> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT session_id FROM session_subagent_exceed WHERE session_id = ?")
                .bind(session.to_string())
                .fetch_optional(&self.read)
                .await?;
        Ok(row.is_some())
    }

    /// Set or clear the owner's "subagents may exceed this session" switch for `session`.
    pub async fn set_session_subagents_exceed(
        &self,
        session: SessionId,
        on: bool,
    ) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        let q = if on {
            "INSERT OR IGNORE INTO session_subagent_exceed (session_id) VALUES (?)"
        } else {
            "DELETE FROM session_subagent_exceed WHERE session_id = ?"
        };
        sqlx::query(q)
            .bind(session.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
