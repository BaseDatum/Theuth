//! Applying a peer's [`ChangeBatch`]: per-column last-writer-wins against the
//! shadow clocks, tombstones for deletes, one transaction per table, echo
//! suppression on the capture log, then the batch goes to the outbox (so it
//! is never applied twice and can be relayed) and onto the feed.
//!
//! Delete vs. update: a delete wins iff its HLC is above every column write
//! of the row; otherwise the delete is void everywhere. A column write above
//! a tombstone voids that tombstone. Because the engine that deleted lacks
//! the row's other columns, the engine whose row survived a losing delete
//! re-announces the whole row (current values, current clocks) so both sides
//! converge on the full row.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use anyhow::Context as _;
use sqlx::Row as _;

use crate::engine::{Attached, Engine, SKEW_WARN_EVERY, quote};
use crate::store;
use crate::types::{Change, ChangeBatch, ColumnMerge, ColumnMergeContext, Hlc};
use crate::value::Val;

/// One `parked` row: `(origin, seq, postcard-encoded changes)`.
type ParkedEntry = (String, i64, Vec<u8>);

/// 180: parked change sets kept per `(origin, table)`; the oldest go first.
const PARKED_MAX: i64 = 256;
/// 182: the same bound for a table no plugin has attached yet — generous: a
/// whole catch-up after a long absence parks here in the boot window.
const UNATTACHED_MAX: i64 = 65_536;
/// 180: a parked change set older than this is dropped.
const PARKED_TTL: std::time::Duration = std::time::Duration::from_secs(7 * 86_400);
/// Maximum future-skewed batches kept per origin; the oldest go first.
const SKEWED_MAX_PER_ORIGIN: i64 = 1024;
/// Maximum stashed unknown-column values kept across all tables; oldest go first.
pub(crate) const STASH_MAX_ROWS: i64 = 100_000;
/// A stashed unknown-column value older than this is dropped.
pub(crate) const STASH_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 86_400);
/// Maximum rows applied per transaction in [`apply_table`] so large snapshot
/// bursts do not starve single-writer attached databases (e.g. `sessions.sqlite`).
const APPLY_CHUNK_ROWS: usize = 300;
/// Maximum primary keys fetched per batched `WHERE pk IN (...)` query in
/// [`Engine::snapshot_batch`].
const SNAPSHOT_CHUNK_ROWS: usize = 200;
/// Maximum distinct primary keys checked per bounded batch when pruning
/// orphaned `col_clock` rows.
const ORPHAN_CLOCK_BATCH: usize = 500;

/// Result of applying a batch or repair chunk under `write_lock`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ApplyOutcome {
    applied: bool,
    /// `true` when at least one partial-row `INSERT` failed (`updated == 0`
    /// path in `apply_row`), signaling the caller to trigger a rate-limited
    /// `theuth/records/2` resync after releasing `write_lock`.
    skipped_insert: bool,
}

impl Engine {
    /// Apply `batch` unless it is ours or already applied. Returns whether it
    /// was applied now. Never fails on one bad row: a row that cannot be
    /// written (a partial update to a row this engine never received, hitting
    /// a NOT NULL) is skipped with a warning and triggers a rate-limited
    /// `theuth/records/2` resync.
    ///
    /// A batch carrying any change whose `hlc.wall_ms > now + MAX_SKEW` is
    /// parked in `skewed` without being applied, observed, or recorded in
    /// `outbox`, and retried once local time catches up.
    pub async fn apply(&self, batch: &ChangeBatch) -> anyhow::Result<bool> {
        if batch.origin == self.origin {
            return Ok(false);
        }
        let (outcome, skewed_skipped) = {
            let _guard = self.write_lock.lock().await;
            let skewed_skipped = match self
                .retry_skewed_locked_except(Some((&batch.origin, batch.seq)))
                .await
            {
                Ok((_, skipped)) => skipped,
                Err(e) => {
                    tracing::warn!("replica: retry skewed: {e:#}");
                    false
                }
            };
            let outcome = self.apply_locked(batch).await?;
            (outcome, skewed_skipped)
        };
        if outcome.skipped_insert {
            self.resync_v2_peers(Some(&batch.origin));
        } else if skewed_skipped {
            self.resync_v2_peers(None);
        }
        Ok(outcome.applied)
    }

    /// Core apply body; caller holds `write_lock` and has verified `batch.origin != self.origin`.
    pub(crate) async fn apply_locked(&self, batch: &ChangeBatch) -> anyhow::Result<ApplyOutcome> {
        if self.store.has_batch(&batch.origin, batch.seq).await? {
            return Ok(ApplyOutcome::default());
        }
        let now = self.now_ms();
        let max_allowed = now.saturating_add(self.max_skew_ms());
        let max_wall = batch
            .changes
            .iter()
            .map(|c| c.hlc.wall_ms)
            .max()
            .unwrap_or(0);
        if max_wall > max_allowed {
            self.park_skewed(batch, max_wall, now).await?;
            return Ok(ApplyOutcome::default());
        }
        // table → pk → changes, in batch order.
        let mut by_table: BTreeMap<&str, BTreeMap<&str, Vec<&Change>>> = BTreeMap::new();
        for c in &batch.changes {
            by_table
                .entry(c.table.as_str())
                .or_default()
                .entry(c.pk.as_str())
                .or_default()
                .push(c);
        }

        // Local writes still in the capture log happened before this batch was
        // seen: stamp them now, below anything it carries and before its
        // columns overwrite them (a poll would otherwise stamp the stale log
        // row above the remote write it lost to).
        for table in by_table.keys() {
            let attached = self.tables.lock().get(*table).cloned();
            if let Some(attached) = attached {
                self.capture_locked(&attached.pool, &[(*table).to_owned()])
                    .await?;
            }
        }
        for c in &batch.changes {
            self.clock.observe_at(&c.hlc, now);
        }

        let mut reannounce: Vec<(Attached, String, String)> = Vec::new();
        let mut parked: Vec<String> = Vec::new();
        let mut skipped_insert = false;
        let mut book = self.store.pool().begin_with("BEGIN IMMEDIATE").await?;
        for (table, rows) in &by_table {
            // 254 P5: a table still settling (`attach_deferred`) parks like an unattached one.
            let attached = self.settled(table);
            let Some(attached) = attached else {
                // 182: a table whose plugin attaches later in the boot (tasks after
                // replica) parks the batch's changes; `attach` retries them. Skipping
                // them lost everything a peer changed while this engine was down. A
                // table no plugin here attaches keeps them until the TTL / cap.
                let changes: Vec<&Change> = rows.values().flatten().copied().collect();
                self.park(&mut book, batch, table, &changes, UNATTACHED_MAX)
                    .await?;
                crate::sync::await_attach(table);
                parked.push((*table).to_owned());
                self.note(
                    &batch.origin,
                    table,
                    format_args!(
                        "batch {}#{} touches unattached table {table}; parked until it attaches",
                        batch.origin, batch.seq
                    ),
                );
                continue;
            };
            // 180 D1b: one table that cannot be written (a constraint a local
            // row breaks) no longer aborts the batch — that ended the stream,
            // re-sent the batch on reconnect and failed it again, so every
            // table behind it (`cost_owners` behind `agents`, `availability`…)
            // never landed. Its rows and shadow clocks roll back and its
            // changes are parked for retry; the other tables land.
            match self
                .apply_table_saved(
                    &mut book,
                    &attached,
                    &batch.origin,
                    table,
                    rows,
                    None,
                    &mut skipped_insert,
                )
                .await?
            {
                Ok(lost) => reannounce.extend(
                    lost.into_iter()
                        .map(|pk| (attached.clone(), (*table).to_owned(), pk)),
                ),
                Err(e) => {
                    let changes: Vec<&Change> = rows.values().flatten().copied().collect();
                    self.park(&mut book, batch, table, &changes, PARKED_MAX)
                        .await?;
                    parked.push((*table).to_owned());
                    self.note(
                        &batch.origin,
                        table,
                        format_args!(
                            "batch {}#{} table {table}: {e:#}; parked for retry",
                            batch.origin, batch.seq
                        ),
                    );
                }
            }
        }
        let bytes = postcard::to_allocvec(batch)?;
        store::insert_batch(&mut *book, &batch.origin, batch.seq, &bytes).await?;
        if self.has_skewed.load(Relaxed) {
            store::delete_skewed(&mut *book, &batch.origin.0, i64::try_from(batch.seq)?).await?;
        }
        let (wall, counter) = self.clock.snapshot();
        store::save_clock(&mut *book, wall, counter).await?;
        book.commit().await?;
        self.count_applied(&batch.changes);
        let _ = self.feed.send(batch.clone());
        // What this batch wrote may be what an earlier parked change of the
        // same table waited for.
        let touched: Vec<&str> = by_table
            .keys()
            .copied()
            .filter(|t| !parked.iter().any(|p| p == t))
            .collect();
        // 180: a retry problem is the parked entry's, not this batch's — it
        // is committed; ending the stream here would end it after every batch.
        match self.retry_parked_locked(&touched).await {
            Ok((again, retry_skipped)) => {
                reannounce.extend(again);
                skipped_insert |= retry_skipped;
            }
            Err(e) => tracing::warn!("replica: retry parked {touched:?}: {e:#}"),
        }

        for (attached, table, pk) in reannounce {
            match self
                .row_as_changes(&attached, &table, &pk, &Hlc::stand_in())
                .await
            {
                Ok(changes) if !changes.is_empty() => {
                    self.emit_locked(changes).await?;
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("replica: re-announce {table} pk {pk}: {e:#}"),
            }
        }
        Ok(ApplyOutcome {
            applied: true,
            skipped_insert,
        })
    }

    /// Park a batch whose HLC is beyond `now + MAX_SKEW` without recording it
    /// in `outbox` or observing its HLC.
    async fn park_skewed(
        &self,
        batch: &ChangeBatch,
        max_wall_ms: u64,
        now: u64,
    ) -> anyhow::Result<()> {
        let bytes = postcard::to_allocvec(batch)?;
        let mut book = self.store.pool().begin_with("BEGIN IMMEDIATE").await?;
        store::park_skewed(
            &mut book,
            &batch.origin,
            batch.seq,
            max_wall_ms,
            &bytes,
            now,
        )
        .await?;
        let (expired, over) = store::bound_skewed(
            &mut book,
            &batch.origin,
            now,
            PARKED_TTL.as_millis() as u64,
            SKEWED_MAX_PER_ORIGIN,
        )
        .await?;
        book.commit().await?;
        self.has_skewed.store(true, Relaxed);
        self.counters.skewed.fetch_add(1, Relaxed);
        if expired > 0 {
            tracing::warn!(
                "replica: {expired} skewed batch(es) older than {} days dropped",
                PARKED_TTL.as_secs() / 86_400
            );
        }
        if over > 0 {
            tracing::warn!(
                "replica: {}: more than {SKEWED_MAX_PER_ORIGIN} skewed batches parked; dropped the oldest {over}",
                batch.origin
            );
        }
        self.warn_skew(&batch.origin, batch.seq, max_wall_ms, now);
        Ok(())
    }

    /// Rate-limited warning (once per origin per [`SKEW_WARN_EVERY`]) naming
    /// the origin and the clock offset in seconds.
    fn warn_skew(&self, origin: &crate::PeerId, seq: u64, max_wall_ms: u64, now: u64) {
        let offset_secs = max_wall_ms.saturating_sub(now) / 1000;
        let should_warn = {
            let mut map = self.skew_warned.lock();
            match map.get(origin).copied() {
                Some(last) if now.saturating_sub(last) < SKEW_WARN_EVERY.as_millis() as u64 => {
                    false
                }
                _ => {
                    map.insert(origin.clone(), now);
                    true
                }
            }
        };
        if should_warn {
            tracing::warn!(
                origin = %origin,
                offset_secs,
                seq,
                "replica: parked batch {origin}#{seq} with HLC {offset_secs}s ahead of local clock (max skew {}s)",
                self.max_skew_ms() / 1000,
            );
        } else {
            tracing::debug!(
                origin = %origin,
                offset_secs,
                seq,
                "replica: parked skewed batch {origin}#{seq} (+{offset_secs}s)",
            );
        }
    }

    /// Retry parked future-skewed batches whose HLC is now within `now + MAX_SKEW`.
    /// Returns the number of batches applied.
    pub async fn retry_skewed(&self) -> anyhow::Result<usize> {
        if !self.has_skewed.load(Relaxed) {
            return Ok(0);
        }
        let (applied, skipped_insert) = {
            let _guard = self.write_lock.lock().await;
            self.retry_skewed_locked_except(None).await?
        };
        if skipped_insert {
            self.resync_v2_peers(None);
        }
        Ok(applied)
    }

    /// [`Self::retry_skewed`] with `write_lock` held by the caller.
    pub(crate) async fn retry_skewed_locked(&self) -> anyhow::Result<usize> {
        let (applied, _) = self.retry_skewed_locked_except(None).await?;
        Ok(applied)
    }

    async fn retry_skewed_locked_except(
        &self,
        skip: Option<(&crate::PeerId, u64)>,
    ) -> anyhow::Result<(usize, bool)> {
        if !self.has_skewed.load(Relaxed) {
            return Ok((0, false));
        }
        let now = self.now_ms();
        let expired =
            store::expire_skewed(self.store.pool(), now, PARKED_TTL.as_millis() as u64).await?;
        if expired > 0 {
            tracing::warn!(
                "replica: {expired} skewed batch(es) older than {} days dropped",
                PARKED_TTL.as_secs() / 86_400
            );
        }
        let max_allowed = now.saturating_add(self.max_skew_ms());
        let ready = store::ready_skewed(self.store.pool(), max_allowed).await?;
        let mut applied_count = 0;
        let mut skipped_insert = false;
        for row in ready {
            if skip.is_some_and(|(o, s)| o.0 == row.origin && s as i64 == row.seq) {
                continue;
            }
            match postcard::from_bytes::<ChangeBatch>(&row.batch) {
                Err(e) => {
                    tracing::warn!(
                        "replica: skewed {}#{} cannot be read ({e}); dropped",
                        row.origin,
                        row.seq
                    );
                    store::delete_skewed(self.store.pool(), &row.origin, row.seq).await?;
                }
                Ok(batch) => {
                    if batch.origin == self.origin {
                        store::delete_skewed(self.store.pool(), &row.origin, row.seq).await?;
                        continue;
                    }
                    let cur_max_allowed = self.now_ms().saturating_add(self.max_skew_ms());
                    let batch_max = batch
                        .changes
                        .iter()
                        .map(|c| c.hlc.wall_ms)
                        .max()
                        .unwrap_or(0);
                    if batch_max > cur_max_allowed {
                        continue;
                    }
                    let res = if batch.origin.0 == REPAIR_ORIGIN {
                        self.apply_repair_locked(&batch.changes, None).await
                    } else {
                        self.apply_locked(&batch).await
                    };
                    match res {
                        Ok(outcome) => {
                            store::delete_skewed(self.store.pool(), &row.origin, row.seq).await?;
                            skipped_insert |= outcome.skipped_insert;
                            if outcome.applied {
                                tracing::info!(
                                    "replica: skewed batch {}#{} applied after clock caught up",
                                    row.origin,
                                    row.seq
                                );
                                applied_count += 1;
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                "replica: retry skewed {}#{}: {e:#}",
                                row.origin,
                                row.seq
                            );
                        }
                    }
                }
            }
        }
        if !store::has_any_skewed(self.store.pool()).await? {
            self.has_skewed.store(false, Relaxed);
        }
        Ok((applied_count, skipped_insert))
    }

    /// Apply stashed unknown-column entries for `tables` whose column now
    /// exists on the attached schema through the normal per-column LWW path,
    /// then delete them. Entries for columns still absent remain stashed.
    /// Caller holds `write_lock`.
    pub(crate) async fn replay_stash_locked(&self, tables: &[&str]) -> anyhow::Result<usize> {
        let now = self.now_ms();
        let cutoff = i64::try_from(now.saturating_sub(STASH_TTL.as_millis() as u64))?;
        let mut book: Option<sqlx::Transaction<'_, sqlx::Sqlite>> = None;
        let mut replayed = 0usize;
        let mut expired_total = 0u64;
        // 254 P5 F3: published once committed.
        let mut landed: Vec<(String, Vec<Change>)> = Vec::new();
        for &table in tables {
            let attached = self.tables.lock().get(table).cloned();
            let Some(attached) = attached else { continue };
            if attached.info.columns.is_empty() {
                continue;
            }
            let entries = store::stash_for_table(self.store.pool(), table).await?;
            if entries.is_empty() {
                continue;
            }
            let cols: HashSet<&str> = attached.info.columns.iter().map(String::as_str).collect();
            let mut changes = Vec::new();
            let mut to_delete: Vec<(String, String)> = Vec::new();
            let mut drop_now: Vec<(String, String)> = Vec::new();
            for row in entries {
                if row.stashed_at < cutoff {
                    drop_now.push((row.pk, row.column_name));
                    expired_total += 1;
                    continue;
                }
                if !cols.contains(row.column_name.as_str()) {
                    continue;
                }
                let Some(hlc) = Hlc::parse(&row.hlc) else {
                    tracing::warn!(
                        "replica: stashed {table}.{}.{} has invalid HLC {:?}; dropped",
                        row.pk,
                        row.column_name,
                        row.hlc
                    );
                    drop_now.push((row.pk, row.column_name));
                    continue;
                };
                to_delete.push((row.pk.clone(), row.column_name.clone()));
                changes.push(Change {
                    table: table.to_owned(),
                    pk: row.pk,
                    column: Some(row.column_name),
                    value: row.value,
                    hlc,
                    deleted: false,
                });
            }
            if changes.is_empty() && drop_now.is_empty() {
                continue;
            }
            // Stamp any pending local writes in `_replica_log` first so their
            // shadow clocks beat older stashed values under LWW.
            if !changes.is_empty() {
                self.capture_locked(&attached.pool, &[table.to_owned()])
                    .await?;
            }
            if book.is_none() {
                book = Some(self.store.pool().begin_with("BEGIN IMMEDIATE").await?);
            }
            let tx = book.as_mut().expect("opened above");
            for (pk, col) in drop_now {
                store::stash_delete(tx, table, &pk, &col).await?;
            }
            if changes.is_empty() {
                continue;
            }
            let mut rows: BTreeMap<&str, Vec<&Change>> = BTreeMap::new();
            for c in &changes {
                rows.entry(c.pk.as_str()).or_default().push(c);
            }
            let origin = &changes[0].hlc.origin;
            let mut stash_skipped_insert = false;
            match self
                .apply_table_saved(
                    tx,
                    &attached,
                    origin,
                    table,
                    &rows,
                    None,
                    &mut stash_skipped_insert,
                )
                .await?
            {
                Ok(_) => {
                    for (pk, col) in &to_delete {
                        store::stash_delete(tx, table, pk, col).await?;
                    }
                    landed.push((origin.0.clone(), changes.clone()));
                    replayed += to_delete.len();
                    tracing::info!(
                        "replica: replayed {} stashed column value(s) into {table}",
                        to_delete.len()
                    );
                }
                Err(e) => {
                    tracing::warn!("replica: replay stash {table}: {e:#}");
                }
            }
        }
        if let Some(book) = book {
            book.commit().await?;
        }
        for (origin, changes) in landed {
            self.publish_landed(&origin, changes);
        }
        if expired_total > 0 {
            tracing::warn!(
                "replica: {expired_total} stashed unknown-column value(s) older than {} days dropped",
                STASH_TTL.as_secs() / 86_400
            );
        }
        Ok(replayed)
    }

    /// [`apply_table`] under a savepoint of `book`: `Ok(Err(e))` = rolled
    /// back (rows and shadow clocks), nothing of the table written. Rows it
    /// had to skip are noted once per `(origin, table)`.
    #[allow(clippy::too_many_arguments)]
    async fn apply_table_saved(
        &self,
        book: &mut sqlx::SqliteConnection,
        attached: &Attached,
        origin: &crate::PeerId,
        table: &str,
        rows: &BTreeMap<&str, Vec<&Change>>,
        mut won: Option<&mut Vec<Change>>,
        skipped_insert: &mut bool,
    ) -> anyhow::Result<Result<Vec<String>, anyhow::Error>> {
        sqlx::query("SAVEPOINT replica_table")
            .execute(&mut *book)
            .await?;
        let now = self.now_ms();
        let policies = self.column_merges_for(table);
        let mut skipped = Vec::new();
        let mut table_skipped_insert = false;
        let mut stashed = false;
        let won_start = won.as_ref().map_or(0, |w| w.len());
        match apply_table(
            attached,
            table,
            rows,
            &policies,
            book,
            &mut skipped,
            &mut table_skipped_insert,
            now,
            &mut stashed,
            won.as_deref_mut(),
        )
        .await
        {
            Ok(lost) => {
                if stashed {
                    let (expired, over) =
                        store::bound_stash(book, now, STASH_TTL.as_millis() as u64, STASH_MAX_ROWS)
                            .await?;
                    if expired > 0 {
                        tracing::warn!(
                            "replica: {expired} stashed unknown-column value(s) older than {} days dropped",
                            STASH_TTL.as_secs() / 86_400
                        );
                    }
                    if over > 0 {
                        tracing::warn!(
                            "replica: stash exceeded {STASH_MAX_ROWS} rows; dropped the oldest {over}"
                        );
                    }
                }
                sqlx::query("RELEASE replica_table")
                    .execute(&mut *book)
                    .await?;
                if let Some(first) = skipped.first() {
                    self.note(
                        origin,
                        table,
                        format_args!("{} row(s) of {table} skipped: {first}", skipped.len()),
                    );
                }
                if table_skipped_insert {
                    *skipped_insert = true;
                }
                Ok(Ok(lost))
            }
            Err(e) => {
                if let Some(w) = won {
                    w.truncate(won_start);
                }
                sqlx::query("ROLLBACK TO replica_table")
                    .execute(&mut *book)
                    .await?;
                sqlx::query("RELEASE replica_table")
                    .execute(&mut *book)
                    .await?;
                Ok(Err(e))
            }
        }
    }

    /// Park `changes` of `table` from `batch` for a later retry, then bound
    /// the parked set ([`Self::bound_parked`], `cap` per `(origin, table)`).
    async fn park(
        &self,
        book: &mut sqlx::SqliteConnection,
        batch: &ChangeBatch,
        table: &str,
        changes: &[&Change],
        cap: i64,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT OR IGNORE INTO parked (origin, seq, tbl, changes, parked_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&batch.origin.0)
        .bind(i64::try_from(batch.seq)?)
        .bind(table)
        .bind(postcard::to_allocvec(changes)?)
        .bind(i64::try_from(self.now_ms())?)
        .execute(&mut *book)
        .await?;
        self.bound_parked(book, &batch.origin, table, cap).await
    }

    /// Expire what was parked more than [`PARKED_TTL`] ago and keep at most
    /// `cap` entries per `(origin, table)`, dropping the oldest —
    /// a table that fails for good would otherwise park every batch it gets.
    async fn bound_parked(
        &self,
        book: &mut sqlx::SqliteConnection,
        origin: &crate::PeerId,
        table: &str,
        cap: i64,
    ) -> anyhow::Result<()> {
        let cutoff = i64::try_from(self.now_ms().saturating_sub(PARKED_TTL.as_millis() as u64))?;
        let expired = sqlx::query("DELETE FROM parked WHERE parked_at < ?")
            .bind(cutoff)
            .execute(&mut *book)
            .await?
            .rows_affected();
        if expired > 0 {
            tracing::warn!(
                "replica: {expired} parked change set(s) older than {} days dropped",
                PARKED_TTL.as_secs() / 86_400
            );
        }
        let over = sqlx::query(
            "DELETE FROM parked WHERE origin = ?1 AND tbl = ?2 AND seq IN \
             (SELECT seq FROM parked WHERE origin = ?1 AND tbl = ?2 ORDER BY seq DESC LIMIT -1 OFFSET ?3)",
        )
        .bind(&origin.0)
        .bind(table)
        .bind(cap)
        .execute(&mut *book)
        .await?
        .rows_affected();
        if over > 0 {
            tracing::warn!(
                "replica: {origin} {table}: more than {cap} batches parked; dropped the oldest {over}"
            );
        }
        Ok(())
    }

    /// Retry the parked changes of `tables` (last-writer-wins makes a late
    /// apply safe: what newer writes superseded loses), oldest first per
    /// `(origin, table)`, stopping at the first that still fails — one
    /// failing attempt per table and arrival, not one per parked entry.
    /// Applied entries are dropped, undecodable ones too (with a warning).
    /// Returns `(rows_to_reannounce, skipped_insert)`. Caller holds `write_lock`.
    pub(crate) async fn retry_parked_locked(
        &self,
        tables: &[&str],
    ) -> anyhow::Result<(Vec<(Attached, String, String)>, bool)> {
        let mut reannounce = Vec::new();
        let mut skipped_insert = false;
        let mut book: Option<sqlx::Transaction<'_, sqlx::Sqlite>> = None;
        // 254 P5 F3: what lands here was published on the feed when it parked,
        // before it was written; it is published again once it is.
        let mut landed: Vec<(String, Vec<Change>)> = Vec::new();
        // Every table's parked entries are read before the write transaction
        // opens: a pool read while `book` holds the write lock may need a new
        // connection, whose setup pragmas then wait out the busy timeout
        // behind `book` ("database is locked").
        let mut pending: Vec<(Attached, &str, Vec<ParkedEntry>)> = Vec::new();
        for &table in tables {
            let attached = self.tables.lock().get(table).cloned();
            let Some(attached) = attached else { continue };
            // Arrival order (`parked` keeps its rowid; INSERT OR IGNORE never
            // moves an entry), so a change relayed from one origin lands before
            // a later one from another that builds on it.
            let parked: Vec<ParkedEntry> = sqlx::query_as(
                "SELECT origin, seq, changes FROM parked WHERE tbl = ? ORDER BY rowid",
            )
            .bind(table)
            .fetch_all(self.store.pool())
            .await?;
            if !parked.is_empty() {
                pending.push((attached, table, parked));
            }
        }
        for (attached, table, parked) in pending {
            if book.is_none() {
                book = Some(self.store.pool().begin_with("BEGIN IMMEDIATE").await?);
            }
            let tx = book.as_mut().expect("opened above");
            let mut blocked: Option<String> = None;
            for (origin, seq, bytes) in parked {
                if blocked.as_deref() == Some(origin.as_str()) {
                    continue;
                }
                let done = match postcard::from_bytes::<Vec<Change>>(&bytes) {
                    Err(e) => {
                        tracing::warn!(
                            "replica: parked {origin}#{seq} {table} cannot be read ({e}); dropped"
                        );
                        true
                    }
                    Ok(changes) => {
                        let mut rows: BTreeMap<&str, Vec<&Change>> = BTreeMap::new();
                        for c in &changes {
                            rows.entry(c.pk.as_str()).or_default().push(c);
                        }
                        let peer = crate::PeerId(origin.clone());
                        match self
                            .apply_table_saved(
                                tx,
                                &attached,
                                &peer,
                                table,
                                &rows,
                                None,
                                &mut skipped_insert,
                            )
                            .await?
                        {
                            Ok(lost) => {
                                tracing::info!("replica: parked {origin}#{seq} {table} applied");
                                reannounce.extend(
                                    lost.into_iter()
                                        .map(|pk| (attached.clone(), table.to_owned(), pk)),
                                );
                                drop(rows);
                                landed.push((origin.clone(), changes));
                                true
                            }
                            Err(e) => {
                                tracing::debug!(
                                    "replica: parked {origin}#{seq} {table} still fails: {e:#}"
                                );
                                blocked = Some(origin.clone());
                                false
                            }
                        }
                    }
                };
                if done {
                    sqlx::query("DELETE FROM parked WHERE origin = ? AND seq = ? AND tbl = ?")
                        .bind(&origin)
                        .bind(seq)
                        .bind(table)
                        .execute(&mut **tx)
                        .await?;
                }
            }
        }
        if let Some(book) = book {
            book.commit().await?;
        }
        for (origin, changes) in landed {
            self.publish_landed(&origin, changes);
        }
        Ok((reannounce, skipped_insert))
    }

    /// 254 P5 F3: `changes` that landed late (a parked entry, a stash replay)
    /// on the feed, as `apply_repair_locked` publishes repairs: `seq` 0, which
    /// live sync streams do not relay. `origin` is the parked entry's; a
    /// repair's synthetic origin is replaced by the writer's.
    pub(crate) fn publish_landed(&self, origin: &str, changes: Vec<Change>) {
        if changes.is_empty() {
            return;
        }
        let origin = if origin == REPAIR_ORIGIN {
            changes
                .first()
                .map(|c| c.hlc.origin.clone())
                .filter(|o| *o != self.origin)
                .unwrap_or_else(|| crate::PeerId(REPAIR_ORIGIN.into()))
        } else {
            crate::PeerId(origin.to_owned())
        };
        let _ = self.feed.send(ChangeBatch {
            origin,
            seq: 0,
            changes,
        });
    }

    /// The row as it stands, one change per column with the clock it holds;
    /// a column without a shadow clock ships under `unclocked` — the stamp
    /// the caller just wrote (the announce), else [`Hlc::stand_in`]: such a
    /// column was written by no replicated write (a trigger's stand-in), and
    /// the row's `hlc`, raised by a later partial update, is not its stamp.
    pub(crate) async fn row_as_changes(
        &self,
        attached: &Attached,
        table: &str,
        pk: &str,
        unclocked: &Hlc,
    ) -> anyhow::Result<Vec<Change>> {
        let cols = attached
            .info
            .columns
            .iter()
            .map(|c| quote(c))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT {cols}, \"hlc\" FROM {} WHERE {} = ?",
            quote(table),
            quote(&attached.info.pk)
        );
        let Some(row) = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(pk)
            .fetch_optional(&attached.pool)
            .await?
        else {
            return Ok(Vec::new());
        };
        let mut conn = self.store.pool().acquire().await?;
        let clocks = store::col_clocks(&mut conn, table, pk).await?;
        let stand_in = Hlc::stand_in();
        let mut out = Vec::with_capacity(attached.info.columns.len());
        for (i, col) in attached.info.columns.iter().enumerate() {
            let hlc = clocks
                .get(col)
                .filter(|h| **h != stand_in || unclocked.wall_ms == 0)
                .unwrap_or(unclocked)
                .clone();
            let value = Val::from_row(&row, i)?.encode();
            out.push(Change {
                table: table.to_owned(),
                pk: pk.to_owned(),
                column: Some(col.clone()),
                value,
                hlc,
                deleted: false,
            });
        }
        Ok(out)
    }

    /// Every live row of every attached table as whole-row changes (each column under the clock
    /// it holds) plus every tombstone, emitted as one batch of this origin: the stage-1 "snapshot"
    /// (68 §6 decision 7) for a peer whose catch-up point lies below what the outbox still holds —
    /// a newcomer, or an engine away long enough for the prune to pass it. Peers that already hold
    /// the state apply it as a no-op (same clocks). `None` when there is nothing to send.
    // ponytail: one batch of the whole state to every connected peer per newcomer; chunk it when a
    // table outgrows the frame.
    pub(crate) async fn snapshot_batch(&self) -> anyhow::Result<Option<ChangeBatch>> {
        let _guard = self.write_lock.lock().await;
        let attached: Vec<(String, Attached)> = self
            .tables
            .lock()
            .iter()
            .map(|(t, a)| (t.clone(), a.clone()))
            .collect();
        let mut changes = Vec::new();
        let mut book_conn = self.store.pool().acquire().await?;
        for (table, a) in &attached {
            if a.info.columns.is_empty() {
                continue;
            }
            let pk_col = quote(&a.info.pk);
            let tbl = quote(table);
            let cols = a
                .info
                .columns
                .iter()
                .map(|c| quote(c))
                .collect::<Vec<_>>()
                .join(", ");
            let pks: Vec<(String,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT CAST({pk_col} AS TEXT) FROM {tbl}"
            )))
            .fetch_all(&a.pool)
            .await?;
            let unclocked = Hlc::stand_in();
            let total_chunks = pks.len().div_ceil(SNAPSHOT_CHUNK_ROWS);
            for (chunk_idx, chunk) in pks.chunks(SNAPSHOT_CHUNK_ROWS).enumerate() {
                let marks = vec!["?"; chunk.len()].join(", ");
                let row_sql = format!(
                    "SELECT CAST({pk_col} AS TEXT), {cols} FROM {tbl} WHERE {pk_col} IN ({marks})"
                );
                let mut row_q = sqlx::query(sqlx::AssertSqlSafe(row_sql));
                for (pk,) in chunk {
                    row_q = row_q.bind(pk);
                }
                let rows = row_q.fetch_all(&a.pool).await?;

                let clock_sql = format!(
                    "SELECT pk, column_name, hlc FROM col_clock WHERE table_name = ? AND pk IN ({marks})"
                );
                let mut clock_q = sqlx::query(sqlx::AssertSqlSafe(clock_sql)).bind(table);
                for (pk,) in chunk {
                    clock_q = clock_q.bind(pk);
                }
                let clock_rows = clock_q.fetch_all(&mut *book_conn).await?;
                let mut clocks_by_pk: HashMap<String, HashMap<String, Hlc>> =
                    HashMap::with_capacity(chunk.len());
                for r in clock_rows {
                    let pk: String = r.get(0);
                    let col: String = r.get(1);
                    if let Some(hlc) = Hlc::parse(r.get::<&str, _>(2)) {
                        clocks_by_pk.entry(pk).or_default().insert(col, hlc);
                    }
                }

                for row in rows {
                    let pk: String = row.get(0);
                    let clocks = clocks_by_pk.get(&pk);
                    for (i, col) in a.info.columns.iter().enumerate() {
                        let hlc = clocks
                            .and_then(|m| m.get(col))
                            .unwrap_or(&unclocked)
                            .clone();
                        let value = Val::from_row(&row, i + 1)?.encode();
                        changes.push(Change {
                            table: table.to_owned(),
                            pk: pk.clone(),
                            column: Some(col.clone()),
                            value,
                            hlc,
                            deleted: false,
                        });
                    }
                }
                if chunk_idx + 1 < total_chunks {
                    tokio::task::yield_now().await;
                }
            }
        }
        drop(book_conn);
        let tombs: Vec<(String, String, String)> =
            sqlx::query_as("SELECT table_name, pk, hlc FROM tombstone")
                .fetch_all(self.store.pool())
                .await?;
        for (table, pk, hlc) in tombs {
            let Some(hlc) = Hlc::parse(&hlc) else {
                continue;
            };
            changes.push(Change {
                table,
                pk,
                column: None,
                value: None,
                hlc,
                deleted: true,
            });
        }
        if changes.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.emit_locked(changes).await?))
    }

    /// Delete orphaned `col_clock` rows for `tables`: any `(table, pk)` in
    /// `col_clock` whose `pk` is absent from the live attached table, has no
    /// row in `tombstone`, and has no pending entry in `_replica_log`.
    /// Never inserts or modifies tombstones; runs in bounded batches of
    /// [`ORPHAN_CLOCK_BATCH`] primary keys. Caller holds `write_lock`.
    pub(crate) async fn prune_orphan_col_clocks_locked(
        &self,
        tables: &[&str],
    ) -> anyhow::Result<u64> {
        let mut pruned_total = 0u64;
        for &table in tables {
            let attached = self.tables.lock().get(table).cloned();
            let Some(attached) = attached else { continue };
            let mut cursor: Option<String> = None;
            loop {
                let (pruned, next) = self
                    .prune_orphan_chunk_locked(&attached, table, cursor.as_deref())
                    .await?;
                pruned_total += pruned;
                let Some(next) = next else { break };
                cursor = Some(next);
                tokio::task::yield_now().await;
            }
        }
        Ok(pruned_total)
    }

    /// One batch of [`Self::prune_orphan_col_clocks_locked`]: the next
    /// [`ORPHAN_CLOCK_BATCH`] clocked pks of `table` after `after`, rechecked
    /// against the live table and `_replica_log` now. Returns the rows deleted
    /// and the cursor of the next batch (`None` = done). Caller holds `write_lock`.
    pub(crate) async fn prune_orphan_chunk_locked(
        &self,
        attached: &Attached,
        table: &str,
        after: Option<&str>,
    ) -> anyhow::Result<(u64, Option<String>)> {
        let pk_col = quote(&attached.info.pk);
        let tbl = quote(table);
        let pks: Vec<(String,)> = match after {
            None => {
                sqlx::query_as(
                    "SELECT DISTINCT c.pk FROM col_clock c \
                     WHERE c.table_name = ?1 \
                       AND NOT EXISTS ( \
                           SELECT 1 FROM tombstone t \
                           WHERE t.table_name = c.table_name AND t.pk = c.pk \
                       ) \
                     ORDER BY c.pk \
                     LIMIT ?2",
                )
                .bind(table)
                .bind(ORPHAN_CLOCK_BATCH as i64)
                .fetch_all(self.store.pool())
                .await?
            }
            Some(after) => {
                sqlx::query_as(
                    "SELECT DISTINCT c.pk FROM col_clock c \
                     WHERE c.table_name = ?1 \
                       AND c.pk > ?2 \
                       AND NOT EXISTS ( \
                           SELECT 1 FROM tombstone t \
                           WHERE t.table_name = c.table_name AND t.pk = c.pk \
                       ) \
                     ORDER BY c.pk \
                     LIMIT ?3",
                )
                .bind(table)
                .bind(after)
                .bind(ORPHAN_CLOCK_BATCH as i64)
                .fetch_all(self.store.pool())
                .await?
            }
        };
        if pks.is_empty() {
            return Ok((0, None));
        }
        let batch_len = pks.len();
        let next = pks.last().map(|(pk,)| pk.clone());

        let marks = vec!["?"; batch_len].join(", ");
        let live_sql =
            format!("SELECT CAST({pk_col} AS TEXT) FROM {tbl} WHERE {pk_col} IN ({marks})");
        let mut live_q = sqlx::query_as::<_, (String,)>(sqlx::AssertSqlSafe(live_sql));
        for (pk,) in &pks {
            live_q = live_q.bind(pk);
        }
        let live: HashSet<String> = live_q
            .fetch_all(&attached.pool)
            .await?
            .into_iter()
            .map(|(pk,)| pk)
            .collect();

        let mut orphans: Vec<&str> = pks
            .iter()
            .map(|(pk,)| pk.as_str())
            .filter(|pk| !live.contains(*pk))
            .collect();

        if !orphans.is_empty() {
            // Skip PKs with pending local writes/deletes in `_replica_log`
            // so an uncaptured local delete still becomes a tombstone on
            // capture rather than having its clock silently dropped here.
            let orphan_marks = vec!["?"; orphans.len()].join(", ");
            let pending_sql = format!(
                "SELECT DISTINCT pk FROM _replica_log WHERE tbl = ? AND pk IN ({orphan_marks})"
            );
            let mut pending_q =
                sqlx::query_as::<_, (String,)>(sqlx::AssertSqlSafe(pending_sql)).bind(table);
            for pk in &orphans {
                pending_q = pending_q.bind(*pk);
            }
            let pending: HashSet<String> = pending_q
                .fetch_all(&attached.pool)
                .await?
                .into_iter()
                .map(|(pk,)| pk)
                .collect();
            if !pending.is_empty() {
                orphans.retain(|pk| !pending.contains(*pk));
            }
        }

        let mut deleted = 0;
        if !orphans.is_empty() {
            let del_marks = vec!["?"; orphans.len()].join(", ");
            let del_sql = format!(
                "DELETE FROM col_clock \
                 WHERE table_name = ? \
                   AND pk IN ({del_marks}) \
                   AND NOT EXISTS ( \
                       SELECT 1 FROM tombstone t \
                       WHERE t.table_name = col_clock.table_name AND t.pk = col_clock.pk \
                   )"
            );
            let mut tx = self.store.pool().begin_with("BEGIN IMMEDIATE").await?;
            let mut del_q = sqlx::query(sqlx::AssertSqlSafe(del_sql)).bind(table);
            for pk in &orphans {
                del_q = del_q.bind(*pk);
            }
            deleted = del_q.execute(&mut *tx).await?.rows_affected();
            tx.commit().await?;
            if deleted > 0 {
                tracing::info!(
                    "replica: pruned {deleted} orphaned col_clock row(s) for {table} ({} missing pk(s))",
                    orphans.len()
                );
            }
        }
        let next = if batch_len < ORPHAN_CLOCK_BATCH {
            None
        } else {
            next
        };
        Ok((deleted, next))
    }

    /// Prune orphaned `col_clock` rows across every currently attached table.
    pub(crate) async fn prune_orphan_col_clocks_for_attached(&self) -> anyhow::Result<u64> {
        let _guard = self.write_lock.lock().await;
        let attached_names: Vec<String> = self.tables.lock().keys().cloned().collect();
        if attached_names.is_empty() {
            return Ok(0);
        }
        let refs: Vec<&str> = attached_names.iter().map(String::as_str).collect();
        self.prune_orphan_col_clocks_locked(&refs).await
    }

    /// Idempotently backfill missing `col_clock` rows with [`Hlc::stand_in`]
    /// for every existing live row in `tables` (skipping tombstoned keys) so
    /// rows that predate `attach` on plugins not calling `announce_unstamped`
    /// participate in `theuth/records/2` Negentropy reconciliation.
    /// Caller holds `write_lock`.
    pub(crate) async fn backfill_col_clocks_locked(&self, tables: &[&str]) -> anyhow::Result<u64> {
        let mut inserted = 0u64;
        for &table in tables {
            let attached = self.tables.lock().get(table).cloned();
            let Some(attached) = attached else { continue };
            let pks = self.backfill_candidates(&attached, table).await?;
            for chunk in pks.chunks(crate::engine::SETTLE_CHUNK) {
                inserted += self.backfill_pks_locked(&attached, table, chunk).await?;
            }
        }
        Ok(inserted)
    }

    /// The pks of `table` a backfill visits (every live row; none for a
    /// table without data columns). No lock needed: each chunk rechecks.
    pub(crate) async fn backfill_candidates(
        &self,
        attached: &Attached,
        table: &str,
    ) -> anyhow::Result<Vec<String>> {
        if attached.info.columns.is_empty() {
            return Ok(Vec::new());
        }
        let pks: Vec<(String,)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT CAST({} AS TEXT) FROM {}",
            quote(&attached.info.pk),
            quote(table)
        )))
        .fetch_all(&attached.pool)
        .await?;
        Ok(pks.into_iter().map(|(pk,)| pk).collect())
    }

    /// Backfill the stand-in clocks of `pks` of `table` still live now, in
    /// one transaction: `INSERT OR IGNORE`, never over a clock, never for a
    /// tombstoned pk. Caller holds `write_lock`.
    pub(crate) async fn backfill_pks_locked(
        &self,
        attached: &Attached,
        table: &str,
        pks: &[String],
    ) -> anyhow::Result<u64> {
        if pks.is_empty() || attached.info.columns.is_empty() {
            return Ok(0);
        }
        let pk_col = quote(&attached.info.pk);
        let marks = vec!["?"; pks.len()].join(", ");
        let live_sql = format!(
            "SELECT CAST({pk_col} AS TEXT) FROM {} WHERE {pk_col} IN ({marks})",
            quote(table)
        );
        let mut live_q = sqlx::query_as::<_, (String,)>(sqlx::AssertSqlSafe(live_sql));
        for pk in pks {
            live_q = live_q.bind(pk);
        }
        let live: Vec<(String,)> = live_q.fetch_all(&attached.pool).await?;
        if live.is_empty() {
            return Ok(0);
        }
        let stand_in = Hlc::stand_in().to_text();
        let mut inserted = 0u64;
        let mut tx = self.store.pool().begin_with("BEGIN IMMEDIATE").await?;
        for (pk,) in &live {
            for col in &attached.info.columns {
                inserted += sqlx::query(
                    "INSERT OR IGNORE INTO col_clock (table_name, pk, column_name, hlc) \
                     SELECT ?1, ?2, ?3, ?4 \
                     WHERE NOT EXISTS ( \
                         SELECT 1 FROM tombstone WHERE table_name = ?1 AND pk = ?2 \
                     )",
                )
                .bind(table)
                .bind(pk)
                .bind(col)
                .bind(&stand_in)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            }
        }
        tx.commit().await?;
        Ok(inserted)
    }
}

/// One table of a batch applied in bounded transactions of at most
/// [`APPLY_CHUNK_ROWS`] rows on the table's pool (shadow clocks into `book`),
/// yielding between chunks so large bursts do not starve single-writer pools;
/// returns the pks whose delete lost (to re-announce).
#[allow(clippy::too_many_arguments)]
async fn apply_table(
    attached: &Attached,
    table: &str,
    rows: &BTreeMap<&str, Vec<&Change>>,
    policies: &HashMap<String, Arc<dyn ColumnMerge>>,
    book: &mut sqlx::SqliteConnection,
    skipped: &mut Vec<String>,
    skipped_insert: &mut bool,
    now: u64,
    stashed: &mut bool,
    mut won: Option<&mut Vec<Change>>,
) -> anyhow::Result<Vec<String>> {
    let entries: Vec<(&str, &Vec<&Change>)> = rows.iter().map(|(pk, cs)| (*pk, cs)).collect();
    let mut lost = Vec::new();
    let total_chunks = entries.len().div_ceil(APPLY_CHUNK_ROWS);
    for (chunk_idx, chunk) in entries.chunks(APPLY_CHUNK_ROWS).enumerate() {
        let mut tx = attached.pool.begin_with("BEGIN IMMEDIATE").await?;
        let base_seq: i64 = sqlx::query("SELECT COALESCE(MAX(seq), 0) FROM _replica_log")
            .fetch_one(&mut *tx)
            .await?
            .get(0);
        for &(pk, changes) in chunk {
            if apply_row(
                attached,
                table,
                pk,
                changes,
                policies,
                &mut tx,
                book,
                skipped,
                skipped_insert,
                now,
                stashed,
                won.as_deref_mut(),
            )
            .await
            .with_context(|| format!("pk {pk}"))?
            {
                lost.push(pk.to_owned());
            }
        }
        // 180: a local trigger may have written other rows as a side effect (the
        // agent's parent stand-in for a child applied before its parent). They
        // carry their writer's stamp in `hlc` but got no shadow clock; give them
        // that stamp, so a later partial update that raises the row's `hlc` can
        // never become the clock of a placeholder column.
        let side: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT tbl, pk, col, hlc FROM _replica_log WHERE seq > ? AND col IS NOT NULL AND hlc IS NOT NULL",
        )
        .bind(base_seq)
        .fetch_all(&mut *tx)
        .await?;
        for (tbl, pk, col, hlc) in side {
            if (tbl == table && rows.contains_key(pk.as_str())) || Hlc::parse(&hlc).is_none() {
                continue;
            }
            sqlx::query(
                "INSERT OR IGNORE INTO col_clock (table_name, pk, column_name, hlc) VALUES (?, ?, ?, ?)",
            )
            .bind(&tbl)
            .bind(&pk)
            .bind(&col)
            .bind(&hlc)
            .execute(&mut *book)
            .await?;
        }
        // The writes above fired the capture triggers: they are not local writes.
        sqlx::query("DELETE FROM _replica_log WHERE seq > ?")
            .bind(base_seq)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if chunk_idx + 1 < total_chunks {
            tokio::task::yield_now().await;
        }
    }
    Ok(lost)
}

/// LWW for one row: walk its changes in order against the tombstone and the
/// column clocks; delete when the delete is newer than every column, write
/// the winning columns in one upsert. Returns whether a delete in `changes`
/// lost to a newer column here (the caller re-announces the row).
///
/// A change stamped at wall-clock zero (a stand-in, an unclocked column
/// re-announced, a `mesh_meta` default) only fills when the local column is
/// unclocked (no shadow clock, or backfilled with [`Hlc::stand_in`]): it lands
/// only where the local value is absent or NULL. An unclocked local value
/// predates replication (written before the attach), and no peer's placeholder
/// may replace it. When the local column already holds an explicit stamp
/// (including a non-stand-in wall-zero default such as `mesh_meta`'s
/// age-ranked default), normal HLC LWW comparison applies so the higher stamp
/// wins in both orders.
#[allow(clippy::too_many_arguments)]
async fn apply_row(
    attached: &Attached,
    table: &str,
    pk: &str,
    changes: &[&Change],
    policies: &HashMap<String, Arc<dyn ColumnMerge>>,
    tx: &mut sqlx::SqliteConnection,
    book: &mut sqlx::SqliteConnection,
    skipped: &mut Vec<String>,
    skipped_insert: &mut bool,
    now: u64,
    stashed: &mut bool,
    won: Option<&mut Vec<Change>>,
) -> anyhow::Result<bool> {
    let mut tomb = store::tombstone(book, table, pk).await?;
    let mut clocks = store::col_clocks(book, table, pk).await?;
    let mut winners: HashMap<&str, (&Change, Val)> = HashMap::new();
    let mut deleted = false;
    let mut lost_delete = false;
    // Columns non-NULL here, read on the first wall-zero change that needs it.
    let mut held: Option<HashSet<String>> = None;
    let stand_in = Hlc::stand_in();

    // A live write newer than the tombstone voids it for the whole group, so
    // the rest of a re-announced row lands too.
    if let Some(t) = &tomb
        && changes.iter().any(|c| !c.deleted && c.hlc > *t)
    {
        tomb = None;
    }

    for c in changes {
        if c.deleted {
            let newest = clocks
                .values()
                .chain(winners.values().map(|w| &w.0.hlc))
                .max()
                .cloned();
            let beats_row = newest.is_none_or(|n| c.hlc > n);
            let beats_tomb = tomb.as_ref().is_none_or(|t| c.hlc > *t);
            if beats_row && beats_tomb {
                winners.clear();
                clocks.clear();
                tomb = Some(c.hlc.clone());
                deleted = true;
            } else if !beats_row {
                lost_delete = true;
            }
            continue;
        }
        let Some(col) = c.column.as_deref() else {
            continue; // whole-row without a tombstone: not produced by capture
        };
        if !attached.info.columns.iter().any(|k| k == col) {
            if tomb.as_ref().is_none_or(|t| c.hlc > *t) {
                store::stash_put(book, table, pk, col, &c.hlc, c.value.as_deref(), now).await?;
                *stashed = true;
            }
            skipped.push(format!(
                "{table}.{col} is not a replicated column here (stashed)"
            ));
            continue;
        }
        if tomb.as_ref().is_some_and(|t| *t >= c.hlc) {
            continue;
        }
        let local_clock = clocks.get(col);
        let local_unclocked = local_clock.is_none_or(|k| *k == stand_in);
        if c.hlc.wall_ms == 0 && local_unclocked {
            if held.is_none() {
                held = Some(non_null_columns(attached, table, pk, tx).await?);
            }
            if held.as_ref().is_some_and(|h| h.contains(col)) {
                continue;
            }
            if c.value.is_none() && local_clock.is_some_and(|k| *k >= c.hlc) {
                continue;
            }
            if c.value.is_some()
                && c.hlc == stand_in
                && let Some(h) = held.as_mut()
            {
                h.insert(col.to_owned());
            }
        } else if let Some(policy) = policies.get(col)
            && let Some(local_hlc) = local_clock.filter(|k| **k != stand_in)
        {
            if *local_hlc == c.hlc {
                continue;
            }
            let incoming_val = Val::decode(c.value.as_deref())?;
            let local_val = match winners.get(col) {
                Some((_, v)) => Some(v.clone()),
                None => read_column_value(attached, table, pk, col, tx).await?,
            };
            if let Some(local_val) = local_val {
                let mut context: HashMap<&str, Val> = HashMap::new();
                for &ctx_col in policy.context_columns() {
                    if !attached.info.columns.iter().any(|k| k == ctx_col) {
                        continue;
                    }
                    let mut best: Option<(Hlc, Val)> = match winners.get(ctx_col) {
                        Some((w_ch, w_val)) => Some((w_ch.hlc.clone(), w_val.clone())),
                        None => read_column_value(attached, table, pk, ctx_col, tx)
                            .await?
                            .map(|v| {
                                let clk =
                                    clocks.get(ctx_col).cloned().unwrap_or_else(Hlc::stand_in);
                                (clk, v)
                            }),
                    };
                    for ch in changes {
                        if ch.deleted || ch.column.as_deref() != Some(ctx_col) {
                            continue;
                        }
                        if tomb.as_ref().is_some_and(|t| *t >= ch.hlc) {
                            continue;
                        }
                        if best.as_ref().is_none_or(|(b_clk, _)| ch.hlc > *b_clk) {
                            best = Some((ch.hlc.clone(), Val::decode(ch.value.as_deref())?));
                        }
                    }
                    if let Some((_, v)) = best {
                        context.insert(ctx_col, v);
                    }
                }
                let ctx = ColumnMergeContext {
                    local_value: &local_val,
                    local_hlc,
                    incoming_value: &incoming_val,
                    incoming_hlc: &c.hlc,
                    context: &context,
                };
                if !policy.wins(&ctx) {
                    continue;
                }
            }
            clocks.insert(col.to_owned(), c.hlc.clone());
            winners.insert(col, (*c, incoming_val));
            continue;
        } else if local_clock.is_some_and(|k| *k >= c.hlc) {
            continue;
        }
        clocks.insert(col.to_owned(), c.hlc.clone());
        winners.insert(col, (*c, Val::decode(c.value.as_deref())?));
    }

    if deleted {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {} WHERE {} = ?",
            quote(table),
            quote(&attached.info.pk)
        )))
        .bind(pk)
        .execute(&mut *tx)
        .await?;
        if let Some(t) = &tomb {
            store::bury(book, table, pk, t).await?;
        }
    }
    if winners.is_empty() {
        if deleted
            && let Some(t) = &tomb
            && let Some(out) = won
        {
            out.push(Change {
                table: table.to_owned(),
                pk: pk.to_owned(),
                column: None,
                value: None,
                hlc: t.clone(),
                deleted: true,
            });
        }
        return Ok(lost_delete);
    }

    let row_hlc = winners
        .values()
        .map(|w| &w.0.hlc)
        .max()
        .expect("non-empty")
        .to_text();
    let cols: Vec<&str> = attached
        .info
        .columns
        .iter()
        .map(String::as_str)
        .filter(|c| winners.contains_key(c))
        .collect();
    // UPDATE first, INSERT when the row is absent: SQLite checks NOT NULL before the conflict
    // target, so `INSERT … ON CONFLICT DO UPDATE` with a subset of the columns failed on every
    // table with a NOT NULL column whenever the row already existed here (69 smoke: docs,
    // cost_owners, availability, vault, engine_stats — no remote column write ever landed).
    let (t, pk_col) = (quote(table), quote(&attached.info.pk));
    let sets: Vec<String> = cols.iter().map(|c| format!("{} = ?", quote(c))).collect();
    let update = format!(
        "UPDATE {t} SET {sets}, \"hlc\" = max(coalesce(\"hlc\", ''), ?) WHERE {pk_col} = ?",
        sets = sets.join(", "),
    );
    let mut q = sqlx::query(sqlx::AssertSqlSafe(update));
    for c in &cols {
        q = winners[c].1.clone().bind(q);
    }
    let updated = q
        .bind(&row_hlc)
        .bind(pk)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if updated == 0 {
        let insert = format!(
            "INSERT INTO {t} ({pk_col}, {cols}, \"hlc\") VALUES (?, {marks}, ?)",
            cols = cols.iter().map(|c| quote(c)).collect::<Vec<_>>().join(", "),
            marks = vec!["?"; cols.len()].join(", "),
        );
        let mut q = sqlx::query(sqlx::AssertSqlSafe(insert)).bind(pk);
        for c in &cols {
            q = winners[c].1.clone().bind(q);
        }
        if let Err(e) = q.bind(&row_hlc).execute(&mut *tx).await {
            // A partial row for a pk this engine lacks (e.g., a NOT NULL column
            // was omitted because the row's insert is still in flight from
            // another engine or fell below a pruned outbox). The column clocks
            // stay unset so the row remains absent from our Negentropy set; we
            // mark `skipped_insert` so the caller triggers a rate-limited
            // `theuth/records/2` resync (which delivers the full row atomically
            // via `reconcile_stream`). Note: on legacy `theuth/records/1`,
            // committing this batch advances the peer's version vector, so the
            // Hello gap snapshot will not recover it once past the outbox floor.
            if deleted
                && let Some(t) = &tomb
                && let Some(out) = won
            {
                out.push(Change {
                    table: table.to_owned(),
                    pk: pk.to_owned(),
                    column: None,
                    value: None,
                    hlc: t.clone(),
                    deleted: true,
                });
            }
            *skipped_insert = true;
            skipped.push(format!("pk {pk}: {e}"));
            return Ok(lost_delete);
        }
    }
    for (col, (change, _)) in &winners {
        store::set_col_clock(book, table, pk, col, &change.hlc).await?;
    }
    if !deleted {
        store::unbury(book, table, pk).await?;
    }
    if let Some(out) = won {
        for &col in &cols {
            out.push(winners[col].0.clone());
        }
    }
    Ok(lost_delete)
}

/// Read a single column value of row `pk` (`None` when the row does not exist).
async fn read_column_value(
    attached: &Attached,
    table: &str,
    pk: &str,
    col: &str,
    tx: &mut sqlx::SqliteConnection,
) -> anyhow::Result<Option<Val>> {
    let sql = format!(
        "SELECT {} FROM {} WHERE {} = ?",
        quote(col),
        quote(table),
        quote(&attached.info.pk)
    );
    let Some(row) = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(pk)
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(Val::from_row(&row, 0)?))
}

/// The replicated columns of row `pk` holding a non-NULL value (empty when the
/// row is absent).
async fn non_null_columns(
    attached: &Attached,
    table: &str,
    pk: &str,
    tx: &mut sqlx::SqliteConnection,
) -> anyhow::Result<HashSet<String>> {
    let cols = &attached.info.columns;
    let tests = cols
        .iter()
        .map(|c| format!("{} IS NOT NULL", quote(c)))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {tests} FROM {} WHERE {} = ?",
        quote(table),
        quote(&attached.info.pk)
    );
    let Some(row) = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(pk)
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(HashSet::new());
    };
    let mut out = HashSet::new();
    for (i, c) in cols.iter().enumerate() {
        if row.try_get::<bool, _>(i)? {
            out.insert(c.clone());
        }
    }
    Ok(out)
}

/// Synthetic origin used for repair changes parked in `parked` or `skewed`.
pub(crate) const REPAIR_ORIGIN: &str = "__repair__";

impl Engine {
    /// Apply repair changes received during `theuth/records/2` range-based set
    /// reconciliation. Uses the normal per-column LWW and tombstone rules,
    /// without `has_batch` or `outbox` bookkeeping (repair frames are not
    /// origin/seq batches).
    ///
    /// Changes whose `hlc.wall_ms > now + MAX_SKEW` are partitioned out and
    /// parked in `skewed` (incrementing `counters.skewed` and logging via
    /// `warn_skew`) without advancing the local clock; only in-bounds changes
    /// are applied and observed.
    pub async fn apply_repair(&self, changes: &[Change]) -> anyhow::Result<()> {
        self.apply_repair_from(changes, None).await
    }

    /// Like [`Self::apply_repair`], recording the peer `source` that sent the
    /// repair so winning changes are propagated to other connected peers
    /// without echoing back to `source`.
    pub(crate) async fn apply_repair_from(
        &self,
        changes: &[Change],
        source: Option<&crate::PeerId>,
    ) -> anyhow::Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let (outcome, skewed_skipped) = {
            let _guard = self.write_lock.lock().await;
            let skewed_skipped = match self.retry_skewed_locked_except(None).await {
                Ok((_, skipped)) => skipped,
                Err(e) => {
                    tracing::warn!("replica: retry skewed: {e:#}");
                    false
                }
            };
            let outcome = self.apply_repair_locked(changes, source).await?;
            (outcome, skewed_skipped)
        };
        if outcome.skipped_insert {
            self.resync_v2_peers(source);
        } else if skewed_skipped {
            self.resync_v2_peers(None);
        }
        Ok(())
    }

    /// Core `apply_repair` body; caller holds `write_lock`.
    async fn apply_repair_locked(
        &self,
        changes: &[Change],
        source: Option<&crate::PeerId>,
    ) -> anyhow::Result<ApplyOutcome> {
        if changes.is_empty() {
            return Ok(ApplyOutcome::default());
        }
        let now = self.now_ms();
        let max_allowed = now.saturating_add(self.max_skew_ms());
        let mut in_bounds: Vec<Change> = Vec::with_capacity(changes.len());
        let mut future_skewed: Vec<Change> = Vec::new();
        for c in changes {
            if c.hlc.wall_ms > max_allowed {
                future_skewed.push(c.clone());
            } else {
                in_bounds.push(c.clone());
            }
        }

        let repair_origin = crate::PeerId(REPAIR_ORIGIN.into());
        if !future_skewed.is_empty() {
            let max_wall = future_skewed
                .iter()
                .map(|c| c.hlc.wall_ms)
                .max()
                .unwrap_or(0);
            let synthetic = ChangeBatch {
                origin: repair_origin.clone(),
                seq: self.next_repair_seq(),
                changes: future_skewed,
            };
            self.park_skewed(&synthetic, max_wall, now).await?;
        }
        if in_bounds.is_empty() {
            return Ok(ApplyOutcome::default());
        }

        let mut by_table: BTreeMap<&str, BTreeMap<&str, Vec<&Change>>> = BTreeMap::new();
        for c in &in_bounds {
            by_table
                .entry(c.table.as_str())
                .or_default()
                .entry(c.pk.as_str())
                .or_default()
                .push(c);
        }

        // Stamp any pending local writes on touched tables before applying
        // incoming repair changes so stale log rows never overtake them.
        for table in by_table.keys() {
            let attached = self.tables.lock().get(*table).cloned();
            if let Some(attached) = attached {
                while self
                    .capture_locked(&attached.pool, &[(*table).to_owned()])
                    .await?
                    .is_some()
                {}
            }
        }
        for c in &in_bounds {
            self.clock.observe_at(&c.hlc, now);
        }

        let mut won: Vec<Change> = Vec::new();
        let mut reannounce: Vec<(Attached, String, String)> = Vec::new();
        let mut parked: Vec<String> = Vec::new();
        let mut skipped_insert = false;
        let mut book = self.store.pool().begin_with("BEGIN IMMEDIATE").await?;
        for (table, rows) in &by_table {
            // 254 P5: a table still settling (`attach_deferred`) parks like an unattached one.
            let attached = self.settled(table);
            let Some(attached) = attached else {
                let tbl_changes: Vec<&Change> = rows.values().flatten().copied().collect();
                let synthetic = ChangeBatch {
                    origin: repair_origin.clone(),
                    seq: self.next_repair_seq(),
                    changes: Vec::new(),
                };
                self.park(&mut book, &synthetic, table, &tbl_changes, UNATTACHED_MAX)
                    .await?;
                crate::sync::await_attach(table);
                parked.push((*table).to_owned());
                self.note(
                    &repair_origin,
                    table,
                    format_args!(
                        "repair touches unattached table {table}; parked until it attaches"
                    ),
                );
                continue;
            };
            match self
                .apply_table_saved(
                    &mut book,
                    &attached,
                    &repair_origin,
                    table,
                    rows,
                    Some(&mut won),
                    &mut skipped_insert,
                )
                .await?
            {
                Ok(lost) => reannounce.extend(
                    lost.into_iter()
                        .map(|pk| (attached.clone(), (*table).to_owned(), pk)),
                ),
                Err(e) => {
                    let tbl_changes: Vec<&Change> = rows.values().flatten().copied().collect();
                    let synthetic = ChangeBatch {
                        origin: repair_origin.clone(),
                        seq: self.next_repair_seq(),
                        changes: Vec::new(),
                    };
                    self.park(&mut book, &synthetic, table, &tbl_changes, PARKED_MAX)
                        .await?;
                    parked.push((*table).to_owned());
                    self.note(
                        &repair_origin,
                        table,
                        format_args!("repair table {table}: {e:#}; parked for retry"),
                    );
                }
            }
        }
        let (wall, counter) = self.clock.snapshot();
        store::save_clock(&mut *book, wall, counter).await?;
        book.commit().await?;

        self.count_applied(&in_bounds);
        let touched_owned: Vec<String> = by_table
            .keys()
            .filter(|t| !parked.iter().any(|p| p == **t))
            .map(|t| (*t).to_owned())
            .collect();
        drop(by_table);

        // Notify local feed subscribers (e.g. file mirror projection) with seq=0;
        // live sync streams ignore seq=0 so repair changes are not re-broadcast as batches.
        let feed_origin = in_bounds
            .first()
            .map(|c| c.hlc.origin.clone())
            .filter(|o| *o != self.origin)
            .unwrap_or(repair_origin);
        let _ = self.feed.send(ChangeBatch {
            origin: feed_origin,
            seq: 0,
            changes: in_bounds,
        });

        // Relay winning repair changes to other connected peers (excluding `source`):
        // v2 peers receive chunked `TAG_REPAIR` frames; v1 peers receive them via
        // the outbox + `v1_repair_feed` path.
        if !won.is_empty() {
            self.push_repair_to_v2_peers(source, &won);
            self.emit_repair_outbox_locked(won).await?;
        }

        let touched: Vec<&str> = touched_owned.iter().map(String::as_str).collect();
        match self.retry_parked_locked(&touched).await {
            Ok((again, retry_skipped)) => {
                reannounce.extend(again);
                skipped_insert |= retry_skipped;
            }
            Err(e) => tracing::warn!("replica: retry parked {touched:?}: {e:#}"),
        }

        for (attached, table, pk) in reannounce {
            match self
                .row_as_changes(&attached, &table, &pk, &Hlc::stand_in())
                .await
            {
                Ok(changes) if !changes.is_empty() => {
                    self.emit_locked(changes).await?;
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("replica: re-announce {table} pk {pk}: {e:#}"),
            }
        }
        Ok(ApplyOutcome {
            applied: true,
            skipped_insert,
        })
    }
}
