//! SQLite persistence for model-directed context marks (`session_context_marks`),
//! trimmed ranges (`session_trimmed_ranges`), and per-call trim instrumentation
//! (`call_trim_metrics`).
//!
//! All three tables are node-local (not in `store::capture::ATTACHED`), so
//! `SESSIONS_WIRE_SCHEMA` stays unchanged.

use std::collections::HashSet;

use runtime::SessionId;

use super::Store;
use crate::context_marks::{
    CallTrimMetric, ContextMark, ContextMarks, MarkKind, MarkTarget, TrimMode, TrimmedRange,
};

type MarkRow = (
    i64,
    String,
    String,
    String,
    Option<i64>,
    Option<i64>,
    String,
    i64,
);

type MetricRow = (
    String,
    String,
    i64,
    i64,
    Option<i64>,
    Option<i64>,
    String,
    i64,
);

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

impl Store {
    /// Load all persisted context marks and trimmed ranges for `session`.
    pub async fn load_context_marks(&self, session: SessionId) -> anyhow::Result<ContextMarks> {
        let sid = session.to_string();
        let mark_rows: Vec<MarkRow> = sqlx::query_as(
            "SELECT id, kind, target_kind, target_key, seq_from, seq_to, why, applied \
                 FROM session_context_marks WHERE session_id = ? ORDER BY id",
        )
        .bind(&sid)
        .fetch_all(&self.read)
        .await?;

        let mut marks = Vec::with_capacity(mark_rows.len());
        for (id, kind, target_kind, target_key, seq_from, seq_to, why, applied) in mark_rows {
            if let (Some(kind), Some(target)) = (
                MarkKind::parse(&kind),
                MarkTarget::from_db(&target_kind, &target_key, seq_from, seq_to),
            ) {
                marks.push(ContextMark {
                    id,
                    kind,
                    target,
                    why,
                    applied: applied != 0,
                });
            }
        }

        let range_rows: Vec<(i64, i64, String, String)> = sqlx::query_as(
            "SELECT seq_from, seq_to, why, mode \
             FROM session_trimmed_ranges WHERE session_id = ? ORDER BY id",
        )
        .bind(&sid)
        .fetch_all(&self.read)
        .await?;

        let trimmed_ranges = range_rows
            .into_iter()
            .map(|(seq_from, seq_to, why, mode)| TrimmedRange {
                seq_from,
                seq_to,
                why,
                mode: TrimMode::parse(&mode),
            })
            .collect();

        let calls_so_far: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM model_calls WHERE owner_id = ? AND kind = 'round' AND status = 'settled'",
        )
        .bind(&sid)
        .fetch_one(&self.read)
        .await
        .unwrap_or(0);

        Ok(ContextMarks {
            marks,
            trimmed_ranges,
            calls_so_far: u32::try_from(calls_so_far).unwrap_or(u32::MAX),
            pending_trim_mode: TrimMode::None,
            pending_regret_reads: 0,
            active_saved_tokens: 0,
            last_call_id: None,
            loaded: true,
        })
    }

    /// Persist a batch of new `Trim` or `Pin` marks for `session` and return the inserted rows.
    pub async fn add_context_marks(
        &self,
        session: SessionId,
        kind: MarkKind,
        targets: &[MarkTarget],
        why: &str,
    ) -> anyhow::Result<Vec<ContextMark>> {
        let sid = session.to_string();
        let at = now();
        let mut tx = self.begin_write().await?;
        let mut inserted = Vec::with_capacity(targets.len());
        for target in targets {
            let (seq_from, seq_to) = target.seq_bounds();
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO session_context_marks \
                 (session_id, kind, target_kind, target_key, seq_from, seq_to, why, applied, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, 0, ?) RETURNING id",
            )
            .bind(&sid)
            .bind(kind.as_str())
            .bind(target.target_kind())
            .bind(target.target_key())
            .bind(seq_from)
            .bind(seq_to)
            .bind(why)
            .bind(&at)
            .fetch_one(&mut *tx)
            .await?;
            inserted.push(ContextMark {
                id,
                kind,
                target: target.clone(),
                why: why.to_owned(),
                applied: false,
            });
        }
        tx.commit().await?;
        Ok(inserted)
    }

    /// Mark `mark_ids` as applied and persist the resulting `trimmed_ranges`.
    pub async fn record_applied_trims(
        &self,
        session: SessionId,
        mark_ids: &[i64],
        ranges: &[TrimmedRange],
    ) -> anyhow::Result<()> {
        if mark_ids.is_empty() && ranges.is_empty() {
            return Ok(());
        }
        let sid = session.to_string();
        let at = now();
        let mut tx = self.begin_write().await?;
        for &id in mark_ids {
            sqlx::query(
                "UPDATE session_context_marks SET applied = 1 WHERE session_id = ? AND id = ?",
            )
            .bind(&sid)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        for r in ranges {
            sqlx::query(
                "INSERT INTO session_trimmed_ranges (session_id, seq_from, seq_to, why, mode, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(&sid)
            .bind(r.seq_from)
            .bind(r.seq_to)
            .bind(&r.why)
            .bind(r.mode.as_str())
            .bind(&at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// All message seqs currently persisted in `messages` for `session` (for validating `seq:a-b`).
    pub async fn session_message_seqs(&self, session: SessionId) -> anyhow::Result<HashSet<i64>> {
        let sid = session.to_string();
        let rows: Vec<i64> =
            sqlx::query_scalar("SELECT seq FROM messages WHERE session_id = ? ORDER BY seq")
                .bind(&sid)
                .fetch_all(&self.read)
                .await?;
        Ok(rows.into_iter().collect())
    }

    /// Write one per-call trim instrumentation row beside `model_calls`.
    pub async fn record_call_trim_metric(&self, m: &CallTrimMetric) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT OR REPLACE INTO call_trim_metrics \
             (call_id, session_id, tokens_with_marks, tokens_without_marks, \
              cost_with_marks_nanos, cost_without_marks_nanos, trim_mode, regret_reads, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&m.call_id)
        .bind(&m.session_id)
        .bind(i64::from(m.tokens_with_marks))
        .bind(i64::from(m.tokens_without_marks))
        .bind(m.cost_with_marks_nanos.and_then(|v| i64::try_from(v).ok()))
        .bind(m.cost_without_marks_nanos.and_then(|v| i64::try_from(v).ok()))
        .bind(m.trim_mode.as_str())
        .bind(i64::from(m.regret_reads))
        .bind(now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Increment `regret_reads` on an existing `call_trim_metrics` row.
    pub async fn increment_call_trim_regret(&self, call_id: &str) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "UPDATE call_trim_metrics SET regret_reads = regret_reads + 1 WHERE call_id = ?",
        )
        .bind(call_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Read all per-call trim metrics for `session` in chronological order.
    pub async fn call_trim_metrics(
        &self,
        session: SessionId,
    ) -> anyhow::Result<Vec<CallTrimMetric>> {
        let sid = session.to_string();
        let rows: Vec<MetricRow> = sqlx::query_as(
            "SELECT call_id, session_id, tokens_with_marks, tokens_without_marks, \
                    cost_with_marks_nanos, cost_without_marks_nanos, trim_mode, regret_reads \
             FROM call_trim_metrics WHERE session_id = ? ORDER BY rowid",
        )
        .bind(&sid)
        .fetch_all(&self.read)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    call_id,
                    session_id,
                    tokens_with_marks,
                    tokens_without_marks,
                    cost_with_marks_nanos,
                    cost_without_marks_nanos,
                    trim_mode,
                    regret_reads,
                )| CallTrimMetric {
                    call_id,
                    session_id,
                    tokens_with_marks: u32::try_from(tokens_with_marks).unwrap_or(0),
                    tokens_without_marks: u32::try_from(tokens_without_marks).unwrap_or(0),
                    cost_with_marks_nanos: cost_with_marks_nanos
                        .and_then(|v| u64::try_from(v).ok()),
                    cost_without_marks_nanos: cost_without_marks_nanos
                        .and_then(|v| u64::try_from(v).ok()),
                    trim_mode: TrimMode::parse(&trim_mode),
                    regret_reads: u32::try_from(regret_reads).unwrap_or(0),
                },
            )
            .collect())
    }
}
