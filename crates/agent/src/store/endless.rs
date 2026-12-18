//! 137: `sessions.memory`, the unit cache (`endless_units`), the tree
//! (`endless_nodes` + the FTS5 mirror `endless_lines_fts`) and the compactor
//! ledger (`endless_calls`). Row shapes live here; the pure logic in
//! `crate::endless`.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use genai::chat::ChatMessage;
use runtime::SessionId;
use sqlx::{FromRow, SqliteConnection};

use super::Store;
use crate::context::Mask;
use crate::endless::compactor::CallRow;
use crate::endless::tree::{Kind, Node};
use crate::endless::{EndlessStats, GuardTrips, MemoryMode, TailOverride, UnitFilter};

/// The session's endless columns (R1-D4 base, R1-D6 filter, 137G pause and models).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EndlessMeta {
    /// `sessions.memory`.
    pub mode: MemoryMode,
    /// `sessions.endless_filter`.
    pub filter: UnitFilter,
    /// `sessions.endless_base`: first unit the tree covers.
    pub base: u64,
    /// `sessions.endless_view_bytes`: the user's per-session view budget (R1b).
    pub view_bytes: Option<u32>,
    /// `sessions.endless_paused` (137G): `user` | `spend`; `None` = running.
    pub paused_by: Option<String>,
    /// `sessions.endless_spend_override` (137G G11): the UTC day the user resumed past the cap.
    pub spend_override: Option<String>,
    /// `sessions.endless_model` (137G): this chat's own compactor pick.
    pub model_override: Option<String>,
    /// `sessions.endless_agent_model` (137G): the desk agent's `memory_model`.
    pub agent_model: Option<String>,
    /// `sessions.endless_effort` (194): this chat's own compactor effort.
    pub effort_override: Option<String>,
    /// `sessions.endless_agent_effort` (194): the desk agent's `memory_effort`.
    pub agent_effort: Option<String>,
    /// `sessions.endless_tail_mode/low/high` (201 §4.2): the user's
    /// per-session tail override; `None` = inherit.
    pub tail: Option<TailOverride>,
    /// Whether this session is a hired-agent desk (`sessions.desk IS NOT NULL`)
    /// or a desk stream (`sessions.kind = 'stream'` / `sessions.stream_of IS NOT NULL`).
    pub is_desk_or_stream: bool,
    /// `sessions.stream_of`: parent desk session id when this is a desk stream.
    pub stream_of: Option<SessionId>,
}

/// 201 §4.3 (P2): one `endless_generations` row — a generation's frozen view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenerationRow {
    /// Generation number (1 = the session's first).
    pub n: u32,
    /// First unit the view does not cover (the tail's first unit).
    pub t_cut: u64,
    /// First `messages.seq` still in the tail.
    pub first_seq: i64,
    /// The rendered view blocks, `(text, mark)`.
    pub blocks: Vec<(String, bool)>,
    /// 201 §9 (P6a): the ledger snapshot frozen with this generation
    /// (`None`: the ledger was off at its trim).
    pub ledger: Option<String>,
    /// 201 R1-2: when the generation started (the cold rule after a
    /// restart); `None` on write = now.
    pub created_at: Option<DateTime<Utc>>,
}

/// One `endless_units` row (the unit without its text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitRow {
    /// Unit index (0-based, never renumbered).
    pub i: u64,
    /// The `messages.seq` of the row.
    pub seq: i64,
    /// Part index within the row.
    pub part: u16,
    /// Unit kind.
    pub kind: Kind,
    /// UTF-8 bytes of `kind: text`.
    pub size: u32,
    /// Rendered-turn counter when the unit committed (D6 frozen-context key).
    pub turn: u32,
}

/// An endless session at engine start (`resume_all`).
#[derive(Clone, Debug, FromRow)]
pub struct EndlessSessionRow {
    /// Session id as text.
    pub id: String,
    /// `sessions.model`.
    pub model: String,
    /// `sessions.effort`.
    pub effort: Option<String>,
    /// `sessions.desk` (the agent name for a desk).
    pub desk: Option<String>,
}

/// A `messages` row as the unit deriver needs it.
pub struct EndlessMessage {
    /// The `messages.seq` of the row.
    pub seq: i64,
    /// The decoded `ChatMessage`.
    pub message: ChatMessage,
    /// The whole row is excluded (07 §0): no units.
    pub excluded: bool,
    /// `messages.at`, when recorded.
    pub at: Option<DateTime<Utc>>,
    /// R3-9: the row carries typed vision-note metadata (`messages.vision`,
    /// 52 §6) — the only mark of a real `<vision_observation>` note.
    pub vision: bool,
}

/// Delete every endless row of `sid` (session deletion).
pub(crate) async fn delete_endless_in(
    conn: &mut SqliteConnection,
    sid: &str,
) -> anyhow::Result<()> {
    for sql in [
        "DELETE FROM endless_calls WHERE session_id = ?",
        "DELETE FROM endless_nodes WHERE session_id = ?",
        "DELETE FROM endless_units WHERE session_id = ?",
        // 201 R1-1: the frozen views and the state ledger hold the
        // conversation's substance; they go with the session.
        "DELETE FROM endless_generations WHERE session_id = ?",
        "DELETE FROM endless_ledger WHERE session_id = ?",
        // 238 D3: node-local desk-level ledger rows owned by this session.
        "DELETE FROM desk_ledger_items WHERE desk_id = ?",
        "DELETE FROM desk_ledger_meta WHERE desk_id = ?",
    ] {
        sqlx::query(sql).bind(sid).execute(&mut *conn).await?;
    }
    Ok(())
}

/// Copy endless state tables (`endless_units`, `endless_nodes`,
/// `endless_generations`, `endless_ledger`) from `old` to `new` inside
/// [`Store::fork`]'s write transaction, keeping only rows whose covered range
/// lies within `eff_end` (exclusive message `seq` bound).
///
/// When `stripped_seq` is `Some(s)`, the message at `s` had tool calls removed
/// in the fork, so cached units/nodes/generations covering `s` are omitted and
/// re-derived cleanly from the stripped message on attach.
pub(crate) async fn fork_endless_in(
    tx: &mut SqliteConnection,
    old: &str,
    new: &str,
    eff_end: i64,
    stripped_seq: Option<i64>,
    copy_ledger: bool,
) -> anyhow::Result<()> {
    let mode_str: String = sqlx::query_scalar("SELECT memory FROM sessions WHERE id = ?")
        .bind(old)
        .fetch_one(&mut *tx)
        .await?;
    let mode: MemoryMode = mode_str.parse().unwrap_or_default();
    if !matches!(mode, MemoryMode::Endless | MemoryMode::Log) {
        return Ok(());
    }

    let unit_end = stripped_seq.map_or(eff_end, |s| s.min(eff_end));

    // Only keep units strictly before `unit_end` (and before the first excluded
    // unit index so the copied prefix stays contiguous from 0).
    let first_excluded_i: Option<i64> =
        sqlx::query_scalar("SELECT MIN(i) FROM endless_units WHERE session_id = ?1 AND seq >= ?2")
            .bind(old)
            .bind(unit_end)
            .fetch_one(&mut *tx)
            .await?;

    if let Some(limit_i) = first_excluded_i {
        sqlx::query(
            "INSERT INTO endless_units (session_id, i, seq, part, kind, size, turn) \
             SELECT ?1, i, seq, part, kind, size, turn FROM endless_units \
             WHERE session_id = ?2 AND seq < ?3 AND i < ?4",
        )
        .bind(new)
        .bind(old)
        .bind(unit_end)
        .bind(limit_i)
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO endless_units (session_id, i, seq, part, kind, size, turn) \
             SELECT ?1, i, seq, part, kind, size, turn FROM endless_units \
             WHERE session_id = ?2 AND seq < ?3",
        )
        .bind(new)
        .bind(old)
        .bind(unit_end)
        .execute(&mut *tx)
        .await?;
    }

    // Exclusive upper bound on kept unit indices: [0, t_kept).
    let t_kept: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(i) + 1, 0) FROM endless_units WHERE session_id = ?1",
    )
    .bind(new)
    .fetch_one(&mut *tx)
    .await?;

    // Copy summary tree nodes whose full span [i * 2^l, (i + 1) * 2^l) lies
    // within [0, t_kept): `(i + 1) * 2^l <= t_kept` iff `i < (t_kept >> l)`
    // for 0 <= l < 63, i >= 0, t_kept >= 0. The `endless_nodes_ai` trigger
    // mirrors level-0 rows into `endless_lines_fts`.
    if t_kept > 0 {
        sqlx::query(
            "INSERT INTO endless_nodes \
             (session_id, l, i, text, size, free, model, tries, created_at, mechanical, quality) \
             SELECT ?1, l, i, text, size, free, model, tries, created_at, mechanical, quality \
             FROM endless_nodes \
             WHERE session_id = ?2 AND l >= 0 AND l < 63 AND i >= 0 AND i < (?3 >> l)",
        )
        .bind(new)
        .bind(old)
        .bind(t_kept)
        .execute(&mut *tx)
        .await?;
    }

    // Latest generation whose summarized range [0, t_cut) / seq < first_seq
    // fits within the fork's copied messages and units; drop otherwise so the
    // fork rebuilds cleanly instead of holding a dangling view.
    let max_msg_seq: Option<i64> =
        sqlx::query_scalar("SELECT MAX(seq) FROM messages WHERE session_id = ?1")
            .bind(new)
            .fetch_one(&mut *tx)
            .await?;
    let msg_end = max_msg_seq.map_or(0, |s| s.saturating_add(1));
    let gen_seq_bound = unit_end.min(msg_end);

    sqlx::query(
        "INSERT INTO endless_generations (session_id, n, t_cut, first_seq, blocks, created_at, ledger) \
         SELECT ?1, n, t_cut, first_seq, blocks, created_at, ledger \
         FROM endless_generations \
         WHERE session_id = ?2 \
           AND first_seq >= 0 AND first_seq <= ?3 \
           AND t_cut >= 0 AND t_cut <= ?4 \
         ORDER BY n DESC LIMIT 1",
    )
    .bind(new)
    .bind(old)
    .bind(gen_seq_bound)
    .bind(t_kept)
    .execute(&mut *tx)
    .await?;

    // Copy the state ledger when requested (`Store::fork` copies; `Store::fork_stream`
    // omits because streams share the desk-level ledger, 238 D2/D3). On a mid-history
    // cut that dropped units >= t_kept, clamp `scanned` and drop unit-keyed
    // suggestions/entries past `t_kept` so the fork does not skip scanning new units
    // or hold dangling references.
    if copy_ledger {
        let ledger_row: Option<(String, String)> =
            sqlx::query_as("SELECT body, updated_at FROM endless_ledger WHERE session_id = ?1")
                .bind(old)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some((body, updated_at)) = ledger_row {
            let body = if first_excluded_i.is_some() {
                let limit = u64::try_from(t_kept).unwrap_or(0);
                match serde_json::from_str::<crate::endless::ledger::Ledger>(&body) {
                    Ok(mut l)
                        if l.scanned > limit
                            || l.suggested.iter().any(|s| s.unit >= limit)
                            || l.entries.iter().any(|e| e.unit.is_some_and(|u| u >= limit)) =>
                    {
                        l.scanned = l.scanned.min(limit);
                        l.suggested.retain(|s| s.unit < limit);
                        l.entries.retain(|e| e.unit.is_none_or(|u| u < limit));
                        l.to_json()
                    }
                    _ => body,
                }
            } else {
                body
            };
            sqlx::query(
                "INSERT INTO endless_ledger (session_id, body, updated_at) VALUES (?1, ?2, ?3)",
            )
            .bind(new)
            .bind(body)
            .bind(updated_at)
            .execute(&mut *tx)
            .await?;
        }
    }

    Ok(())
}

/// A user query as an FTS5 MATCH expression: every word quoted, so `-`, `:`
/// and the like are literal; empty → `None`.
pub fn fts_query(q: &str) -> Option<String> {
    let words: Vec<String> = q
        .split_whitespace()
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

impl Store {
    /// `sessions.memory` (D1); `epochs` for an unknown session.
    pub async fn session_memory(&self, id: SessionId) -> anyhow::Result<MemoryMode> {
        let s: Option<String> = sqlx::query_scalar("SELECT memory FROM sessions WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.read)
            .await?;
        Ok(s.and_then(|s| s.parse().ok()).unwrap_or_default())
    }

    /// The session's endless columns; defaults for an unknown session.
    pub async fn endless_meta(&self, id: SessionId) -> anyhow::Result<EndlessMeta> {
        #[derive(sqlx::FromRow)]
        struct EndlessMetaRow {
            memory: String,
            endless_filter: String,
            endless_base: i64,
            endless_view_bytes: Option<i64>,
            endless_paused: Option<String>,
            endless_spend_override: Option<String>,
            endless_model: Option<String>,
            endless_agent_model: Option<String>,
            endless_effort: Option<String>,
            endless_agent_effort: Option<String>,
            endless_tail_mode: Option<String>,
            endless_tail_low: Option<f64>,
            endless_tail_high: Option<f64>,
            desk: Option<String>,
            kind: String,
            stream_of: Option<String>,
        }
        let row: Option<EndlessMetaRow> = sqlx::query_as(
            "SELECT memory, endless_filter, endless_base, endless_view_bytes, endless_paused, \
             endless_spend_override, endless_model, endless_agent_model, endless_effort, \
             endless_agent_effort, endless_tail_mode, endless_tail_low, endless_tail_high, \
             desk, kind, stream_of \
             FROM sessions WHERE id = ?",
        )
        .bind(id.to_string())
        .fetch_optional(&self.read)
        .await?;
        Ok(row
            .map(|r| {
                let stream_of = r
                    .stream_of
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .and_then(|s| s.parse().ok());
                let is_desk_or_stream = r.desk.as_deref().is_some_and(|d| !d.is_empty())
                    || r.kind == "stream"
                    || stream_of.is_some();
                EndlessMeta {
                    mode: r.memory.parse().unwrap_or_default(),
                    filter: r.endless_filter.parse().unwrap_or_default(),
                    base: u64::try_from(r.endless_base).unwrap_or(0),
                    view_bytes: r.endless_view_bytes.and_then(|v| u32::try_from(v).ok()),
                    paused_by: r.endless_paused.filter(|p| !p.is_empty()),
                    spend_override: r.endless_spend_override,
                    model_override: r.endless_model.filter(|m| !m.is_empty()),
                    agent_model: r.endless_agent_model.filter(|m| !m.is_empty()),
                    effort_override: r.endless_effort.filter(|e| !e.is_empty()),
                    agent_effort: r.endless_agent_effort.filter(|e| !e.is_empty()),
                    tail: match (
                        r.endless_tail_mode.and_then(|m| m.parse().ok()),
                        r.endless_tail_low,
                        r.endless_tail_high,
                    ) {
                        (Some(mode), Some(low), Some(high)) => {
                            Some(TailOverride { mode, low, high })
                        }
                        _ => None,
                    },
                    is_desk_or_stream,
                    stream_of,
                }
            })
            .unwrap_or_default())
    }

    /// 137G `endless_pause`: who paused (`user` | `spend`), `None` = running;
    /// `spend_override` = the UTC day the user resumed past the day cap.
    pub async fn set_endless_paused(
        &self,
        id: SessionId,
        paused_by: Option<&str>,
        spend_override: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "UPDATE sessions SET endless_paused = ?, \
             endless_spend_override = COALESCE(?, endless_spend_override) WHERE id = ?",
        )
        .bind(paused_by)
        .bind(spend_override)
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    /// 137G: this chat's compactor model (`None` clears) or, with `agent`,
    /// the desk agent's `memory_model` — with its effort (194), one write.
    pub async fn set_endless_model(
        &self,
        id: SessionId,
        model: Option<&str>,
        effort: Option<&str>,
        agent: bool,
    ) -> anyhow::Result<()> {
        let sql = if agent {
            "UPDATE sessions SET endless_agent_model = ?, endless_agent_effort = ? WHERE id = ?"
        } else {
            "UPDATE sessions SET endless_model = ?, endless_effort = ? WHERE id = ?"
        };
        let mut tx = self.begin_write().await?;
        sqlx::query(sql)
            .bind(model)
            .bind(effort)
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// 194: this chat's compactor effort (`None` clears) or, with `agent`,
    /// the desk agent's `memory_effort`.
    pub async fn set_endless_effort(
        &self,
        id: SessionId,
        effort: Option<&str>,
        agent: bool,
    ) -> anyhow::Result<()> {
        let sql = if agent {
            "UPDATE sessions SET endless_agent_effort = ? WHERE id = ?"
        } else {
            "UPDATE sessions SET endless_effort = ? WHERE id = ?"
        };
        let mut tx = self.begin_write().await?;
        sqlx::query(sql)
            .bind(effort)
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// 137G G11: USD this session's compactor calls (`model_calls.kind =
    /// 'endless'`) cost at or after `since` (RFC 3339): the returned cost
    /// else the estimate, USD rows only.
    pub async fn endless_spend_since(&self, id: SessionId, since: &str) -> anyhow::Result<f64> {
        let nanos: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(CASE \
                WHEN returned_nanos IS NOT NULL THEN IIF(returned_currency = 'USD', returned_nanos, 0) \
                WHEN estimated_currency = 'USD' THEN estimated_nanos ELSE 0 END), 0) \
             FROM model_calls WHERE owner_id = ? AND kind = ? AND created_at >= ?",
        )
        .bind(id.to_string())
        .bind(crate::cost::CallKind::Endless.as_str())
        .bind(since)
        .fetch_one(&self.read)
        .await?;
        Ok(nanos as f64 / 1e9)
    }

    /// 249 §6.2: USD and call count for `model_calls.kind = 'invoke'` owned by
    /// `id` at or after `since` (RFC 3339 UTC). Counts returned cost when
    /// present, otherwise estimated cost (USD rows only).
    pub async fn invoke_spend_since(
        &self,
        id: SessionId,
        since: &str,
    ) -> anyhow::Result<(f64, u64)> {
        let row: (i64, i64) = sqlx::query_as(
            "SELECT COALESCE(SUM(CASE \
                WHEN returned_nanos IS NOT NULL THEN IIF(returned_currency = 'USD', returned_nanos, 0) \
                WHEN estimated_currency = 'USD' THEN estimated_nanos ELSE 0 END), 0), \
                COUNT(*) \
             FROM model_calls WHERE owner_id = ? AND kind = ? AND created_at >= ?",
        )
        .bind(id.to_string())
        .bind(crate::cost::CallKind::Invoke.as_str())
        .bind(since)
        .fetch_one(&self.read)
        .await?;
        Ok((row.0 as f64 / 1e9, u64::try_from(row.1).unwrap_or(0)))
    }

    /// 249 §8.2: ensure a root `cost_owners` row exists for a Deck `SessionId`
    /// without creating a `sessions` transcript row, so `model_calls` rows for
    /// deck `invoke` calls reserve and settle cleanly.
    pub async fn ensure_deck_cost_owner(&self, id: SessionId) -> anyhow::Result<()> {
        let sid = id.to_string();
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT OR IGNORE INTO cost_owners \
             (id, root_id, parent_id, deleted_at, history_coverage, revision, hlc) \
             VALUES (?1, ?1, NULL, NULL, 'native', 0, '0000000000000000-0000-standin')",
        )
        .bind(&sid)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Fix the filter and base at switch-on (R1-D4, R1-D6).
    pub async fn set_endless_meta(
        &self,
        id: SessionId,
        filter: UnitFilter,
        base: u64,
    ) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("UPDATE sessions SET endless_filter = ?, endless_base = ? WHERE id = ?")
            .bind(filter.as_str())
            .bind(i64::try_from(base).unwrap_or(i64::MAX))
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// R1b: the per-session view budget; `None` clears it.
    pub async fn set_endless_view_bytes(
        &self,
        id: SessionId,
        bytes: Option<u32>,
    ) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("UPDATE sessions SET endless_view_bytes = ? WHERE id = ?")
            .bind(bytes.map(i64::from))
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// 201 §4.2: the per-session tail override (mode and both marks); `None` clears it.
    pub async fn set_endless_tail(
        &self,
        id: SessionId,
        tail: Option<TailOverride>,
    ) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "UPDATE sessions SET endless_tail_mode = ?, endless_tail_low = ?, \
             endless_tail_high = ? WHERE id = ?",
        )
        .bind(tail.map(|t| t.mode.as_str()))
        .bind(tail.map(|t| t.low))
        .bind(tail.map(|t| t.high))
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    /// 201 §4.3 (P2): the session's newest generation row, if any.
    pub async fn endless_generation(&self, id: SessionId) -> anyhow::Result<Option<GenerationRow>> {
        let mut conn = self.read.acquire().await?;
        let row: Option<(i64, i64, i64, String, Option<String>, String)> = sqlx::query_as(
            "SELECT n, t_cut, first_seq, blocks, ledger, created_at FROM endless_generations \
             WHERE session_id = ? ORDER BY n DESC LIMIT 1",
        )
        .bind(id.to_string())
        .fetch_optional(&mut *conn)
        .await?;
        let Some((n, t_cut, first_seq, blocks, ledger, created_at)) = row else {
            return Ok(None);
        };
        let blocks: Vec<(String, bool)> = serde_json::from_str(&blocks)?;
        Ok(Some(GenerationRow {
            n: n as u32,
            t_cut: t_cut as u64,
            first_seq,
            blocks,
            ledger,
            created_at: DateTime::parse_from_rfc3339(&created_at)
                .ok()
                .map(|t| t.with_timezone(&Utc)),
        }))
    }

    /// 201 §9 (P6a): the session's ledger body (JSON), `None` before one.
    pub async fn endless_ledger(&self, id: SessionId) -> anyhow::Result<Option<String>> {
        let mut conn = self.read.acquire().await?;
        Ok(
            sqlx::query_scalar("SELECT body FROM endless_ledger WHERE session_id = ?")
                .bind(id.to_string())
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    /// 201 §9 (P6a): store (or replace) the session's ledger body.
    pub async fn endless_ledger_put(&self, id: SessionId, body: &str) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT OR REPLACE INTO endless_ledger (session_id, body, updated_at) VALUES (?, ?, ?)",
        )
        .bind(id.to_string())
        .bind(body)
        .bind(Utc::now().to_rfc3339())
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    /// 201 §4.3 (P2): store (or replace) one generation's frozen view.
    pub async fn endless_generation_put(
        &self,
        id: SessionId,
        g: &GenerationRow,
    ) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT OR REPLACE INTO endless_generations \
             (session_id, n, t_cut, first_seq, blocks, created_at, ledger) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id.to_string())
        .bind(i64::from(g.n))
        .bind(g.t_cut as i64)
        .bind(g.first_seq)
        .bind(serde_json::to_string(&g.blocks)?)
        .bind(g.created_at.unwrap_or_else(Utc::now).to_rfc3339())
        .bind(g.ledger.as_deref())
        .execute(&mut *tx)
        .await?;
        // 201 R1-8: only the newest generation is ever read; older frozen
        // views (up to 256 KB each) go in the same transaction.
        sqlx::query("DELETE FROM endless_generations WHERE session_id = ? AND n < ?")
            .bind(id.to_string())
            .bind(i64::from(g.n))
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// 201 (P2): forget the session's generations (`/endless on` starts at 1 again).
    pub async fn endless_generations_clear(&self, id: SessionId) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM endless_generations WHERE session_id = ?")
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// Set `sessions.memory` (8.6, create_session).
    pub async fn set_session_memory(&self, id: SessionId, mode: MemoryMode) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("UPDATE sessions SET memory = ? WHERE id = ?")
            .bind(mode.as_str())
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// Every `memory = 'endless'` session this engine owns.
    pub async fn endless_sessions(&self) -> anyhow::Result<Vec<EndlessSessionRow>> {
        Ok(sqlx::query_as(
            "SELECT id, model, effort, desk FROM sessions \
             WHERE memory = 'endless' AND (owner = ? OR owner = '') ORDER BY updated_at DESC",
        )
        .bind(&*self.me)
        .fetch_all(&self.read)
        .await?)
    }

    /// The unit cache, by `i`.
    pub async fn endless_units(&self, id: SessionId) -> anyhow::Result<Vec<UnitRow>> {
        let rows: Vec<(i64, i64, i64, String, i64, i64)> = sqlx::query_as(
            "SELECT i, seq, part, kind, size, turn FROM endless_units WHERE session_id = ? ORDER BY i",
        )
        .bind(id.to_string())
        .fetch_all(&self.read)
        .await?;
        rows.into_iter()
            .map(|(i, seq, part, kind, size, turn)| {
                Ok(UnitRow {
                    i: i as u64,
                    seq,
                    part: part as u16,
                    kind: kind.parse().map_err(anyhow::Error::msg)?,
                    size: size as u32,
                    turn: turn as u32,
                })
            })
            .collect()
    }

    /// Drop the unit cache (a first switch-on with a different filter re-derives it).
    pub async fn endless_units_clear(&self, id: SessionId) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM endless_units WHERE session_id = ?")
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// Append unit rows (idempotent on `i`).
    pub async fn endless_units_put(&self, id: SessionId, rows: &[UnitRow]) -> anyhow::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let sid = id.to_string();
        let mut tx = self.begin_write().await?;
        for r in rows {
            sqlx::query(
                "INSERT OR REPLACE INTO endless_units (session_id, i, seq, part, kind, size, turn) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&sid)
            .bind(r.i as i64)
            .bind(r.seq)
            .bind(i64::from(r.part))
            .bind(r.kind.as_str())
            .bind(i64::from(r.size))
            .bind(i64::from(r.turn))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }

    /// Every built node of the session. 201 P1: `quality` is the truth for
    /// the node's flags ([`Node::set_quality`]).
    pub async fn endless_nodes(&self, id: SessionId) -> anyhow::Result<Vec<Node>> {
        type Row = (
            i64,
            i64,
            String,
            i64,
            bool,
            Option<String>,
            i64,
            bool,
            String,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT l, i, text, size, free, model, tries, mechanical, quality FROM endless_nodes \
             WHERE session_id = ? ORDER BY l, i",
        )
        .bind(id.to_string())
        .fetch_all(&self.read)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(l, i, text, size, free, model, tries, mechanical, quality)| {
                    let mut node = Node {
                        l: l as u8,
                        i: i as u64,
                        text,
                        size: size as u32,
                        free,
                        model,
                        tries: tries as i32,
                        mechanical,
                    };
                    node.set_quality(crate::endless::tree::Quality::parse(&quality));
                    node
                },
            )
            .collect())
    }

    /// Store one built node (the FTS triggers mirror level 0).
    pub async fn endless_node_put(&self, id: SessionId, node: &Node) -> anyhow::Result<()> {
        self.endless_nodes_put(id, std::slice::from_ref(node)).await
    }

    /// Store built nodes in one transaction. An upsert, not `INSERT OR
    /// REPLACE`: REPLACE's implicit delete skips the delete trigger and would
    /// leave the old line in the FTS index.
    pub async fn endless_nodes_put(&self, id: SessionId, nodes: &[Node]) -> anyhow::Result<()> {
        self.nodes_put(id, nodes, true).await
    }

    /// 137G R1-8: store nodes only where none is built yet (`endless_fold`'s
    /// excerpts never overwrite a model line that landed meanwhile).
    pub async fn endless_nodes_put_new(&self, id: SessionId, nodes: &[Node]) -> anyhow::Result<()> {
        self.nodes_put(id, nodes, false).await
    }

    async fn nodes_put(&self, id: SessionId, nodes: &[Node], replace: bool) -> anyhow::Result<()> {
        let sid = id.to_string();
        let now = Utc::now().to_rfc3339();
        let sql = if replace {
            "INSERT INTO endless_nodes (session_id, l, i, text, size, free, model, tries, mechanical, quality, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT(session_id, l, i) DO UPDATE SET text = excluded.text, size = excluded.size, \
             free = excluded.free, model = excluded.model, tries = excluded.tries, \
             mechanical = excluded.mechanical, quality = excluded.quality, created_at = excluded.created_at"
        } else {
            "INSERT INTO endless_nodes (session_id, l, i, text, size, free, model, tries, mechanical, quality, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(session_id, l, i) DO NOTHING"
        };
        let mut tx = self.begin_write().await?;
        for node in nodes {
            sqlx::query(sql)
                .bind(&sid)
                .bind(i64::from(node.l))
                .bind(node.i as i64)
                .bind(&node.text)
                .bind(i64::from(node.size))
                .bind(node.free)
                .bind(&node.model)
                .bind(i64::from(node.tries))
                .bind(node.mechanical)
                .bind(node.quality().as_str())
                .bind(&now)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    }

    /// Record the attempts of one node build (`l`, `i`), or of one batch:
    /// a row with a `line` lands on `units[line]` (G6). `try` is the row's
    /// 0-based attempt ordinal on its node across the session's ledger, so
    /// a node retried in later jobs, a map-reduce's chunk calls and a batch
    /// line each count on.
    pub async fn endless_calls_put(
        &self,
        id: SessionId,
        l: u8,
        i: u64,
        units: &[u64],
        calls: &[CallRow],
    ) -> anyhow::Result<()> {
        if calls.is_empty() {
            return Ok(());
        }
        let sid = id.to_string();
        let now = Utc::now().to_rfc3339();
        let mut next: HashMap<u64, i64> = HashMap::new();
        let mut tx = self.begin_write().await?;
        for c in calls {
            let at = c
                .line
                .and_then(|k| units.get(k as usize).copied())
                .unwrap_or(i);
            let try_no = match next.get_mut(&at) {
                Some(n) => n,
                None => {
                    let first: i64 = sqlx::query_scalar(
                        "SELECT COALESCE(MAX(try) + 1, 0) FROM endless_calls \
                         WHERE session_id = ? AND l = ? AND i = ?",
                    )
                    .bind(&sid)
                    .bind(i64::from(l))
                    .bind(at as i64)
                    .fetch_one(&mut *tx)
                    .await?;
                    next.entry(at).or_insert(first)
                }
            };
            let t = *try_no;
            *try_no += 1;
            sqlx::query(
                "INSERT INTO endless_calls (call_id, session_id, l, i, try, bytes, guard, usage_json, \
                 usd_estimate, latency_ms, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(uuid::Uuid::now_v7().to_string())
            .bind(&sid)
            .bind(i64::from(l))
            .bind(at as i64)
            .bind(t)
            .bind(c.bytes.map(i64::from))
            .bind(c.guard)
            .bind(c.usage.as_ref().and_then(|u| serde_json::to_string(u).ok()))
            .bind(c.usd_estimate)
            .bind(c.latency_ms as i64)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }

    /// Per-session compactor totals (§6). `calls` counts model calls: a
    /// batch's further line rows (`bytes` NULL, [`CallRow::bytes`]) share
    /// line 0's call; every row's guard is a trip.
    pub async fn endless_stats(&self, id: SessionId) -> anyhow::Result<EndlessStats> {
        let sid = id.to_string();
        let (calls, usd): (i64, Option<f64>) = sqlx::query_as(
            "SELECT COUNT(bytes), SUM(usd_estimate) FROM endless_calls WHERE session_id = ?",
        )
        .bind(&sid)
        .fetch_one(&self.read)
        .await?;
        let trips: Vec<(Option<String>, i64)> = sqlx::query_as(
            "SELECT guard, COUNT(*) FROM endless_calls WHERE session_id = ? AND guard IS NOT NULL GROUP BY guard",
        )
        .bind(&sid)
        .fetch_all(&self.read)
        .await?;
        let mut guard_trips = GuardTrips::default();
        for (g, n) in trips {
            let n = n as u32;
            match g.as_deref() {
                Some("copy") => guard_trips.copy = n,
                Some("grounding") => guard_trips.grounding = n,
                Some("status") => guard_trips.status = n,
                Some("format") => guard_trips.format = n,
                Some("empty") => guard_trips.empty = n,
                Some("size") => guard_trips.size = n,
                _ => {}
            }
        }
        let usages: Vec<String> = sqlx::query_scalar(
            "SELECT usage_json FROM endless_calls WHERE session_id = ? AND usage_json IS NOT NULL",
        )
        .bind(&sid)
        .fetch_all(&self.read)
        .await?;
        let mut stats = EndlessStats {
            calls: calls as u32,
            guard_trips,
            usd_estimate: usd.unwrap_or(0.0),
            ..Default::default()
        };
        for u in usages {
            let Ok(u) = serde_json::from_str::<genai::chat::Usage>(&u) else {
                continue;
            };
            let n = |v: Option<i32>| v.map_or(0, |v| u64::try_from(v).unwrap_or(0));
            let d = u.prompt_tokens_details.as_ref();
            stats.input_tokens += n(u.prompt_tokens);
            stats.output_tokens += n(u.completion_tokens);
            stats.cache_read_tokens += n(d.and_then(|d| d.cached_tokens));
            stats.cache_write_tokens += n(d.and_then(|d| d.cache_creation_tokens));
        }
        Ok(stats)
    }

    /// FTS5 over the level-0 lines: `(i, text)` best rank first.
    pub async fn endless_recall(
        &self,
        id: SessionId,
        query: &str,
        limit: u32,
    ) -> anyhow::Result<Vec<(u64, String)>> {
        let Some(q) = fts_query(query) else {
            return Ok(Vec::new());
        };
        self.endless_fts(id, &q, limit).await
    }

    /// 201 §10 (P6b): [`Store::endless_recall`] matching ANY of `words`
    /// (the prefetch over a new input's rare words), best rank first.
    pub async fn endless_recall_any(
        &self,
        id: SessionId,
        words: &[String],
        limit: u32,
    ) -> anyhow::Result<Vec<(u64, String)>> {
        let q: Vec<String> = words
            .iter()
            .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
            .collect();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        self.endless_fts(id, &q.join(" OR "), limit).await
    }

    async fn endless_fts(
        &self,
        id: SessionId,
        q: &str,
        limit: u32,
    ) -> anyhow::Result<Vec<(u64, String)>> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT i, text FROM endless_lines_fts WHERE session_id = ? AND endless_lines_fts MATCH ? \
             ORDER BY rank, i DESC LIMIT ?",
        )
        .bind(id.to_string())
        .bind(q)
        .bind(i64::from(limit))
        .fetch_all(&self.read)
        .await?;
        Ok(rows.into_iter().map(|(i, t)| (i as u64, t)).collect())
    }

    /// Raw fallback (§9): unit indexes whose message row contains `needle`
    /// (case-insensitive LIKE on `messages.body`), newest first.
    pub async fn endless_units_like(
        &self,
        id: SessionId,
        needle: &str,
        limit: u32,
    ) -> anyhow::Result<Vec<u64>> {
        let pat = format!(
            "%{}%",
            needle
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let rows: Vec<i64> = sqlx::query_scalar(
            "SELECT u.i FROM endless_units u JOIN messages m ON m.session_id = u.session_id AND m.seq = u.seq \
             WHERE u.session_id = ? AND m.body LIKE ? ESCAPE '\\' ORDER BY u.i DESC LIMIT ?",
        )
        .bind(id.to_string())
        .bind(pat)
        .bind(i64::from(limit))
        .fetch_all(&self.read)
        .await?;
        Ok(rows.into_iter().map(|i| i as u64).collect())
    }

    /// 201 §8 (P4): the one `messages` row `seq` (an artefact unit's binary).
    pub async fn endless_message(
        &self,
        id: SessionId,
        seq: i64,
    ) -> anyhow::Result<Option<ChatMessage>> {
        let body: Option<String> =
            sqlx::query_scalar("SELECT body FROM messages WHERE session_id = ?1 AND seq = ?2")
                .bind(id.to_string())
                .bind(seq)
                .fetch_optional(&self.read)
                .await?;
        Ok(match body {
            Some(b) => Some(serde_json::from_str(&b)?),
            None => None,
        })
    }

    /// `messages` rows from `seq` on (cut_at respected), for unit derivation.
    pub async fn endless_messages_from(
        &self,
        id: SessionId,
        seq: i64,
    ) -> anyhow::Result<Vec<EndlessMessage>> {
        type Row = (i64, String, Option<String>, Option<String>, bool);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT seq, body, excluded, at, vision IS NOT NULL FROM messages WHERE session_id = ?1 AND seq >= ?2 \
             AND seq < COALESCE((SELECT cut_at FROM sessions WHERE id = ?1), 9223372036854775807) \
             ORDER BY seq",
        )
        .bind(id.to_string())
        .bind(seq)
        .fetch_all(&self.read)
        .await?;
        rows.into_iter()
            .map(|(seq, body, excluded, at, vision)| {
                Ok(EndlessMessage {
                    seq,
                    message: serde_json::from_str(&body)?,
                    excluded: Mask::decode(excluded.as_deref())?.whole,
                    at: at
                        .as_deref()
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .map(|d| d.with_timezone(&Utc)),
                    vision,
                })
            })
            .collect()
    }

    /// 235: timestamps (`messages.at`, RFC 3339 → UTC) for rows of `id` in `[from_seq, to_seq]`.
    pub async fn message_times_range(
        &self,
        id: SessionId,
        from_seq: i64,
        to_seq: i64,
    ) -> anyhow::Result<HashMap<i64, DateTime<Utc>>> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT seq, at FROM messages WHERE session_id = ?1 AND seq >= ?2 AND seq <= ?3 AND at IS NOT NULL",
        )
        .bind(id.to_string())
        .bind(from_seq)
        .bind(to_seq)
        .fetch_all(&self.read)
        .await?;
        let mut out = HashMap::with_capacity(rows.len());
        for (seq, at) in rows {
            if let Ok(dt) = DateTime::parse_from_rfc3339(&at) {
                out.insert(seq, dt.with_timezone(&Utc));
            }
        }
        Ok(out)
    }

    /// 235 §7: if `id` belongs to a desk with `isolated_memory: true`, return all
    /// session ids sharing that isolated memory lineage (roots + recursive descendants,
    /// always including `id`); otherwise `Ok(None)` (unrestricted). Fails closed (`Err`)
    /// if `memory_identity` fails.
    pub async fn isolated_memory_sessions(
        &self,
        id: SessionId,
    ) -> anyhow::Result<Option<Vec<SessionId>>> {
        let (identity, _desk) = self.memory_identity(id).await?;
        let Some((name, isolated, owner)) = identity else {
            return Ok(None);
        };
        if !isolated {
            return Ok(None);
        }
        let exact = serde_json::to_string(&(name, true, owner))?;
        let ids: Vec<String> = sqlx::query_scalar(
            "WITH RECURSIVE group_sessions(id) AS ( \
                SELECT id FROM sessions WHERE knowledge_identity = ? \
                UNION \
                SELECT s.id FROM sessions s JOIN group_sessions g ON s.parent = g.id \
             ) SELECT id FROM group_sessions",
        )
        .bind(exact)
        .fetch_all(&self.read)
        .await?;
        let mut out: Vec<SessionId> = ids.into_iter().filter_map(|s| s.parse().ok()).collect();
        if !out.contains(&id) {
            out.push(id);
        }
        Ok(Some(out))
    }

    /// 201 R1-3b: the seqs of `messages` rows removed whole from the context
    /// (the pump replaces their units' lines).
    pub async fn endless_excluded_seqs(&self, id: SessionId) -> anyhow::Result<Vec<i64>> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT seq, excluded FROM messages WHERE session_id = ? AND excluded IS NOT NULL",
        )
        .bind(id.to_string())
        .fetch_all(&self.read)
        .await?;
        let mut out = Vec::new();
        for (seq, mask) in rows {
            if Mask::decode(Some(&mask))?.whole {
                out.push(seq);
            }
        }
        Ok(out)
    }

    /// Rebuild the FTS mirror when it drifted from level 0 (a replica applied
    /// changesets without triggers).
    pub async fn endless_fts_sync(&self) -> anyhow::Result<()> {
        let (fts, l0): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM endless_lines_fts), (SELECT COUNT(*) FROM endless_nodes WHERE l = 0)",
        )
        .fetch_one(&self.read)
        .await?;
        if fts == l0 {
            return Ok(());
        }
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM endless_lines_fts")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO endless_lines_fts (text, session_id, i) SELECT text, session_id, i FROM endless_nodes WHERE l = 0",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    /// 238 D3: load the desk-level ledger for `desk_id` (falling back read-only to legacy `endless_ledger`).
    pub async fn ledger_load(
        &self,
        desk_id: SessionId,
    ) -> anyhow::Result<crate::endless::ledger::Ledger> {
        use crate::endless::ledger::{Artefact, Entry, Ledger, Section, State, Suggestion};

        let desk = desk_id.to_string();
        let meta: Option<(i64, String, String, i64)> = sqlx::query_as(
            "SELECT next_id, artefacts_json, suggested_json, scanned \
             FROM desk_ledger_meta WHERE desk_id = ?1",
        )
        .bind(&desk)
        .fetch_optional(&self.read)
        .await?;

        let Some((next_id, artefacts_json, suggested_json, scanned)) = meta else {
            let legacy: Option<String> =
                sqlx::query_scalar("SELECT body FROM endless_ledger WHERE session_id = ?1")
                    .bind(&desk)
                    .fetch_optional(&self.read)
                    .await?;
            return Ok(legacy.map(|b| Ledger::from_json(&b)).unwrap_or_default());
        };

        type ItemRow = (
            String,
            String,
            String,
            String,
            Option<i64>,
            i64,
            Option<i64>,
            i64,
            Option<String>,
            i64,
        );
        let rows: Vec<ItemRow> = sqlx::query_as(
            "SELECT item_id, section, text, state, unit, created, closed, todo, stream, pinned \
             FROM desk_ledger_items WHERE desk_id = ?1 \
             ORDER BY CAST(SUBSTR(item_id, 2) AS INTEGER) ASC, item_id ASC",
        )
        .bind(&desk)
        .fetch_all(&self.read)
        .await?;

        let entries = rows
            .into_iter()
            .map(
                |(id, section, text, state, unit, created, closed, todo, stream, pinned)| Entry {
                    id,
                    section: Section::from_db_str(&section),
                    text,
                    state: State::from_db_str(&state),
                    unit: unit.and_then(|u| u64::try_from(u).ok()),
                    created: u32::try_from(created).unwrap_or(0),
                    closed: closed.and_then(|c| u32::try_from(c).ok()),
                    todo: todo != 0,
                    stream,
                    pinned: pinned != 0,
                },
            )
            .collect();

        let artefacts: Vec<Artefact> = serde_json::from_str(&artefacts_json).unwrap_or_default();
        let suggested: Vec<Suggestion> = serde_json::from_str(&suggested_json).unwrap_or_default();

        let mut ledger = Ledger {
            next: u32::try_from(next_id).unwrap_or(0),
            entries,
            suggested,
            artefacts,
            notes: Vec::new(),
            scanned: u64::try_from(scanned).unwrap_or(0),
        };
        // Junk suggestions mined from harness blocks by an older build.
        ledger.prune_non_owner();
        Ok(ledger)
    }

    /// 238 D3: atomically add one item to `desk_id`'s ledger (lazily migrating legacy blob first).
    pub async fn ledger_add(
        &self,
        desk_id: SessionId,
        section: crate::endless::ledger::Section,
        text: &str,
        generation: u32,
        stream: Option<&str>,
        closed: bool,
    ) -> anyhow::Result<crate::endless::ledger::Entry> {
        let desk = desk_id.to_string();
        let mut tx = self.begin_write().await?;
        let entry = ledger_add_in(
            &mut tx, &desk, section, text, None, generation, false, stream, closed, false,
        )
        .await?;
        tx.commit().await?;
        Ok(entry)
    }

    /// Fix B: [`Store::ledger_add`] of an open entry that may be recorded pinned.
    pub async fn ledger_add_pinned(
        &self,
        desk_id: SessionId,
        section: crate::endless::ledger::Section,
        text: &str,
        generation: u32,
        stream: Option<&str>,
        pinned: bool,
    ) -> anyhow::Result<crate::endless::ledger::Entry> {
        let desk = desk_id.to_string();
        let mut tx = self.begin_write().await?;
        let entry = ledger_add_in(
            &mut tx, &desk, section, text, None, generation, false, stream, false, pinned,
        )
        .await?;
        tx.commit().await?;
        Ok(entry)
    }

    /// 238 D3: atomically close or replace one item by `item_id` (`L<n>`) without touching other rows.
    pub async fn ledger_update(
        &self,
        desk_id: SessionId,
        item_id: &str,
        update: LedgerItemUpdate,
        generation: u32,
        stream: Option<&str>,
    ) -> anyhow::Result<LedgerUpdateOutcome> {
        let desk = desk_id.to_string();
        let mut tx = self.begin_write().await?;
        let outcome = ledger_update_in(&mut tx, &desk, item_id, update, generation, stream).await?;
        tx.commit().await?;
        Ok(outcome)
    }

    /// 238 D3: merge newly scanned artefacts into `desk_ledger_meta.artefacts_json`
    /// (dedup by path, cap `MAX_ARTEFACTS`).
    pub async fn ledger_merge_artefacts(
        &self,
        desk_id: SessionId,
        artefacts: &[crate::endless::ledger::Artefact],
    ) -> anyhow::Result<()> {
        use crate::endless::ledger::{Artefact, MAX_ARTEFACTS};

        if artefacts.is_empty() {
            return Ok(());
        }
        let desk = desk_id.to_string();
        let mut tx = self.begin_write().await?;
        ensure_ledger_migrated_in(&mut tx, &desk).await?;
        let raw: String =
            sqlx::query_scalar("SELECT artefacts_json FROM desk_ledger_meta WHERE desk_id = ?1")
                .bind(&desk)
                .fetch_one(&mut *tx)
                .await?;
        let mut list: Vec<Artefact> = serde_json::from_str(&raw).unwrap_or_default();
        for a in artefacts {
            list.retain(|existing| existing.path != a.path);
            list.push(a.clone());
        }
        if list.len() > MAX_ARTEFACTS {
            let over = list.len() - MAX_ARTEFACTS;
            list.drain(..over);
        }
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE desk_ledger_meta SET artefacts_json = ?1, updated_at = ?2 WHERE desk_id = ?3",
        )
        .bind(serde_json::to_string(&list)?)
        .bind(&now)
        .bind(&desk)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    /// Log mode keeps suggestions off: drop whatever a legacy blob carried into
    /// `desk_ledger_meta.suggested_json` (entries are untouched). Returns how many
    /// suggestions were cleared; a ledger already without any writes nothing.
    pub async fn ledger_clear_suggestions(&self, desk_id: SessionId) -> anyhow::Result<usize> {
        let desk = desk_id.to_string();
        let mut tx = self.begin_write().await?;
        ensure_ledger_migrated_in(&mut tx, &desk).await?;
        let raw: String =
            sqlx::query_scalar("SELECT suggested_json FROM desk_ledger_meta WHERE desk_id = ?1")
                .bind(&desk)
                .fetch_one(&mut *tx)
                .await?;
        let n = serde_json::from_str::<Vec<crate::endless::ledger::Suggestion>>(&raw)
            .map_or(0, |v| v.len());
        if raw.trim() != "[]" {
            sqlx::query(
                "UPDATE desk_ledger_meta SET suggested_json = '[]', updated_at = ?1 WHERE desk_id = ?2",
            )
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(&desk)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(n)
    }

    /// 238 D3: replace only `todo = 1` items scoped to `(desk_id, stream)`.
    pub async fn ledger_mirror_todos(
        &self,
        desk_id: SessionId,
        stream: Option<&str>,
        todos: &[(String, bool)],
        generation: u32,
    ) -> anyhow::Result<()> {
        use crate::endless::ledger::{Section, cap_entry};

        let desk = desk_id.to_string();
        let normalized: Vec<(String, bool)> = todos
            .iter()
            .map(|(t, done)| (cap_entry(t), *done))
            .collect();
        let mut tx = self.begin_write().await?;
        ensure_ledger_migrated_in(&mut tx, &desk).await?;
        let resolved_stream = resolve_desk_stream_in(&mut tx, &desk, stream).await?;
        let stream_key = resolved_stream.as_deref().unwrap_or("");

        let existing: Vec<(String, String)> = sqlx::query_as(
            "SELECT item_id, text FROM desk_ledger_items \
             WHERE desk_id = ?1 AND todo = 1 AND state = 'open' \
               AND COALESCE(stream, '') = ?2",
        )
        .bind(&desk)
        .bind(stream_key)
        .fetch_all(&mut *tx)
        .await?;

        let now = chrono::Utc::now().to_rfc3339();
        let mut still_open: Vec<String> = Vec::new();
        for (item_id, text) in existing {
            let listed_open = normalized.iter().any(|(t, done)| !done && *t == text);
            if !listed_open {
                sqlx::query(
                    "UPDATE desk_ledger_items SET state = 'closed', closed = ?1, updated_at = ?2 \
                     WHERE desk_id = ?3 AND item_id = ?4",
                )
                .bind(i64::from(generation))
                .bind(&now)
                .bind(&desk)
                .bind(&item_id)
                .execute(&mut *tx)
                .await?;
            } else {
                still_open.push(text);
            }
        }

        for (text, done) in &normalized {
            if *done || still_open.iter().any(|t| t == text) {
                continue;
            }
            ledger_add_in(
                &mut tx,
                &desk,
                Section::OpenTasks,
                text,
                None,
                generation,
                true,
                resolved_stream.as_deref(),
                false,
                false,
            )
            .await?;
            still_open.push(text.clone());
        }

        tx.commit().await
    }

    /// 238 D3: execute one `ledger` tool op atomically against `desk_id`'s item-level ledger.
    pub async fn ledger_apply_op(
        &self,
        desk_id: SessionId,
        op: &crate::endless::ledger::Op,
        generation: u32,
        stream: Option<&str>,
    ) -> Result<LedgerOpResult, String> {
        use crate::endless::ledger::{Section, Suggestion, WRITTEN_ONLY, cap_entry};

        let verb = op.op.trim();
        if verb == "list" {
            let ledger = self
                .ledger_load(desk_id)
                .await
                .map_err(|e| format!("ledger: {e:#}"))?;
            return Ok(LedgerOpResult {
                tool_output: ledger.list(),
                section: None,
                summary: None,
            });
        }

        let section = Section::parse(&op.section);
        let text = op
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(cap_entry);
        let id = op.id.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let need_id = || id.ok_or_else(|| format!("ledger {}: `id` is required", op.op));
        let desk = desk_id.to_string();

        match verb {
            "add" => {
                let section =
                    section.ok_or_else(|| format!("ledger: unknown section {:?}", op.section))?;
                if !section.written() {
                    return Err(WRITTEN_ONLY.replace("{op}", "add"));
                }
                let text = text.as_deref().ok_or("ledger add: `text` is required")?;
                let pinned = op.pinned == Some(true);
                let entry = self
                    .ledger_add_pinned(desk_id, section, text, generation, stream, pinned)
                    .await
                    .map_err(|e| format!("ledger: {e:#}"))?;
                let tag = if pinned { " (pinned)" } else { "" };
                let note = format!(
                    "{} added to {}{tag}: {}",
                    entry.id,
                    section.title(),
                    entry.text
                );
                Ok(LedgerOpResult {
                    tool_output: note,
                    section: Some(section),
                    summary: Some(entry.text),
                })
            }
            "close" => {
                let id = need_id()?;
                let outcome = self
                    .ledger_update(desk_id, id, LedgerItemUpdate::Close, generation, stream)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(LedgerOpResult {
                    tool_output: outcome.note,
                    section: Some(outcome.entry.section),
                    summary: Some(outcome.entry.text),
                })
            }
            "replace" => {
                let id = need_id()?;
                let text = text.ok_or("ledger replace: `text` is required")?;
                let outcome = self
                    .ledger_update(
                        desk_id,
                        id,
                        LedgerItemUpdate::Replace { text },
                        generation,
                        stream,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(LedgerOpResult {
                    tool_output: outcome.note,
                    section: Some(outcome.entry.section),
                    summary: Some(outcome.entry.text),
                })
            }
            "pin" | "unpin" => {
                let id = need_id()?;
                let update = if verb == "pin" {
                    LedgerItemUpdate::Pin
                } else {
                    LedgerItemUpdate::Unpin
                };
                let outcome = self
                    .ledger_update(desk_id, id, update, generation, stream)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(LedgerOpResult {
                    tool_output: outcome.note,
                    section: Some(outcome.entry.section),
                    summary: Some(outcome.entry.text),
                })
            }
            "accept" => {
                let id = need_id()?;
                let mut tx = self
                    .begin_write()
                    .await
                    .map_err(|e| format!("ledger: {e:#}"))?;
                ensure_ledger_migrated_in(&mut tx, &desk)
                    .await
                    .map_err(|e| format!("ledger: {e:#}"))?;
                let raw: String = sqlx::query_scalar(
                    "SELECT suggested_json FROM desk_ledger_meta WHERE desk_id = ?1",
                )
                .bind(&desk)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| format!("ledger: {e:#}"))?;
                let mut suggested: Vec<Suggestion> = serde_json::from_str(&raw).unwrap_or_default();
                let pos = suggested
                    .iter()
                    .position(|s| s.id == id || s.unit.to_string() == id)
                    .ok_or_else(|| format!("ledger accept: no suggestion {id}"))?;
                let s = suggested.remove(pos);
                let target_section = section.filter(|s| s.written()).unwrap_or(s.section);
                let entry_text = text.unwrap_or_else(|| s.text.clone());
                let now = chrono::Utc::now().to_rfc3339();
                sqlx::query(
                    "UPDATE desk_ledger_meta SET suggested_json = ?1, updated_at = ?2 WHERE desk_id = ?3",
                )
                .bind(serde_json::to_string(&suggested).unwrap_or_else(|_| "[]".to_owned()))
                .bind(&now)
                .bind(&desk)
                .execute(&mut *tx)
                .await
                .map_err(|e| format!("ledger: {e:#}"))?;
                let entry = ledger_add_in(
                    &mut tx,
                    &desk,
                    target_section,
                    &entry_text,
                    Some(s.unit),
                    generation,
                    false,
                    stream,
                    false,
                    op.pinned == Some(true),
                )
                .await
                .map_err(|e| format!("ledger: {e:#}"))?;
                tx.commit().await.map_err(|e| format!("ledger: {e:#}"))?;
                let note = format!(
                    "{} accepted from {} into {}: {}",
                    entry.id,
                    s.id,
                    target_section.title(),
                    entry.text
                );
                Ok(LedgerOpResult {
                    tool_output: note,
                    section: Some(target_section),
                    summary: Some(entry.text),
                })
            }
            "drop" => {
                let id = need_id()?;
                let mut tx = self
                    .begin_write()
                    .await
                    .map_err(|e| format!("ledger: {e:#}"))?;
                ensure_ledger_migrated_in(&mut tx, &desk)
                    .await
                    .map_err(|e| format!("ledger: {e:#}"))?;
                let raw: String = sqlx::query_scalar(
                    "SELECT suggested_json FROM desk_ledger_meta WHERE desk_id = ?1",
                )
                .bind(&desk)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| format!("ledger: {e:#}"))?;
                let mut suggested: Vec<Suggestion> = serde_json::from_str(&raw).unwrap_or_default();
                if id == "all" {
                    let n = suggested.len();
                    let now = chrono::Utc::now().to_rfc3339();
                    sqlx::query(
                        "UPDATE desk_ledger_meta SET suggested_json = '[]', updated_at = ?1 WHERE desk_id = ?2",
                    )
                    .bind(&now)
                    .bind(&desk)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| format!("ledger: {e:#}"))?;
                    tx.commit().await.map_err(|e| format!("ledger: {e:#}"))?;
                    return Ok(LedgerOpResult {
                        tool_output: format!("{n} suggestions dropped"),
                        section: None,
                        summary: None,
                    });
                }
                let pos = suggested
                    .iter()
                    .position(|s| s.id == id || s.unit.to_string() == id)
                    .ok_or_else(|| {
                        format!(
                            "ledger drop: no suggestion {id} (close or replace an entry instead)"
                        )
                    })?;
                let s = suggested.remove(pos);
                let now = chrono::Utc::now().to_rfc3339();
                sqlx::query(
                    "UPDATE desk_ledger_meta SET suggested_json = ?1, updated_at = ?2 WHERE desk_id = ?3",
                )
                .bind(serde_json::to_string(&suggested).unwrap_or_else(|_| "[]".to_owned()))
                .bind(&now)
                .bind(&desk)
                .execute(&mut *tx)
                .await
                .map_err(|e| format!("ledger: {e:#}"))?;
                tx.commit().await.map_err(|e| format!("ledger: {e:#}"))?;
                Ok(LedgerOpResult {
                    tool_output: format!("suggestion {} dropped", s.id),
                    section: None,
                    summary: None,
                })
            }
            other => Err(format!(
                "ledger: unknown op {other:?} (add, close, replace, accept, drop, pin, unpin, list)"
            )),
        }
    }
}

/// 238 D3: item-level mutation kind for [`Store::ledger_update`].
#[derive(Clone, Debug)]
pub enum LedgerItemUpdate {
    /// Mark an open entry as `Closed`.
    Close,
    /// Mark an open entry as `Superseded` and insert a replacement `Open` entry.
    Replace {
        /// Replacement text (capped to `ENTRY_CHARS`).
        text: String,
    },
    /// Fix B: pin an open entry (the snapshot lists it first, never evicts it).
    Pin,
    /// Fix B: release a pinned entry.
    Unpin,
}

/// 238 D3: outcome of [`Store::ledger_update`].
#[derive(Clone, Debug)]
pub struct LedgerUpdateOutcome {
    /// Human-readable change note for the tool output / `<ledger>` note.
    pub note: String,
    /// The updated (for `Close`) or newly inserted (for `Replace`) entry.
    pub entry: crate::endless::ledger::Entry,
}

/// 238 D3: outcome of [`Store::ledger_apply_op`].
#[derive(Clone, Debug)]
pub struct LedgerOpResult {
    /// Formatted output for the `ledger` tool.
    pub tool_output: String,
    /// Section affected, when applicable.
    pub section: Option<crate::endless::ledger::Section>,
    /// Short summary of the written/updated entry text, when applicable.
    pub summary: Option<String>,
}

/// Lazily migrate a legacy `endless_ledger` JSON blob for `desk_id` into
/// `desk_ledger_items` + `desk_ledger_meta` inside the caller's write tx.
async fn ensure_ledger_migrated_in(tx: &mut SqliteConnection, desk_id: &str) -> anyhow::Result<()> {
    let exists: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM desk_ledger_meta WHERE desk_id = ?1")
            .bind(desk_id)
            .fetch_optional(&mut *tx)
            .await?;
    if exists.is_some() {
        return Ok(());
    }
    let now = chrono::Utc::now().to_rfc3339();
    let legacy: Option<String> =
        sqlx::query_scalar("SELECT body FROM endless_ledger WHERE session_id = ?1")
            .bind(desk_id)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(body) = legacy {
        let ledger = crate::endless::ledger::Ledger::from_json(&body);
        let mut next_id = u64::from(ledger.next);
        for e in &ledger.entries {
            if let Some(n) =
                e.id.strip_prefix('L')
                    .or_else(|| e.id.strip_prefix('l'))
                    .and_then(|s| s.parse::<u64>().ok())
            {
                next_id = next_id.max(n);
            }
            sqlx::query(
                "INSERT OR REPLACE INTO desk_ledger_items \
                 (desk_id, item_id, section, text, state, unit, created, closed, todo, stream, updated_at, pinned) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )
            .bind(desk_id)
            .bind(&e.id)
            .bind(e.section.as_db_str())
            .bind(&e.text)
            .bind(e.state.as_db_str())
            .bind(e.unit.map(|u| u as i64))
            .bind(i64::from(e.created))
            .bind(e.closed.map(i64::from))
            .bind(if e.todo { 1i64 } else { 0i64 })
            .bind(e.stream.as_deref())
            .bind(&now)
            .bind(i64::from(e.pinned))
            .execute(&mut *tx)
            .await?;
        }
        let artefacts_json =
            serde_json::to_string(&ledger.artefacts).unwrap_or_else(|_| "[]".to_owned());
        let suggested_json =
            serde_json::to_string(&ledger.suggested).unwrap_or_else(|_| "[]".to_owned());
        sqlx::query(
            "INSERT INTO desk_ledger_meta \
             (desk_id, next_id, artefacts_json, suggested_json, scanned, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(desk_id)
        .bind(next_id as i64)
        .bind(&artefacts_json)
        .bind(&suggested_json)
        .bind(ledger.scanned as i64)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM endless_ledger WHERE session_id = ?1")
            .bind(desk_id)
            .execute(&mut *tx)
            .await?;
    } else {
        sqlx::query(
            "INSERT INTO desk_ledger_meta \
             (desk_id, next_id, artefacts_json, suggested_json, scanned, updated_at) \
             VALUES (?1, 0, '[]', '[]', 0, ?2)",
        )
        .bind(desk_id)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// 238 fix 4: normalize `stream` for a desk ledger write. If `stream` is
/// absent/empty and `desk_id` is a desk session (`sessions.desk IS NOT NULL`),
/// attribute the item to `"s0"` so desk-authored items never land with `NULL`.
async fn resolve_desk_stream_in(
    tx: &mut SqliteConnection,
    desk_id: &str,
    stream: Option<&str>,
) -> anyhow::Result<Option<String>> {
    if let Some(s) = stream.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(Some(s.to_owned()));
    }
    let is_desk: Option<(Option<String>,)> =
        sqlx::query_as("SELECT desk FROM sessions WHERE id = ?1")
            .bind(desk_id)
            .fetch_optional(&mut *tx)
            .await?;
    if is_desk.and_then(|(d,)| d).is_some() {
        return Ok(Some("s0".to_owned()));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn ledger_add_in(
    tx: &mut SqliteConnection,
    desk_id: &str,
    section: crate::endless::ledger::Section,
    text: &str,
    unit: Option<u64>,
    generation: u32,
    todo: bool,
    stream: Option<&str>,
    closed: bool,
    pinned: bool,
) -> anyhow::Result<crate::endless::ledger::Entry> {
    use crate::endless::ledger::{Entry, State, cap_entry};

    ensure_ledger_migrated_in(tx, desk_id).await?;
    let cur_next: i64 =
        sqlx::query_scalar("SELECT next_id FROM desk_ledger_meta WHERE desk_id = ?1")
            .bind(desk_id)
            .fetch_one(&mut *tx)
            .await?;
    let next = cur_next.saturating_add(1);
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query("UPDATE desk_ledger_meta SET next_id = ?1, updated_at = ?2 WHERE desk_id = ?3")
        .bind(next)
        .bind(&now)
        .bind(desk_id)
        .execute(&mut *tx)
        .await?;

    let item_id = format!("L{next}");
    let capped = cap_entry(text);
    let state = if closed { State::Closed } else { State::Open };
    let closed_gen = closed.then_some(generation);
    let stream_owned = resolve_desk_stream_in(tx, desk_id, stream).await?;

    sqlx::query(
        "INSERT INTO desk_ledger_items \
         (desk_id, item_id, section, text, state, unit, created, closed, todo, stream, updated_at, pinned) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )
    .bind(desk_id)
    .bind(&item_id)
    .bind(section.as_db_str())
    .bind(&capped)
    .bind(state.as_db_str())
    .bind(unit.map(|u| u as i64))
    .bind(i64::from(generation))
    .bind(closed_gen.map(i64::from))
    .bind(if todo { 1i64 } else { 0i64 })
    .bind(stream_owned.as_deref())
    .bind(&now)
    .bind(i64::from(pinned))
    .execute(&mut *tx)
    .await?;

    Ok(Entry {
        id: item_id,
        section,
        text: capped,
        state,
        unit,
        created: generation,
        closed: closed_gen,
        todo,
        stream: stream_owned,
        pinned,
    })
}

async fn ledger_update_in(
    tx: &mut SqliteConnection,
    desk_id: &str,
    item_id: &str,
    update: LedgerItemUpdate,
    generation: u32,
    stream: Option<&str>,
) -> anyhow::Result<LedgerUpdateOutcome> {
    use crate::endless::ledger::{Entry, Section, State, WRITTEN_ONLY};

    ensure_ledger_migrated_in(tx, desk_id).await?;
    type Row = (
        String,
        String,
        String,
        Option<i64>,
        i64,
        i64,
        Option<String>,
        i64,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT item_id, section, text, unit, created, todo, stream, pinned \
         FROM desk_ledger_items \
         WHERE desk_id = ?1 AND LOWER(item_id) = LOWER(?2) AND state = 'open'",
    )
    .bind(desk_id)
    .bind(item_id.trim())
    .fetch_optional(&mut *tx)
    .await?;

    let op_name = match &update {
        LedgerItemUpdate::Close => "close",
        LedgerItemUpdate::Replace { .. } => "replace",
        LedgerItemUpdate::Pin => "pin",
        LedgerItemUpdate::Unpin => "unpin",
    };
    let Some((real_id, section_raw, text, unit, created, todo, orig_stream, was_pinned)) = row
    else {
        anyhow::bail!("ledger {op_name}: no open entry {}", item_id.trim());
    };
    let section = Section::from_db_str(&section_raw);
    let now = chrono::Utc::now().to_rfc3339();

    match update {
        LedgerItemUpdate::Close => {
            sqlx::query(
                "UPDATE desk_ledger_items SET state = 'closed', closed = ?1, updated_at = ?2 \
                 WHERE desk_id = ?3 AND item_id = ?4",
            )
            .bind(i64::from(generation))
            .bind(&now)
            .bind(desk_id)
            .bind(&real_id)
            .execute(&mut *tx)
            .await?;
            let note = format!("{real_id} closed in {}: {text}", section.title());
            Ok(LedgerUpdateOutcome {
                note,
                entry: Entry {
                    id: real_id,
                    section,
                    text,
                    state: State::Closed,
                    unit: unit.and_then(|u| u64::try_from(u).ok()),
                    created: u32::try_from(created).unwrap_or(0),
                    closed: Some(generation),
                    todo: todo != 0,
                    stream: orig_stream,
                    pinned: was_pinned != 0,
                },
            })
        }
        LedgerItemUpdate::Pin | LedgerItemUpdate::Unpin => {
            let pin = matches!(update, LedgerItemUpdate::Pin);
            sqlx::query(
                "UPDATE desk_ledger_items SET pinned = ?1, updated_at = ?2 \
                 WHERE desk_id = ?3 AND item_id = ?4",
            )
            .bind(i64::from(pin))
            .bind(&now)
            .bind(desk_id)
            .bind(&real_id)
            .execute(&mut *tx)
            .await?;
            let verb = if pin { "pinned" } else { "unpinned" };
            let note = format!("{real_id} {verb} in {}: {text}", section.title());
            Ok(LedgerUpdateOutcome {
                note,
                entry: Entry {
                    id: real_id,
                    section,
                    text,
                    state: State::Open,
                    unit: unit.and_then(|u| u64::try_from(u).ok()),
                    created: u32::try_from(created).unwrap_or(0),
                    closed: None,
                    todo: todo != 0,
                    stream: orig_stream,
                    pinned: pin,
                },
            })
        }
        LedgerItemUpdate::Replace { text: new_text } => {
            if !section.written() {
                anyhow::bail!("{}", WRITTEN_ONLY.replace("{op}", "replace"));
            }
            sqlx::query(
                "UPDATE desk_ledger_items SET state = 'superseded', closed = ?1, updated_at = ?2 \
                 WHERE desk_id = ?3 AND item_id = ?4",
            )
            .bind(i64::from(generation))
            .bind(&now)
            .bind(desk_id)
            .bind(&real_id)
            .execute(&mut *tx)
            .await?;
            let entry = ledger_add_in(
                tx,
                desk_id,
                section,
                &new_text,
                None,
                generation,
                false,
                stream,
                false,
                was_pinned != 0,
            )
            .await?;
            let note = format!(
                "{} replaces {real_id} in {}: {}",
                entry.id,
                section.title(),
                entry.text
            );
            Ok(LedgerUpdateOutcome { note, entry })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endless::compactor::CallRow;

    async fn fresh() -> (Store, crate::TestDir) {
        let scratch = crate::test_dir("endless");
        let store = Store::open(&scratch.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        (store, scratch)
    }

    /// 137G R1-8: `endless_fold`'s insert-only put never overwrites a model
    /// line that landed first; the FTS mirror keeps that line.
    #[tokio::test]
    async fn fold_put_keeps_a_model_line_that_landed_first() {
        let (store, _dir) = fresh().await;
        let id = SessionId::new();
        store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        let node = |text: &str, mechanical: bool| Node {
            l: 0,
            i: 0,
            text: text.into(),
            size: text.len() as u32,
            free: false,
            model: (!mechanical).then(|| "m".to_owned()),
            tries: i32::from(!mechanical),
            mechanical,
        };
        store
            .endless_node_put(id, &node("user: the model line about zebras", false))
            .await
            .unwrap();
        store
            .endless_nodes_put_new(id, &[node("user: excerpt …", true)])
            .await
            .unwrap();
        let nodes = store.endless_nodes(id).await.unwrap();
        assert_eq!(nodes.len(), 1);
        assert!(!nodes[0].mechanical && nodes[0].text.contains("zebras"));
        assert_eq!(
            store.endless_recall(id, "zebras", 8).await.unwrap().len(),
            1
        );
    }

    /// Mode round-trips, units/nodes/calls persist, FTS follows level 0
    /// through insert / replace / delete, stats sum trips and cost.
    #[tokio::test]
    async fn endless_rows_round_trip_and_fts_follows_level0() {
        let (store, _dir) = fresh().await;
        let id = SessionId::new();
        store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        assert_eq!(store.session_memory(id).await.unwrap(), MemoryMode::Epochs);
        store
            .set_session_memory(id, MemoryMode::Endless)
            .await
            .unwrap();
        assert_eq!(store.session_memory(id).await.unwrap(), MemoryMode::Endless);
        store
            .set_endless_meta(id, UnitFilter::Meeting, 40)
            .await
            .unwrap();
        store
            .set_endless_view_bytes(id, Some(48_000))
            .await
            .unwrap();
        store
            .set_endless_paused(id, Some("spend"), Some("2026-11-05"))
            .await
            .unwrap();
        store
            .set_endless_paused(id, Some("user"), None)
            .await
            .unwrap();
        store
            .set_endless_model(id, Some("p/chat"), Some("high"), false)
            .await
            .unwrap();
        store
            .set_endless_model(id, Some("p/desk"), Some("low"), true)
            .await
            .unwrap();
        let tail = TailOverride {
            mode: crate::endless::TailMode::Scaled,
            low: 0.08,
            high: 0.3,
        };
        store.set_endless_tail(id, Some(tail)).await.unwrap();
        assert_eq!(
            store.endless_meta(id).await.unwrap(),
            EndlessMeta {
                mode: MemoryMode::Endless,
                filter: UnitFilter::Meeting,
                base: 40,
                view_bytes: Some(48_000),
                paused_by: Some("user".into()),
                spend_override: Some("2026-11-05".into()),
                model_override: Some("p/chat".into()),
                agent_model: Some("p/desk".into()),
                effort_override: Some("high".into()),
                agent_effort: Some("low".into()),
                tail: Some(tail),
                is_desk_or_stream: false,
                stream_of: None,
            }
        );
        store
            .set_endless_model(id, None, None, false)
            .await
            .unwrap();
        let meta = store.endless_meta(id).await.unwrap();
        assert_eq!((meta.model_override, meta.effort_override), (None, None));
        // 201 §4.2: clearing the tail override reads back as inherit.
        store.set_endless_tail(id, None).await.unwrap();
        assert_eq!(store.endless_meta(id).await.unwrap().tail, None);
        assert_eq!(meta.agent_effort.as_deref(), Some("low"));
        store
            .set_endless_effort(id, Some("high"), false)
            .await
            .unwrap();
        assert_eq!(
            store
                .endless_meta(id)
                .await
                .unwrap()
                .effort_override
                .as_deref(),
            Some("high")
        );
        assert_eq!(store.endless_sessions().await.unwrap().len(), 1);
        assert_eq!(
            store.session(id).await.unwrap().unwrap().memory,
            MemoryMode::Endless
        );

        store
            .endless_units_put(
                id,
                &[UnitRow {
                    i: 0,
                    seq: 0,
                    part: 0,
                    kind: Kind::User,
                    size: 10,
                    turn: 1,
                }],
            )
            .await
            .unwrap();
        assert_eq!(store.endless_units(id).await.unwrap()[0].kind, Kind::User);

        let node = |l: u8, i: u64, text: &str| Node {
            l,
            i,
            text: text.into(),
            size: text.len() as u32,
            free: false,
            model: Some("m".into()),
            tries: 1,
            mechanical: false,
        };
        store
            .endless_node_put(id, &node(0, 0, "user: rename the config loader"))
            .await
            .unwrap();
        store
            .endless_node_put(id, &node(0, 1, "echo: nginx reload failed"))
            .await
            .unwrap();
        store
            .endless_node_put(id, &node(1, 0, "user: rename loader; echo: nginx failed"))
            .await
            .unwrap();
        let hits = store.endless_recall(id, "nginx", 8).await.unwrap();
        assert_eq!(
            hits,
            vec![(1, "echo: nginx reload failed".to_owned())],
            "level 1 is not indexed"
        );
        store
            .endless_node_put(id, &node(0, 1, "echo: apache reload failed"))
            .await
            .unwrap();
        assert!(
            store
                .endless_recall(id, "nginx", 8)
                .await
                .unwrap()
                .is_empty(),
            "replace re-indexes"
        );
        assert_eq!(
            store.endless_recall(id, "apache", 8).await.unwrap().len(),
            1
        );
        assert!(store.endless_recall(id, "", 8).await.unwrap().is_empty());
        assert_eq!(store.endless_nodes(id).await.unwrap().len(), 3);

        store
            .endless_calls_put(
                id,
                0,
                0,
                &[],
                &[
                    CallRow {
                        line: None,
                        bytes: Some(600),
                        guard: Some("size"),
                        usage: serde_json::from_str(r#"{"prompt_tokens":100,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":80}}"#).ok(),
                        usd_estimate: Some(0.001),
                        latency_ms: 10,
                    },
                    CallRow {
                        line: None,
                        bytes: Some(400),
                        guard: None,
                        usage: None,
                        usd_estimate: Some(0.002),
                        latency_ms: 10,
                    },
                ],
            )
            .await
            .unwrap();
        let stats = store.endless_stats(id).await.unwrap();
        assert_eq!((stats.calls, stats.guard_trips.size), (2, 1));
        assert!((stats.usd_estimate - 0.003).abs() < 1e-9);
        assert_eq!(
            (
                stats.input_tokens,
                stats.cache_read_tokens,
                stats.output_tokens
            ),
            (100, 80, 20)
        );

        store.endless_fts_sync().await.unwrap();
        assert_eq!(
            store.endless_recall(id, "apache", 8).await.unwrap().len(),
            1
        );
        store.delete_session(id).await.unwrap();
        assert!(store.endless_nodes(id).await.unwrap().is_empty());
        assert!(
            store
                .endless_recall(id, "apache", 8)
                .await
                .unwrap()
                .is_empty(),
            "delete trigger"
        );
    }

    async fn rows(store: &Store, table: &str, id: SessionId) -> i64 {
        let mut conn = store.read.acquire().await.unwrap();
        // Table names are this test's literals.
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE session_id = ?");
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(id.to_string())
            .fetch_one(&mut *conn)
            .await
            .unwrap()
    }

    fn gen_row(n: u32) -> GenerationRow {
        GenerationRow {
            n,
            t_cut: u64::from(n) * 10,
            first_seq: i64::from(n) * 10,
            blocks: vec![(format!("view {n}"), true)],
            ledger: Some("{}".into()),
            created_at: None,
        }
    }

    /// 201 R1-8: a new generation row replaces the older ones of the session.
    #[tokio::test]
    async fn generation_put_keeps_only_the_newest() {
        let (store, _dir) = fresh().await;
        let id = SessionId::new();
        store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        store.endless_generation_put(id, &gen_row(1)).await.unwrap();
        store.endless_generation_put(id, &gen_row(2)).await.unwrap();
        assert_eq!(rows(&store, "endless_generations", id).await, 1);
        assert_eq!(store.endless_generation(id).await.unwrap().unwrap().n, 2);
    }

    /// 201 R1-1: deleting a session leaves no row of it in any endless table.
    #[tokio::test]
    async fn delete_session_removes_every_endless_row() {
        let (store, _dir) = fresh().await;
        let id = SessionId::new();
        store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        store
            .endless_units_put(
                id,
                &[UnitRow {
                    i: 0,
                    seq: 1,
                    part: 0,
                    kind: Kind::User,
                    size: 10,
                    turn: 0,
                }],
            )
            .await
            .unwrap();
        store.endless_generation_put(id, &gen_row(1)).await.unwrap();
        store
            .endless_ledger_put(id, "{\"goals\":[]}")
            .await
            .unwrap();
        assert_eq!(rows(&store, "endless_generations", id).await, 1);
        assert_eq!(rows(&store, "endless_ledger", id).await, 1);
        store.delete_session(id).await.unwrap();
        for table in [
            "endless_units",
            "endless_nodes",
            "endless_calls",
            "endless_generations",
            "endless_ledger",
            "endless_lines_fts",
        ] {
            assert_eq!(rows(&store, table, id).await, 0, "{table}");
        }
    }

    #[tokio::test]
    async fn desk_ledger_migrates_legacy_blob_lazily() {
        use crate::endless::ledger::{Artefact, Ledger, Op, Section};

        let (store, _dir) = fresh().await;
        let desk = SessionId::new();
        store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();

        let mut legacy = Ledger::default();
        legacy
            .apply(
                &Op {
                    section: "goals".into(),
                    op: "add".into(),
                    text: Some("Ship 238 cleanly".into()),
                    id: None,
                    pinned: None,
                },
                1,
            )
            .unwrap();
        legacy
            .apply(
                &Op {
                    section: "decisions".into(),
                    op: "add".into(),
                    text: Some("Use item-level desk ledger".into()),
                    id: None,
                    pinned: None,
                },
                1,
            )
            .unwrap();
        legacy.artefacts.push(Artefact {
            path: "deploy/certs.yaml".into(),
            action: "edit".into(),
            generation: 1,
        });
        legacy.scanned = 7;
        store
            .endless_ledger_put(desk, &legacy.to_json())
            .await
            .unwrap();

        // Read before any item-level write falls back read-only to endless_ledger.
        let before = store.ledger_load(desk).await.unwrap();
        assert_eq!(before.entries.len(), 2);
        assert_eq!(before.next, 2);
        assert_eq!(before.artefacts.len(), 1);
        assert_eq!(rows(&store, "endless_ledger", desk).await, 1);

        // First item-level write lazily migrates legacy blob and deletes legacy row.
        let added = store
            .ledger_add(
                desk,
                Section::Constraints,
                "No file locks",
                2,
                Some("s1"),
                false,
            )
            .await
            .unwrap();
        assert_eq!(added.id, "L3");
        assert_eq!(added.stream.as_deref(), Some("s1"));
        assert_eq!(rows(&store, "endless_ledger", desk).await, 0);

        let after = store.ledger_load(desk).await.unwrap();
        assert_eq!(after.next, 3);
        assert_eq!(after.entries.len(), 3);
        assert_eq!(after.entries[0].id, "L1");
        assert_eq!(after.entries[1].id, "L2");
        assert_eq!(after.entries[2].id, "L3");
        assert_eq!(after.entries[2].stream.as_deref(), Some("s1"));
        assert_eq!(after.artefacts.len(), 1);
        assert_eq!(after.artefacts[0].path, "deploy/certs.yaml");
        assert_eq!(after.scanned, 7);
        let rendered = after.render(4096);
        assert!(rendered.contains("- [L3] [s1] No file locks"), "{rendered}");
    }

    #[tokio::test]
    async fn desk_ledger_concurrent_item_writes_do_not_clobber() {
        use crate::endless::ledger::{Section, State};

        let (store, _dir) = fresh().await;
        let desk = SessionId::new();
        store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();

        let seed = store
            .ledger_add(
                desk,
                Section::Decisions,
                "Initial pick",
                1,
                Some("s0"),
                false,
            )
            .await
            .unwrap();

        let mut handles = Vec::new();
        for i in 0..8 {
            let st = store.clone();
            let stream = if i % 2 == 0 { "s0" } else { "s1" };
            handles.push(tokio::spawn(async move {
                st.ledger_add(
                    desk,
                    Section::Goals,
                    &format!("Goal {i} from {stream}"),
                    1,
                    Some(stream),
                    false,
                )
                .await
                .unwrap()
                .id
            }));
        }
        let st_upd = store.clone();
        let seed_id = seed.id.clone();
        let upd = tokio::spawn(async move {
            st_upd
                .ledger_update(
                    desk,
                    &seed_id,
                    LedgerItemUpdate::Replace {
                        text: "Updated pick".into(),
                    },
                    2,
                    Some("s1"),
                )
                .await
                .unwrap()
        });

        let mut ids = std::collections::HashSet::new();
        ids.insert(seed.id);
        for h in handles {
            let id = h.await.unwrap();
            assert!(ids.insert(id.clone()), "duplicate id {id}");
        }
        let outcome = upd.await.unwrap();
        assert!(
            ids.insert(outcome.entry.id.clone()),
            "duplicate replacement id"
        );

        let ledger = store.ledger_load(desk).await.unwrap();
        // 1 seed (superseded) + 8 concurrent adds + 1 replacement = 10 entries total.
        assert_eq!(ledger.entries.len(), 10);
        assert_eq!(ledger.next, 10);
        assert!(
            ledger
                .entries
                .iter()
                .any(|e| e.id == "L1" && e.state == State::Superseded)
        );
        assert!(
            ledger
                .entries
                .iter()
                .any(|e| e.text == "Updated pick" && e.state == State::Open)
        );
    }

    #[tokio::test]
    async fn desk_ledger_todos_scoped_by_stream() {
        use crate::endless::ledger::State;

        let (store, _dir) = fresh().await;
        let desk = SessionId::new();
        store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();

        store
            .ledger_mirror_todos(desk, Some("s0"), &[("Task A".into(), false)], 1)
            .await
            .unwrap();
        store
            .ledger_mirror_todos(desk, Some("s1"), &[("Task B".into(), false)], 1)
            .await
            .unwrap();
        // Updating s1's todos must not close or overwrite s0's mirrored todos.
        store
            .ledger_mirror_todos(
                desk,
                Some("s1"),
                &[("Task B".into(), true), ("Task C".into(), false)],
                2,
            )
            .await
            .unwrap();

        let ledger = store.ledger_load(desk).await.unwrap();
        let a = ledger.entries.iter().find(|e| e.text == "Task A").unwrap();
        assert_eq!(a.state, State::Open);
        assert_eq!(a.stream.as_deref(), Some("s0"));
        let b = ledger.entries.iter().find(|e| e.text == "Task B").unwrap();
        assert_eq!(b.state, State::Closed);
        assert_eq!(b.stream.as_deref(), Some("s1"));
        let c = ledger.entries.iter().find(|e| e.text == "Task C").unwrap();
        assert_eq!(c.state, State::Open);
        assert_eq!(c.stream.as_deref(), Some("s1"));
    }

    #[tokio::test]
    async fn desk_ledger_defaults_desk_stream_to_s0() {
        use crate::endless::ledger::{Op, Section};

        let (store, _dir) = fresh().await;
        let desk = SessionId::new();
        store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();

        let e1 = store
            .ledger_add(desk, Section::Decisions, "Alpha decision", 1, None, false)
            .await
            .unwrap();
        assert_eq!(e1.stream.as_deref(), Some("s0"));

        store
            .ledger_apply_op(
                desk,
                &Op {
                    section: "constraints".into(),
                    op: "add".into(),
                    text: Some("No locks".into()),
                    id: None,
                    pinned: None,
                },
                1,
                None,
            )
            .await
            .unwrap();
        store
            .ledger_mirror_todos(desk, None, &[("Desk todo".into(), false)], 1)
            .await
            .unwrap();

        let ledger = store.ledger_load(desk).await.unwrap();
        assert_eq!(ledger.entries.len(), 3);
        for e in &ledger.entries {
            assert_eq!(
                e.stream.as_deref(),
                Some("s0"),
                "desk ledger item {} should be attributed to s0",
                e.id
            );
        }

        // Plain non-desk chat keeps stream = None.
        let chat = SessionId::new();
        store
            .create_session(chat, "m", None, None, None)
            .await
            .unwrap();
        let plain = store
            .ledger_add(chat, Section::Decisions, "Chat decision", 1, None, false)
            .await
            .unwrap();
        assert_eq!(plain.stream, None);
    }

    /// Fix B: a row written before the `pinned` column existed reads as
    /// unpinned once the additive migration has run (and rows can then be pinned).
    #[tokio::test]
    async fn migration_reads_existing_rows_as_unpinned() {
        use crate::endless::ledger::Section;

        let (store, _dir) = fresh().await;
        let desk = SessionId::new();
        store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();
        // The fixture predates the column: drop it, write rows the old way, replay the migration.
        sqlx::query("ALTER TABLE desk_ledger_items DROP COLUMN pinned")
            .execute(&store.read)
            .await
            .unwrap();
        let d = desk.to_string();
        sqlx::query(
            "INSERT INTO desk_ledger_meta (desk_id, next_id, artefacts_json, suggested_json, scanned, updated_at) \
             VALUES (?1, 2, '[]', '[]', 0, 'now')",
        )
        .bind(&d)
        .execute(&store.read)
        .await
        .unwrap();
        for (id, text) in [("L1", "never force-push main"), ("L2", "use sqlite")] {
            sqlx::query(
                "INSERT INTO desk_ledger_items (desk_id, item_id, section, text, state, unit, created, closed, todo, stream, updated_at) \
                 VALUES (?1, ?2, 'constraints', ?3, 'open', NULL, 1, NULL, 0, 's0', 'now')",
            )
            .bind(&d)
            .bind(id)
            .bind(text)
            .execute(&store.read)
            .await
            .unwrap();
        }
        sqlx::raw_sql(include_str!("../../migrations/0102_ledger_pinned.sql"))
            .execute(&store.read)
            .await
            .unwrap();
        let ledger = store.ledger_load(desk).await.unwrap();
        assert_eq!(ledger.entries.len(), 2);
        assert!(
            ledger.entries.iter().all(|e| !e.pinned),
            "{:?}",
            ledger.entries
        );
        assert!(!ledger.render(4_000).contains("Pinned"));
        // New writes carry the column.
        let e = store
            .ledger_add_pinned(desk, Section::Constraints, "no prod writes", 2, None, true)
            .await
            .unwrap();
        assert!(e.pinned);
        let ledger = store.ledger_load(desk).await.unwrap();
        assert_eq!(ledger.entries.iter().filter(|e| e.pinned).count(), 1);
        assert!(ledger.render(4_000).contains("Pinned\n- [L3]"));
    }

    /// Fix B: the `ledger` tool's add(pinned) / pin / unpin ops in Log mode's
    /// item-level store; replace keeps the pin; a closed entry cannot be pinned.
    #[tokio::test]
    async fn ledger_tool_pin_op_pins_and_unpins_in_the_store() {
        use crate::endless::ledger::Op;

        let (store, _dir) = fresh().await;
        let desk = SessionId::new();
        store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();
        let op = |section: &str, op: &str, text: Option<&str>, id: Option<&str>, pinned| Op {
            section: section.into(),
            op: op.into(),
            text: text.map(Into::into),
            id: id.map(Into::into),
            pinned,
        };
        let r = store
            .ledger_apply_op(
                desk,
                &op(
                    "constraints",
                    "add",
                    Some("no prod writes"),
                    None,
                    Some(true),
                ),
                1,
                None,
            )
            .await
            .unwrap();
        assert!(
            r.tool_output
                .starts_with("L1 added to Constraints (pinned)"),
            "{}",
            r.tool_output
        );
        store
            .ledger_apply_op(desk, &op("goals", "add", Some("ship"), None, None), 1, None)
            .await
            .unwrap();
        assert!(store.ledger_load(desk).await.unwrap().entries[0].pinned);
        let r = store
            .ledger_apply_op(desk, &op("", "unpin", None, Some("L1"), None), 1, None)
            .await
            .unwrap();
        assert!(
            r.tool_output.starts_with("L1 unpinned in Constraints"),
            "{}",
            r.tool_output
        );
        assert!(!store.ledger_load(desk).await.unwrap().entries[0].pinned);
        let r = store
            .ledger_apply_op(desk, &op("", "pin", None, Some("l2"), None), 1, None)
            .await
            .unwrap();
        assert!(
            r.tool_output.starts_with("L2 pinned in Goals: ship"),
            "{}",
            r.tool_output
        );
        store
            .ledger_apply_op(
                desk,
                &op("goals", "replace", Some("ship it"), Some("L2"), None),
                2,
                None,
            )
            .await
            .unwrap();
        let ledger = store.ledger_load(desk).await.unwrap();
        let new = ledger.entries.iter().find(|e| e.text == "ship it").unwrap();
        assert!(new.pinned, "replace keeps the pin");
        assert!(
            !ledger
                .entries
                .iter()
                .find(|e| e.id == "L2")
                .unwrap()
                .is_pinned()
        );
        let list = store
            .ledger_apply_op(desk, &op("", "list", None, None, None), 2, None)
            .await
            .unwrap()
            .tool_output;
        assert!(list.starts_with("- [L3] Goals (pinned): ship it"), "{list}");
        store
            .ledger_apply_op(desk, &op("", "close", None, Some("L3"), None), 2, None)
            .await
            .unwrap();
        for bad in [Some("L3"), Some("L99"), None] {
            assert!(
                store
                    .ledger_apply_op(desk, &op("", "pin", None, bad, None), 2, None)
                    .await
                    .is_err(),
                "{bad:?}"
            );
        }
    }
    /// Fix C: `ledger(op="drop", id="all")` in the item-level store clears
    /// every suggestion (even legacy-migrated ones) and no entry.
    #[tokio::test]
    async fn drop_all_removes_every_suggestion_and_no_entry_in_the_store() {
        use crate::endless::ledger::{Ledger, Op, Section, Suggestion};

        let (store, _dir) = fresh().await;
        let desk = SessionId::new();
        store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();
        let mut legacy = Ledger::default();
        legacy
            .apply(
                &Op {
                    section: "constraints".into(),
                    op: "add".into(),
                    text: Some("never force-push main".into()),
                    ..Op::default()
                },
                1,
            )
            .unwrap();
        legacy.suggested = (0..20)
            .map(|i| Suggestion {
                id: format!("{i}+1"),
                unit: i,
                section: Section::Constraints,
                text: format!("never touch thing {i}"),
                created: 1,
            })
            .collect();
        store
            .endless_ledger_put(desk, &legacy.to_json())
            .await
            .unwrap();
        let drop_all = Op {
            op: "drop".into(),
            id: Some("all".into()),
            ..Op::default()
        };
        let r = store
            .ledger_apply_op(desk, &drop_all, 2, None)
            .await
            .unwrap();
        assert_eq!(r.tool_output, "20 suggestions dropped");
        let l = store.ledger_load(desk).await.unwrap();
        assert!(l.suggested.is_empty(), "{:?}", l.suggested);
        assert_eq!(l.entries.len(), 1);
        // Idempotent, and a single id that no longer exists still errors.
        assert!(
            store
                .ledger_apply_op(desk, &drop_all, 2, None)
                .await
                .is_ok()
        );
        let one = Op {
            id: Some("3+1".into()),
            ..drop_all
        };
        assert!(store.ledger_apply_op(desk, &one, 2, None).await.is_err());
    }
}
