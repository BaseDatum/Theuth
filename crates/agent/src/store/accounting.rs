//! Accounting ledger (design doc 51 §6.1–6.5): `cost_owners` lineage,
//! `model_calls` native attempts and `remote_meters` cumulative meters on the
//! session store's pool. Every mutation bumps the affected owner's revision
//! and every live ancestor's in the same transaction and hands them back so
//! the caller can publish `ModelUsageChanged`. `session_cost` reads only these
//! rows, never transcript state.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Weak};

use runtime::{SessionId, TurnId};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection};
use uuid::Uuid;

use super::Store;
use crate::cost::{
    CallId, CallKind, CallStatus, ChildCost, CostBucket, CostObservation, CostScope, Coverage,
    MeterUpdate, Money, Provenance, SessionCost, SpendDay, SpendOwner, SpendOwnerKind, SpendReport,
    add_by_currency,
};

/// Ancestry/subtree walks stop here: deeper is a cycle in persisted topology.
pub(super) const LINEAGE_MAX: i64 = 64;

/// Per-root in-memory budget reservations for calls in flight in this process.
///
/// Serializes the check-and-reserve critical section per root so concurrent
/// calls (e.g. parallel children or `asyncio.gather`) cannot all pass the tree
/// budget check before any `model_calls` row commits, and tracks each in-flight
/// call's reserved estimate until settlement (or drop/failure).
///
/// Scope: per-process only; children running on other mesh engines are not
/// coordinated here until their `model_calls` rows replicate.
#[derive(Default)]
pub(crate) struct TreeBudgetReservations {
    /// Per-root check+reserve serialization lock (never held across provider I/O).
    gates: parking_lot::Mutex<HashMap<SessionId, Weak<tokio::sync::Mutex<()>>>>,
    /// Active reservations keyed by `(root_id, currency)`.
    active: parking_lot::Mutex<HashMap<(SessionId, String), TreeReservedBucket>>,
}

#[derive(Default)]
struct TreeReservedBucket {
    /// Total reserved nanos across all in-flight calls in this process for `(root, currency)`.
    nanos: u64,
    /// Number of those calls whose `pending`/`dispatched` row is already committed in SQLite.
    /// Subtracted from SQLite's in-flight count so in-process calls are never double-counted
    /// while untracked DB rows (e.g. direct `reserve_call` or replicated rows) still count.
    committed_rows: u64,
    /// Number of live (unreleased) [`TreeReservationGuard`]s referencing this bucket.
    /// The bucket is removed only when `live_guards == 0` so a zero-estimate release
    /// cannot delete the bucket while another guard is between `reserve` and `mark_row_committed`.
    live_guards: u64,
}

impl TreeBudgetReservations {
    /// Per-root async mutex serializing the quick SQLite check + reservation step.
    pub(crate) fn gate(&self, root: SessionId) -> Arc<tokio::sync::Mutex<()>> {
        let mut gates = self.gates.lock();
        if let Some(arc) = gates.get(&root).and_then(Weak::upgrade) {
            return arc;
        }
        if gates.len() > 64 {
            gates.retain(|_, w| w.strong_count() > 0);
        }
        let arc = Arc::new(tokio::sync::Mutex::new(()));
        gates.insert(root, Arc::downgrade(&arc));
        arc
    }

    /// Snapshot `(reserved_nanos, committed_rows)` currently held in memory for `(root, currency)`.
    pub(crate) fn snapshot(&self, root: SessionId, currency: &str) -> (u64, u64) {
        let active = self.active.lock();
        active
            .get(&(root, currency.to_owned()))
            .map_or((0, 0), |b| (b.nanos, b.committed_rows))
    }

    /// Add an in-flight reservation for `(root, currency)`. Released when the
    /// returned guard is explicitly released or dropped.
    pub(crate) fn reserve(
        self: &Arc<Self>,
        root: SessionId,
        currency: String,
        nanos: u64,
    ) -> TreeReservationGuard {
        {
            let mut active = self.active.lock();
            let entry = active.entry((root, currency.clone())).or_default();
            entry.nanos = entry.nanos.saturating_add(nanos);
            entry.live_guards = entry.live_guards.saturating_add(1);
        }
        TreeReservationGuard {
            tracker: Arc::clone(self),
            root,
            currency,
            nanos,
            committed_row: false,
            released: false,
        }
    }
}

/// RAII guard for one in-flight call's tree budget reservation.
pub(crate) struct TreeReservationGuard {
    tracker: Arc<TreeBudgetReservations>,
    root: SessionId,
    currency: String,
    nanos: u64,
    committed_row: bool,
    released: bool,
}

impl TreeReservationGuard {
    /// Record that this call's `pending` row is now committed in `model_calls`.
    pub(crate) fn mark_row_committed(&mut self) {
        if !self.committed_row && !self.released {
            let mut active = self.tracker.active.lock();
            let entry = active
                .entry((self.root, self.currency.clone()))
                .or_default();
            entry.committed_rows = entry.committed_rows.saturating_add(1);
            self.committed_row = true;
        }
    }

    /// Release the reservation (idempotent; also called on `Drop`).
    pub(crate) fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let mut active = self.tracker.active.lock();
        let key = (self.root, self.currency.clone());
        if let Some(entry) = active.get_mut(&key) {
            entry.nanos = entry.nanos.saturating_sub(self.nanos);
            if self.committed_row {
                entry.committed_rows = entry.committed_rows.saturating_sub(1);
            }
            entry.live_guards = entry.live_guards.saturating_sub(1);
            if entry.live_guards == 0 {
                active.remove(&key);
            }
        }
    }
}

impl Drop for TreeReservationGuard {
    fn drop(&mut self) {
        self.release();
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn parse_id(s: &str) -> anyhow::Result<SessionId> {
    s.parse()
        .map_err(|e| anyhow::anyhow!("bad session id {s:?}: {e}"))
}

/// Bump `owner` and every live ancestor; returns `(owner, new revision)` for
/// each live row touched. A tombstoned `owner` is bumped too (a settlement
/// landing after a delete must still reach the cost cube, review 160-ENG #5)
/// but not returned; tombstoned ancestors are skipped, so a settlement on a
/// deleted child still invalidates its surviving ancestors.
pub(super) async fn bump_in(
    conn: &mut SqliteConnection,
    owner: &str,
) -> anyhow::Result<Vec<(SessionId, u64)>> {
    let rows: Vec<(String, i64, bool)> = sqlx::query_as(
        "WITH RECURSIVE up(id, parent_id, deleted_at, depth) AS (
             SELECT id, parent_id, deleted_at, 0 FROM cost_owners WHERE id = ?
             UNION ALL
             SELECT c.id, c.parent_id, c.deleted_at, up.depth + 1
             FROM cost_owners c JOIN up ON c.id = up.parent_id WHERE up.depth < ?
         )
         UPDATE cost_owners SET revision = revision + 1
         WHERE id IN (SELECT id FROM up WHERE deleted_at IS NULL OR depth = 0)
         RETURNING id, revision, deleted_at IS NOT NULL",
    )
    .bind(owner)
    .bind(LINEAGE_MAX)
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .filter(|(_, _, deleted)| !deleted)
        .map(|(id, rev, _)| Ok((parse_id(&id)?, u64::try_from(rev).unwrap_or(0))))
        .collect()
}

/// 180 D1a: the `hlc` of a ledger row this engine derived for an owner whose
/// real row has not replicated in (yet). It parses (`replica::Hlc::parse`)
/// and sorts below every real stamp, so under the record replica's
/// per-column last-writer-wins the stand-in never overwrites the owner's row
/// anywhere and the owner's row overwrites it wherever it lands.
pub(crate) const STAND_IN_HLC: &str = "0000000000000000-00000000-0";

/// Register `id` as an accounting owner under `parent` (idempotent). New
/// owners start `complete`; a parent without a ledger row gets a stand-in
/// derived from `sessions` first ([`ensure_owner_chain_in`]: a subagent
/// spawned in a taken session whose owner row has not replicated in).
pub(crate) async fn ensure_owner_in(
    conn: &mut SqliteConnection,
    id: SessionId,
    parent: Option<SessionId>,
) -> anyhow::Result<()> {
    let sid = id.to_string();
    let (root, parent) = match parent {
        None => (sid.clone(), None),
        Some(p) => {
            let p = p.to_string();
            ensure_owner_chain_in(conn, &p).await?;
            let root: Option<(String,)> =
                sqlx::query_as("SELECT root_id FROM cost_owners WHERE id = ?")
                    .bind(&p)
                    .fetch_optional(&mut *conn)
                    .await?;
            let Some((root,)) = root else {
                anyhow::bail!("parent {p} is not an accounting owner");
            };
            (root, Some(p))
        }
    };
    let inserted = sqlx::query(
        "INSERT OR IGNORE INTO cost_owners (id, root_id, parent_id, deleted_at, history_coverage, revision) \
         VALUES (?, ?, ?, NULL, ?, 0)",
    )
    .bind(&sid)
    .bind(&root)
    .bind(&parent)
    .bind(Coverage::Complete.as_str())
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if inserted > 0 && parent.is_some() {
        bump_in(conn, &sid).await?;
    }
    Ok(())
}

async fn root_of(conn: &mut SqliteConnection, id: &str) -> anyhow::Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT root_id FROM cost_owners WHERE id = ?")
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

/// 180 D1a: `owner`'s ledger row and every missing ancestor's, derived from
/// the replicated `sessions` rows root first (`INSERT OR IGNORE`, history
/// coverage `unknown`, [`STAND_IN_HLC`]). A parent with neither a `sessions`
/// nor a ledger row here ends the chain: its child becomes a root. No bump:
/// the stand-ins carry no money. `None`: `owner` has neither row, nothing
/// was written; `Some(n)`: `n` rows inserted (0 on the hot path, one indexed
/// lookup).
pub(crate) async fn ensure_owner_chain_in(
    conn: &mut SqliteConnection,
    owner: &str,
) -> anyhow::Result<Option<u64>> {
    if root_of(conn, owner).await?.is_some() {
        return Ok(Some(0));
    }
    let chain: Vec<(String, Option<String>)> = sqlx::query_as(
        "WITH RECURSIVE up(id, parent, depth) AS (
             SELECT id, parent, 0 FROM sessions WHERE id = ?
             UNION ALL
             SELECT s.id, s.parent, up.depth + 1
             FROM sessions s JOIN up ON s.id = up.parent WHERE up.depth < ?
         )
         SELECT id, parent FROM up ORDER BY depth DESC",
    )
    .bind(owner)
    .bind(LINEAGE_MAX)
    .fetch_all(&mut *conn)
    .await?;
    if chain.is_empty() {
        return Ok(None);
    }
    let mut inserted = 0;
    for (id, parent) in chain {
        let parent_root = match &parent {
            Some(p) => root_of(conn, p).await?,
            None => None,
        };
        let (root, parent) = match parent_root {
            Some(root) => (root, parent),
            None => (id.clone(), None),
        };
        inserted += sqlx::query(
            "INSERT OR IGNORE INTO cost_owners \
             (id, root_id, parent_id, deleted_at, history_coverage, revision, hlc) \
             VALUES (?, ?, ?, NULL, ?, 0, ?)",
        )
        .bind(&id)
        .bind(&root)
        .bind(&parent)
        .bind(Coverage::Unknown.as_str())
        .bind(STAND_IN_HLC)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    }
    Ok(Some(inserted))
}

/// What [`repair_owners_in`] wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnersRepaired {
    /// Stand-ins derived from `sessions` rows ([`ensure_owner_chain_in`]).
    pub derived: u64,
    /// Tombstoned roots for owners no `sessions` row describes.
    pub tombstoned: u64,
}

/// 180 D3, the boot repair: first a stand-in for every `sessions` row
/// without a ledger row (lineage root first), then a tombstoned root
/// (`deleted_at` set, `unknown` coverage, [`STAND_IN_HLC`]) for every other
/// id that `model_calls`, `remote_meters`, `remote_turns` or a ledger row's
/// `parent_id` names — so no reference dangles. Adds owners, never calls;
/// calls that had no owner (invisible to the cost cube's join) count from
/// now on. Idempotent: a second pass finds nothing.
pub(crate) async fn repair_owners_in(
    conn: &mut SqliteConnection,
) -> anyhow::Result<OwnersRepaired> {
    let lacking: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM sessions s WHERE NOT EXISTS (SELECT 1 FROM cost_owners o WHERE o.id = s.id)",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut derived = 0;
    for id in lacking {
        derived += ensure_owner_chain_in(conn, &id).await?.unwrap_or(0);
    }
    let orphans: Vec<String> = sqlx::query_scalar(
        "SELECT owner_id FROM model_calls m WHERE NOT EXISTS (SELECT 1 FROM cost_owners o WHERE o.id = m.owner_id) \
         UNION SELECT owner_id FROM remote_meters r WHERE NOT EXISTS (SELECT 1 FROM cost_owners o WHERE o.id = r.owner_id) \
         UNION SELECT owner_id FROM remote_turns t WHERE NOT EXISTS (SELECT 1 FROM cost_owners o WHERE o.id = t.owner_id) \
         UNION SELECT parent_id FROM cost_owners c WHERE parent_id IS NOT NULL \
               AND NOT EXISTS (SELECT 1 FROM cost_owners o WHERE o.id = c.parent_id)",
    )
    .fetch_all(&mut *conn)
    .await?;
    let at = now();
    let mut tombstoned = 0;
    for id in orphans {
        tombstoned += sqlx::query(
            "INSERT OR IGNORE INTO cost_owners \
             (id, root_id, parent_id, deleted_at, history_coverage, revision, hlc) \
             VALUES (?1, ?1, NULL, ?2, ?3, 0, ?4)",
        )
        .bind(&id)
        .bind(&at)
        .bind(Coverage::Unknown.as_str())
        .bind(STAND_IN_HLC)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    }
    Ok(OwnersRepaired {
        derived,
        tombstoned,
    })
}

/// Child delete: keep lineage and ledger, mark the owner gone.
pub(crate) async fn tombstone_owner_in(
    conn: &mut SqliteConnection,
    id: SessionId,
) -> anyhow::Result<()> {
    let sid = id.to_string();
    let changed = sqlx::query(
        "UPDATE cost_owners SET deleted_at = ?, \
         harness_model = (SELECT harness_model FROM sessions WHERE sessions.id = cost_owners.id) \
         WHERE id = ? AND deleted_at IS NULL",
    )
    .bind(now())
    .bind(&sid)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if changed > 0 {
        bump_in(conn, &sid).await?;
    }
    Ok(())
}

/// One `model_calls` attempt row (`pending`, coverage `unresolved`) inside
/// the caller's transaction: [`Store::reserve_call`], and the loop's
/// `model_call` journal step (109 §3.3 step 2) which rides the same commit.
/// 180 D1a: a missing owner row is derived from `sessions` first; an owner
/// with no `sessions` row either is refused.
#[expect(clippy::too_many_arguments, reason = "one row, one call")]
pub(crate) async fn reserve_call_in(
    conn: &mut SqliteConnection,
    owner: SessionId,
    request_id: &str,
    attempt: u32,
    turn: Option<TurnId>,
    kind: CallKind,
    provider: Option<&str>,
    model: Option<&str>,
) -> anyhow::Result<CallId> {
    anyhow::ensure!(
        ensure_owner_chain_in(conn, &owner.to_string())
            .await?
            .is_some(),
        "session {owner} has no row here"
    );
    let call = CallId(Uuid::now_v7().to_string());
    sqlx::query(
        "INSERT INTO model_calls (call_id, owner_id, request_id, attempt, turn_id, kind, status, \
         provider, requested_model, coverage, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&call.0)
    .bind(owner.to_string())
    .bind(request_id)
    .bind(i64::from(attempt))
    .bind(turn.map(|t| t.to_string()))
    .bind(kind.as_str())
    .bind(CallStatus::Pending.as_str())
    .bind(provider)
    .bind(model)
    .bind(CallStatus::Unresolved.as_str())
    .bind(now())
    .execute(conn)
    .await?;
    Ok(call)
}

/// Root delete (160 H1): the books stay. Every owner of the subtree is
/// tombstoned like a child delete; calls, meters and turns are kept; one
/// `cost_root_tombstones` row keeps the root's attribution (desk,
/// unattended, routine name, project, creation time) for when its session
/// row is gone. Run before the session rows are deleted, in their transaction.
pub(crate) async fn tombstone_root_in(
    conn: &mut SqliteConnection,
    root: SessionId,
) -> anyhow::Result<()> {
    let rid = root.to_string();
    let at = now();
    type Head = (Option<String>, bool, String, Option<String>, String);
    let head: Option<Head> = sqlx::query_as(
        "SELECT desk, unattended, title, project, created_at FROM sessions WHERE id = ?",
    )
    .bind(&rid)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((desk, unattended, title, project, created_at)) = head {
        let routine = unattended.then(|| routine_name(&title).to_owned());
        sqlx::query(
            "INSERT OR REPLACE INTO cost_root_tombstones \
             (root_id, desk, unattended, routine, project, created_at, deleted_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&rid)
        .bind(desk)
        .bind(unattended)
        .bind(routine)
        .bind(project)
        .bind(created_at)
        .bind(&at)
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query(
        "UPDATE cost_owners SET deleted_at = ?, \
         harness_model = (SELECT harness_model FROM sessions WHERE sessions.id = cost_owners.id) \
         WHERE root_id = ? AND deleted_at IS NULL",
    )
    .bind(&at)
    .bind(&rid)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A scheduler root's routine: its title before ` · ` (`routine` when empty);
/// a title seeded from the fire's `<schedule name="…" …>` wrapper names its schedule.
pub(crate) fn routine_name(title: &str) -> &str {
    if let Some(name) = crate::attach::schedule_name(title) {
        return name;
    }
    let name = title.split(" · ").next().unwrap_or("").trim();
    if name.is_empty() { "routine" } else { name }
}

/// Who a root belongs to (128 R3, 160 D6): the desk's agent, a scheduler
/// root's routine, the user; a root whose session row is gone keeps its
/// tombstone's attribution (160 H1), else is `other`.
pub(crate) fn root_owner(
    live: Option<(&str, Option<&str>, bool)>,
    tomb: Option<(Option<&str>, bool, Option<&str>)>,
) -> (SpendOwnerKind, String) {
    let (desk, unattended, routine) = match (live, tomb) {
        (Some((title, desk, unattended)), _) => (desk, unattended, Some(routine_name(title))),
        (None, Some((desk, unattended, routine))) => (desk, unattended, routine),
        (None, None) => return (SpendOwnerKind::Other, "other".to_owned()),
    };
    if let Some(agent) = desk {
        return (SpendOwnerKind::Agent, agent.to_owned());
    }
    if unattended {
        return (
            SpendOwnerKind::Routine,
            routine.unwrap_or("routine").to_owned(),
        );
    }
    (SpendOwnerKind::User, "you".to_owned())
}

/// Raw `model_calls` columns the summary needs.
#[derive(FromRow)]
struct CallRow {
    owner_id: String,
    status: String,
    dispatched: bool,
    returned_nanos: Option<i64>,
    returned_currency: Option<String>,
    estimated_nanos: Option<i64>,
    estimated_currency: Option<String>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cache_read_tokens: Option<i64>,
    cache_write_tokens: Option<i64>,
}

/// One `model_calls` row with its root session, for [`Store::spend_report`].
#[derive(FromRow)]
struct SpendRow {
    created_at: String,
    status: String,
    returned_nanos: Option<i64>,
    returned_currency: Option<String>,
    estimated_nanos: Option<i64>,
    estimated_currency: Option<String>,
    /// `cost_owners.root_id`; `NULL` when the owner was never registered.
    root_id: Option<String>,
}

impl SpendRow {
    /// Dollars of this attempt (`returned ?? estimated`, USD only); `None`
    /// when no money was observed, `Some(0.0)` for another currency.
    fn usd(&self) -> Option<f64> {
        let m = money(self.returned_nanos, self.returned_currency.as_deref())
            .or_else(|| money(self.estimated_nanos, self.estimated_currency.as_deref()))?;
        Some(if m.currency == "USD" {
            m.nanos as f64 / crate::cost::NANOS_PER_UNIT as f64
        } else {
            0.0
        })
    }
}

/// One accounting root with its live session row and its tombstone (160 H1)
/// when either exists: the cube's root dimension and `spend_report`'s owners.
#[derive(FromRow)]
pub(crate) struct RootRow {
    pub(crate) id: String,
    /// `NULL` when the root's session row is gone.
    pub(crate) title: Option<String>,
    pub(crate) desk: Option<String>,
    pub(crate) unattended: Option<bool>,
    pub(crate) project: Option<String>,
    pub(crate) created_at: Option<String>,
    pub(crate) t_present: bool,
    pub(crate) t_desk: Option<String>,
    pub(crate) t_unattended: Option<bool>,
    pub(crate) t_routine: Option<String>,
    pub(crate) t_project: Option<String>,
    pub(crate) t_created_at: Option<String>,
}

impl RootRow {
    /// spend_report's owner rules (see [`root_owner`]).
    pub(crate) fn owner(&self) -> (SpendOwnerKind, String) {
        root_owner(
            self.title
                .as_deref()
                .map(|t| (t, self.desk.as_deref(), self.unattended == Some(true))),
            self.t_present.then(|| {
                (
                    self.t_desk.as_deref(),
                    self.t_unattended == Some(true),
                    self.t_routine.as_deref(),
                )
            }),
        )
    }
}

/// Add one attempt to a day/month bucket.
fn fold_spend(d: &mut SpendDay, usd: Option<f64>) {
    d.calls = d.calls.saturating_add(1);
    match usd {
        Some(v) => d.usd += v,
        None => d.unresolved = d.unresolved.saturating_add(1),
    }
}

/// Raw `remote_meters` columns the summary needs.
#[derive(FromRow)]
struct MeterRow {
    owner_id: String,
    currency: String,
    attributed_nanos: Option<i64>,
    coverage: String,
    source_metadata: Option<String>,
    /// `CostScope` as stored: `opaque_remote_inclusive` for a harness's own
    /// meter, `observed` for a watch-only child's (141 §7.6).
    scope: String,
}

/// Latest epoch of one meter identity.
#[derive(FromRow)]
struct MeterState {
    id: String,
    owner_id: String,
    epoch: i64,
    currency: String,
    baseline_nanos: Option<i64>,
    high_water_nanos: Option<i64>,
    last_report_id: Option<String>,
    source_metadata: Option<String>,
    baseline_kind: String,
}

/// Raw reports kept per epoch in `remote_meters.source_metadata` (75 §6).
const RAW_REPORTS: usize = 8;

/// `remote_meters.source_metadata` (75 §6): the last [`RAW_REPORTS`] raw
/// reports of the epoch and whether a per-turn (delta) harness is suspected.
#[derive(Debug, Default, Serialize, Deserialize)]
struct MeterMetadata {
    /// `{amount, currency, at}` as reported, oldest first.
    #[serde(default)]
    reports: std::collections::VecDeque<RawReport>,
    /// A second lower total within this epoch (75 §6): the harness may
    /// report per-turn cost, not a cumulative total. Never summed (a
    /// harness-side reset looks the same); the row's `ambiguous` coverage
    /// already counts in `remote_meter_gaps`.
    #[serde(default)]
    delta_suspected: bool,
    /// Lower totals seen in this epoch.
    #[serde(default)]
    lower_totals: u32,
}

#[derive(Debug, Serialize, Deserialize)]
struct RawReport {
    amount: i64,
    currency: String,
    at: String,
}

impl MeterMetadata {
    fn parse(json: Option<&str>) -> Self {
        json.and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default()
    }

    fn push(&mut self, nanos: i64, currency: &str, at: &str) {
        if self.reports.len() == RAW_REPORTS {
            self.reports.pop_front();
        }
        self.reports.push_back(RawReport {
            amount: nanos,
            currency: currency.to_owned(),
            at: at.to_owned(),
        });
    }

    fn json(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string(self)?)
    }
}

/// The raw reports kept in a meter's `source_metadata`, oldest first, as
/// `(cumulative nanos, currency, arrival time)`; empty when absent or unreadable.
pub(crate) fn metadata_reports(json: Option<&str>) -> Vec<(i64, String, String)> {
    MeterMetadata::parse(json)
        .reports
        .into_iter()
        .map(|r| (r.amount, r.currency, r.at))
        .collect()
}

/// 160 H2: keep one applied meter report beside the metadata ring.
async fn record_report_in(
    conn: &mut SqliteConnection,
    meter: &str,
    nanos: i64,
    currency: &str,
    at: &str,
) -> anyhow::Result<()> {
    // Review 160-ENG #3: an unchanged total (every `usage_update` repeats it)
    // is not kept again; lower totals are (placement needs them).
    sqlx::query(
        "INSERT INTO remote_meter_reports (meter_id, amount_nanos, currency, at) \
         SELECT ?1, ?2, ?3, ?4 WHERE NOT EXISTS (SELECT 1 FROM ( \
             SELECT amount_nanos, currency FROM remote_meter_reports WHERE meter_id = ?1 \
             ORDER BY at DESC, rowid DESC LIMIT 1) WHERE amount_nanos = ?2 AND currency = ?3)",
    )
    .bind(meter)
    .bind(nanos)
    .bind(currency)
    .bind(at)
    .execute(conn)
    .await?;
    Ok(())
}

fn money(nanos: Option<i64>, currency: Option<&str>) -> Option<Money> {
    Some(Money {
        currency: currency?.to_owned(),
        nanos: u64::try_from(nanos?).ok()?,
    })
}

fn tokens(n: Option<i64>) -> u64 {
    n.and_then(|n| u64::try_from(n).ok()).unwrap_or(0)
}

/// Fold one attempt into its owner's direct bucket (§6.2 partition).
fn fold_call(b: &mut CostBucket, r: &CallRow) {
    let Ok(status) = r.status.parse::<CallStatus>() else {
        return;
    };
    if status == CallStatus::NotDispatched {
        return;
    }
    b.calls = b.calls.saturating_add(1);
    if r.dispatched {
        b.dispatched = b.dispatched.saturating_add(1);
    }
    match status {
        CallStatus::Unresolved => {
            b.unresolved = b.unresolved.saturating_add(1);
            return;
        }
        CallStatus::Pending | CallStatus::Dispatched => return,
        _ => {}
    }
    if let Some(m) = money(r.returned_nanos, r.returned_currency.as_deref()) {
        if add_by_currency(&mut b.returned, &m).is_err() {
            b.unavailable = b.unavailable.saturating_add(1);
        }
    } else if let Some(m) = money(r.estimated_nanos, r.estimated_currency.as_deref()) {
        if add_by_currency(&mut b.estimated_for_unavailable, &m).is_err() {
            b.unavailable = b.unavailable.saturating_add(1);
        }
    } else {
        b.unavailable = b.unavailable.saturating_add(1);
    }
    let t = &mut b.tokens;
    if r.input_tokens.is_none() && r.output_tokens.is_none() {
        t.unknown_calls = t.unknown_calls.saturating_add(1);
    }
    t.input = t.input.saturating_add(tokens(r.input_tokens));
    t.output = t.output.saturating_add(tokens(r.output_tokens));
    t.cache_read = t.cache_read.saturating_add(tokens(r.cache_read_tokens));
    t.cache_write = t.cache_write.saturating_add(tokens(r.cache_write_tokens));
}

/// One owner in the loaded subtree.
struct Node {
    parent: Option<String>,
    deleted: bool,
    direct: CostBucket,
    scope: CostScope,
}

/// Recursive total of `id`: direct plus every child's total.
fn total_of(
    id: &str,
    nodes: &HashMap<String, Node>,
    children: &BTreeMap<String, Vec<String>>,
) -> CostBucket {
    let mut total = nodes[id].direct.clone();
    for c in children.get(id).into_iter().flatten() {
        total.absorb(&total_of(c, nodes, children));
    }
    total
}

impl Store {
    /// Register `id` as an accounting owner under `parent` (see [`ensure_owner_in`]).
    pub async fn ensure_owner(
        &self,
        id: SessionId,
        parent: Option<SessionId>,
    ) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        ensure_owner_in(&mut tx, id, parent).await?;
        tx.commit().await?;
        self.bump_cost_gen();
        Ok(())
    }

    /// Durably reserve one attempt (`pending`, coverage `unresolved`) before
    /// transport; committed on return.
    #[expect(clippy::too_many_arguments, reason = "one row, one call")]
    pub async fn reserve_call(
        &self,
        owner: SessionId,
        request_id: &str,
        attempt: u32,
        turn: Option<TurnId>,
        kind: CallKind,
        provider: Option<&str>,
        model: Option<&str>,
    ) -> anyhow::Result<CallId> {
        let mut tx = self.begin_write().await?;
        let call = reserve_call_in(
            &mut tx, owner, request_id, attempt, turn, kind, provider, model,
        )
        .await?;
        tx.commit().await?;
        self.bump_cost_gen();
        Ok(call)
    }

    /// 136 §2.2: what `owner`'s own attempts created at or after `since`
    /// (RFC 3339, the night's budget stamp — 136 R-1) have cost in
    /// `currency` — `returned_nanos ?? estimated_nanos` of every settled row,
    /// other currencies not counted, plus one `estimate` per row still
    /// `pending`/`dispatched` (money committed but not yet settled, 136
    /// R-27) — and the estimate for its next call: the newest settled
    /// attempt of `model` (same measure), 0 when there is none. Children are
    /// not counted.
    // ponytail: owner's own rows only; sum the `cost_owners` subtree if routines grow children.
    pub async fn budget_spent(
        &self,
        owner: SessionId,
        currency: &str,
        model: &str,
        since: &str,
    ) -> anyhow::Result<(u64, u64)> {
        let sid = owner.to_string();
        let (settled, in_flight): (i64, i64) = sqlx::query_as(
            "SELECT COALESCE(SUM(CASE \
                WHEN returned_nanos IS NOT NULL THEN IIF(returned_currency = ?2, returned_nanos, 0) \
                WHEN estimated_currency = ?2 THEN estimated_nanos ELSE 0 END), 0), \
                COALESCE(SUM(status IN (?4, ?5)), 0) \
             FROM model_calls WHERE owner_id = ?1 AND created_at >= ?3",
        )
        .bind(&sid)
        .bind(currency)
        .bind(since)
        .bind(CallStatus::Pending.as_str())
        .bind(CallStatus::Dispatched.as_str())
        .fetch_one(&self.read)
        .await?;
        /// `(returned_nanos, returned_currency, estimated_nanos, estimated_currency)`.
        type MoneyRow = (Option<i64>, Option<String>, Option<i64>, Option<String>);
        let last: Option<MoneyRow> = sqlx::query_as(
            "SELECT returned_nanos, returned_currency, estimated_nanos, estimated_currency \
                 FROM model_calls WHERE owner_id = ?1 AND requested_model = ?2 AND status = ?3 \
                 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&sid)
        .bind(model)
        .bind(CallStatus::Settled.as_str())
        .fetch_optional(&self.read)
        .await?;
        let estimate = last
            .and_then(|(rn, rc, en, ec)| {
                money(rn, rc.as_deref()).or_else(|| money(en, ec.as_deref()))
            })
            .filter(|m| m.currency == currency)
            .map_or(0, |m| m.nanos);
        let settled = u64::try_from(settled).unwrap_or(0);
        let in_flight = u64::try_from(in_flight).unwrap_or(0);
        Ok((
            settled.saturating_add(in_flight.saturating_mul(estimate)),
            estimate,
        ))
    }

    /// Resolve `owner`'s accounting root from `cost_owners.root_id` (one PK
    /// lookup on the hot path), falling back to walking `sessions.parent` if
    /// the ledger row has not been derived yet (180 D1a).
    pub async fn owner_root(&self, owner: SessionId) -> anyhow::Result<Option<SessionId>> {
        let sid = owner.to_string();
        if let Some(root) =
            sqlx::query_scalar::<_, String>("SELECT root_id FROM cost_owners WHERE id = ?1")
                .bind(&sid)
                .fetch_optional(&self.read)
                .await?
        {
            return Ok(Some(parse_id(&root)?));
        }
        let root: Option<String> = sqlx::query_scalar(
            "WITH RECURSIVE up(id, parent, depth) AS ( \
                 SELECT id, parent, 0 FROM sessions WHERE id = ?1 \
                 UNION ALL \
                 SELECT s.id, s.parent, up.depth + 1 \
                 FROM sessions s JOIN up ON s.id = up.parent WHERE up.depth < ?2 \
             ) \
             SELECT id FROM up ORDER BY depth DESC LIMIT 1",
        )
        .bind(&sid)
        .bind(LINEAGE_MAX)
        .fetch_optional(&self.read)
        .await?;
        root.as_deref().map(parse_id).transpose()
    }

    /// Resolve `owner`'s accounting root and that root's configured budget in one
    /// indexed query on the hot path (`cost_owners` LEFT JOIN `sessions`), falling
    /// back to [`Store::owner_root`] + [`Store::budget`] if `cost_owners` lacks a row.
    pub(crate) async fn owner_root_budget(
        &self,
        owner: SessionId,
    ) -> anyhow::Result<Option<(SessionId, Option<crate::Budget>)>> {
        let sid = owner.to_string();
        if let Some((root, budget_json)) = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT c.root_id, s.budget \
             FROM cost_owners c \
             LEFT JOIN sessions s ON s.id = c.root_id \
             WHERE c.id = ?1",
        )
        .bind(&sid)
        .fetch_optional(&self.read)
        .await?
        {
            let root_id = parse_id(&root)?;
            let budget = budget_json
                .map(|s| serde_json::from_str::<crate::Budget>(&s))
                .transpose()?;
            return Ok(Some((root_id, budget)));
        }
        let Some(root_id) = self.owner_root(owner).await? else {
            return Ok(None);
        };
        let budget = self.budget(root_id).await?;
        Ok(Some((root_id, budget)))
    }

    /// `(settled_nanos, in_flight_count, next_call_estimate)` over every owner
    /// in `root`'s call tree (`cost_owners.root_id = root`, root and tombstoned
    /// descendants included), using the exact same measure and `since` window as
    /// [`Store::budget_spent`].
    ///
    /// Uses `cost_owners_root(root_id)` + `model_calls_created(owner_id, created_at)`.
    pub(crate) async fn tree_budget_parts(
        &self,
        root: SessionId,
        currency: &str,
        model: Option<&str>,
        since: &str,
    ) -> anyhow::Result<(u64, u64, u64)> {
        let rid = root.to_string();
        let (settled, in_flight): (i64, i64) = sqlx::query_as(
            "SELECT COALESCE(SUM(CASE \
                WHEN m.returned_nanos IS NOT NULL THEN IIF(m.returned_currency = ?2, m.returned_nanos, 0) \
                WHEN m.estimated_currency = ?2 THEN m.estimated_nanos ELSE 0 END), 0), \
                COALESCE(SUM(m.status IN (?4, ?5)), 0) \
             FROM cost_owners c \
             CROSS JOIN model_calls m ON m.owner_id = c.id \
             WHERE c.root_id = ?1 AND m.created_at >= ?3",
        )
        .bind(&rid)
        .bind(currency)
        .bind(since)
        .bind(CallStatus::Pending.as_str())
        .bind(CallStatus::Dispatched.as_str())
        .fetch_one(&self.read)
        .await?;
        /// `(returned_nanos, returned_currency, estimated_nanos, estimated_currency)`.
        type MoneyRow = (Option<i64>, Option<String>, Option<i64>, Option<String>);
        let estimate = if let Some(model) = model {
            let last: Option<MoneyRow> = sqlx::query_as(
                "SELECT m.returned_nanos, m.returned_currency, m.estimated_nanos, m.estimated_currency \
                 FROM cost_owners c \
                 CROSS JOIN model_calls m ON m.owner_id = c.id \
                 WHERE c.root_id = ?1 AND m.requested_model = ?2 AND m.status = ?3 \
                 ORDER BY m.created_at DESC LIMIT 1",
            )
            .bind(&rid)
            .bind(model)
            .bind(CallStatus::Settled.as_str())
            .fetch_optional(&self.read)
            .await?;
            last.and_then(|(rn, rc, en, ec)| {
                money(rn, rc.as_deref()).or_else(|| money(en, ec.as_deref()))
            })
            .filter(|m| m.currency == currency)
            .map_or(0, |m| m.nanos)
        } else {
            0
        };
        let settled = u64::try_from(settled).unwrap_or(0);
        let in_flight = u64::try_from(in_flight).unwrap_or(0);
        Ok((settled, in_flight, estimate))
    }

    /// Subtree spend over every owner whose `cost_owners.root_id = root` (the
    /// root and all descendants, live or tombstoned) for attempts created at or
    /// after `since`, mirroring [`Store::budget_spent`]'s measure and filters.
    /// Returns `(settled + in_flight * estimate, estimate)`.
    pub async fn tree_budget_spent(
        &self,
        root: SessionId,
        currency: &str,
        model: Option<&str>,
        since: &str,
    ) -> anyhow::Result<(u64, u64)> {
        let (settled, in_flight, estimate) =
            self.tree_budget_parts(root, currency, model, since).await?;
        Ok((
            settled.saturating_add(in_flight.saturating_mul(estimate)),
            estimate,
        ))
    }

    /// Mark a pending attempt dispatched; commit before invoking transport.
    pub async fn mark_dispatched(&self, call: &CallId) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        let n = sqlx::query(
            "UPDATE model_calls SET status = ?, dispatched_at = ? WHERE call_id = ? AND status = ?",
        )
        .bind(CallStatus::Dispatched.as_str())
        .bind(now())
        .bind(&call.0)
        .bind(CallStatus::Pending.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        if n > 0 {
            self.bump_cost_gen();
        }
        anyhow::ensure!(n == 1, "call {call} is not pending");
        Ok(())
    }

    /// Settle an attempt (replay-safe: the row is updated, never appended) and
    /// bump the owner and live ancestors. `status` must be terminal.
    pub async fn settle_call(
        &self,
        call: &CallId,
        status: CallStatus,
        obs: CostObservation,
    ) -> anyhow::Result<Vec<(SessionId, u64)>> {
        anyhow::ensure!(status.is_terminal(), "{status} is not a settlement status");
        for m in obs.returned.iter().chain(obs.estimated.iter()) {
            anyhow::ensure!(crate::cost::valid_currency(&m.currency), "invalid currency");
            anyhow::ensure!(i64::try_from(m.nanos).is_ok(), "amount out of range");
        }
        let (coverage, unknown_reason) = if obs.returned.is_some() || obs.estimated.is_some() {
            (Coverage::Complete, None)
        } else {
            (
                Coverage::Unknown,
                Some(
                    obs.unknown_reason
                        .as_deref()
                        .unwrap_or("no cost observation"),
                ),
            )
        };
        let mut tx = self.begin_write().await?;
        let owner: Option<(String,)> = sqlx::query_as(
            "UPDATE model_calls SET status = ?, input_tokens = ?, output_tokens = ?, cache_read_tokens = ?, \
             cache_write_tokens = ?, cache_write_5m_tokens = ?, cache_write_1h_tokens = ?, \
             context_tokens = ?, provider = COALESCE(?, provider), \
             requested_model = COALESCE(?, requested_model), served_model = ?, provider_request_id = ?, \
             returned_nanos = ?, returned_currency = ?, returned_source = ?, \
             estimated_nanos = ?, estimated_currency = ?, estimate_source = ?, \
             unknown_reason = ?, coverage = ?, settled_at = ? WHERE call_id = ? RETURNING owner_id",
        )
        .bind(status.as_str())
        .bind(obs.input_tokens.map(i64::from))
        .bind(obs.output_tokens.map(i64::from))
        .bind(obs.cache_read_tokens.map(i64::from))
        .bind(obs.cache_write_tokens.map(i64::from))
        .bind(obs.cache_write_5m_tokens.map(i64::from))
        .bind(obs.cache_write_1h_tokens.map(i64::from))
        .bind(obs.context_tokens.map(i64::from))
        .bind(&obs.provider)
        .bind(&obs.requested_model)
        .bind(&obs.served_model)
        .bind(&obs.provider_request_id)
        .bind(obs.returned.as_ref().map(|m| m.nanos as i64))
        .bind(obs.returned.as_ref().map(|m| &m.currency))
        .bind(obs.returned.as_ref().map(|_| Provenance::ProviderReported.as_str()))
        .bind(obs.estimated.as_ref().map(|m| m.nanos as i64))
        .bind(obs.estimated.as_ref().map(|m| &m.currency))
        .bind(obs.estimated.as_ref().map(|_| Provenance::AdapterEstimated.as_str()))
        .bind(unknown_reason)
        .bind(coverage.as_str())
        .bind(now())
        .bind(&call.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((owner,)) = owner else {
            anyhow::bail!("unknown call {call}");
        };
        let bumped = bump_in(&mut tx, &owner).await?;
        tx.commit().await?;
        self.bump_cost_gen();
        Ok(bumped)
    }

    /// A conclusively local pre-dispatch failure: excluded from every total.
    pub async fn mark_not_dispatched(&self, call: &CallId, reason: &str) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        let n = sqlx::query(
            "UPDATE model_calls SET status = ?, coverage = ?, unknown_reason = ?, settled_at = ? \
             WHERE call_id = ? AND status = ?",
        )
        .bind(CallStatus::NotDispatched.as_str())
        .bind(Coverage::Complete.as_str())
        .bind(reason)
        .bind(now())
        .bind(&call.0)
        .bind(CallStatus::Pending.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        if n > 0 {
            self.bump_cost_gen();
        }
        anyhow::ensure!(n == 1, "call {call} is not pending");
        Ok(())
    }

    /// Startup: attempts still `pending`/`dispatched` become `unresolved`
    /// (neither lost nor resent). Returns how many.
    ///
    /// Scoped to locally writable owners matching [`crate::store::WriteTx`]'s
    /// fence (`session_epochs` / `sessions` highest-epoch owner is `''` or
    /// `self.me`), so remote-owned open calls never trip `NotOwner` and roll
    /// back the entire transaction.
    pub async fn unresolve_open_calls(&self) -> anyhow::Result<u64> {
        let has_open: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM model_calls WHERE status IN (?, ?))")
                .bind(CallStatus::Pending.as_str())
                .bind(CallStatus::Dispatched.as_str())
                .fetch_one(&self.read)
                .await?;
        if !has_open {
            return Ok(0);
        }
        let mut tx = self.begin_write().await?;
        let owners: Vec<(String,)> = sqlx::query_as(
            "UPDATE model_calls SET status = ?1, settled_at = ?2 \
             WHERE status IN (?3, ?4) \
               AND CASE \
                     WHEN (SELECT epoch FROM session_epochs WHERE session_id = model_calls.owner_id) \
                          >= COALESCE((SELECT epoch FROM sessions WHERE id = model_calls.owner_id), -1) \
                     THEN (SELECT owner FROM session_epochs WHERE session_id = model_calls.owner_id) \
                     ELSE COALESCE((SELECT owner FROM sessions WHERE id = model_calls.owner_id), '') \
                   END IN ('', ?5) \
             RETURNING owner_id",
        )
        .bind(CallStatus::Unresolved.as_str())
        .bind(now())
        .bind(CallStatus::Pending.as_str())
        .bind(CallStatus::Dispatched.as_str())
        .bind(&*self.me)
        .fetch_all(&mut *tx)
        .await?;
        let n = owners.len() as u64;
        if n == 0 {
            tx.rollback().await?;
            return Ok(0);
        }
        let mut seen = std::collections::HashSet::new();
        for (owner,) in owners {
            if seen.insert(owner.clone()) {
                bump_in(&mut tx, &owner).await?;
            }
        }
        tx.commit().await?;
        self.bump_cost_gen();
        Ok(n)
    }

    /// Apply one cumulative meter observation (§6.3 state machine) keyed by
    /// `(origin, external_session, epoch)`; persists before returning.
    pub async fn apply_meter(
        &self,
        owner: SessionId,
        update: MeterUpdate,
    ) -> anyhow::Result<Vec<(SessionId, u64)>> {
        self.apply_meter_scoped(owner, update, CostScope::OpaqueRemoteInclusive)
            .await
    }

    /// [`Self::apply_meter`] for a watch-only child's own cost (141 §7.6
    /// `counted`): the rows carry [`CostScope::Observed`] so
    /// `session_cost().children[]` names them; they roll up through
    /// `cost_owners` like any child's.
    pub async fn apply_observed_meter(
        &self,
        owner: SessionId,
        update: MeterUpdate,
    ) -> anyhow::Result<Vec<(SessionId, u64)>> {
        self.apply_meter_scoped(owner, update, CostScope::Observed)
            .await
    }

    async fn apply_meter_scoped(
        &self,
        owner: SessionId,
        update: MeterUpdate,
        scope: CostScope,
    ) -> anyhow::Result<Vec<(SessionId, u64)>> {
        let total = &update.cumulative;
        anyhow::ensure!(
            crate::cost::valid_currency(&total.currency),
            "invalid currency"
        );
        let total_nanos =
            i64::try_from(total.nanos).map_err(|_| anyhow::anyhow!("amount out of range"))?;
        let oid = owner.to_string();
        let mut tx = self.begin_write().await?;
        // 180 D1a: a meter of a taken session whose owner row has not replicated in.
        ensure_owner_chain_in(&mut tx, &oid).await?;
        let state: Option<MeterState> = sqlx::query_as(
            "SELECT id, owner_id, epoch, currency, baseline_nanos, high_water_nanos, last_report_id, \
             source_metadata, baseline_kind \
             FROM remote_meters WHERE origin = ? AND external_session = ? ORDER BY epoch DESC LIMIT 1",
        )
        .bind(&update.origin)
        .bind(&update.external_session)
        .fetch_optional(&mut *tx)
        .await?;

        let (epoch, known_zero) = match state {
            None => (0, update.confirmed_new_session),
            Some(mut s) => {
                anyhow::ensure!(s.owner_id == oid, "meter belongs to another owner");
                if update.report_id.is_some() && update.report_id == s.last_report_id {
                    return Ok(Vec::new());
                }
                // 75 §6: a known-zero baseline with nothing observed is
                // currency-agnostic — the wrapper's connect-time row names a
                // placeholder. Take the first report's currency in place; only
                // a currency change after attribution opens an epoch.
                if s.currency != total.currency
                    && s.baseline_kind == "known_zero"
                    && s.high_water_nanos.unwrap_or(0) == 0
                {
                    sqlx::query(
                        "UPDATE remote_meters SET currency = ?, updated_at = ? WHERE id = ?",
                    )
                    .bind(&total.currency)
                    .bind(now())
                    .bind(&s.id)
                    .execute(&mut *tx)
                    .await?;
                    s.currency = total.currency.clone();
                }
                if s.currency == total.currency {
                    let high = s.high_water_nanos.unwrap_or(0);
                    let base = s.baseline_nanos.unwrap_or(0);
                    let mut meta = MeterMetadata::parse(s.source_metadata.as_deref());
                    let at = now();
                    meta.push(total_nanos, &total.currency, &at);
                    record_report_in(&mut tx, &s.id, total_nanos, &total.currency, &at).await?;
                    let changed = match total_nanos.cmp(&high) {
                        std::cmp::Ordering::Equal => {
                            sqlx::query(
                                "UPDATE remote_meters SET last_report_id = ?, source_metadata = ?, \
                                 updated_at = ? WHERE id = ?",
                            )
                            .bind(&update.report_id)
                            .bind(meta.json()?)
                            .bind(now())
                            .bind(&s.id)
                            .execute(&mut *tx)
                            .await?;
                            false
                        }
                        std::cmp::Ordering::Greater => {
                            sqlx::query(
                                "UPDATE remote_meters SET high_water_nanos = ?, attributed_nanos = ?, \
                                 last_report_id = ?, source_metadata = ?, updated_at = ? WHERE id = ?",
                            )
                            .bind(total_nanos)
                            .bind(total_nanos - base)
                            .bind(&update.report_id)
                            .bind(meta.json()?)
                            .bind(now())
                            .bind(&s.id)
                            .execute(&mut *tx)
                            .await?;
                            true
                        }
                        std::cmp::Ordering::Less => {
                            meta.lower_totals = meta.lower_totals.saturating_add(1);
                            meta.delta_suspected = meta.lower_totals >= 2;
                            sqlx::query(
                                "UPDATE remote_meters SET coverage = ?, coverage_boundary = ?, \
                                 last_report_id = ?, source_metadata = ?, updated_at = ? WHERE id = ?",
                            )
                            .bind(Coverage::Ambiguous.as_str())
                            .bind("lower_total")
                            .bind(&update.report_id)
                            .bind(meta.json()?)
                            .bind(now())
                            .bind(&s.id)
                            .execute(&mut *tx)
                            .await?;
                            true
                        }
                    };
                    let bumped = if changed {
                        bump_in(&mut tx, &oid).await?
                    } else {
                        Vec::new()
                    };
                    tx.commit().await?;
                    self.bump_cost_gen();
                    return Ok(bumped);
                }
                // Currency change: unobserved boundary, new epoch with an imported baseline.
                sqlx::query(
                    "UPDATE remote_meters SET coverage_boundary = ?, updated_at = ? WHERE id = ?",
                )
                .bind("currency_change")
                .bind(now())
                .bind(&s.id)
                .execute(&mut *tx)
                .await?;
                (s.epoch + 1, false)
            }
        };
        let baseline = if known_zero { 0 } else { total_nanos };
        let mut meta = MeterMetadata::default();
        let at = now();
        meta.push(total_nanos, &total.currency, &at);
        let id = Uuid::now_v7().to_string();
        sqlx::query(
            "INSERT INTO remote_meters (id, owner_id, origin, external_session, epoch, source, currency, \
             baseline_nanos, high_water_nanos, attributed_nanos, baseline_kind, scope, coverage, \
             coverage_boundary, last_report_id, source_metadata, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&oid)
        .bind(&update.origin)
        .bind(&update.external_session)
        .bind(epoch)
        .bind(Provenance::OpaqueRemoteReported.as_str())
        .bind(&total.currency)
        .bind(baseline)
        .bind(total_nanos)
        .bind(total_nanos - baseline)
        .bind(if known_zero { "known_zero" } else { "imported" })
        .bind(scope.as_str())
        .bind(if known_zero { Coverage::Complete } else { Coverage::Unknown }.as_str())
        .bind(if known_zero { None } else { Some("imported_baseline") })
        .bind(&update.report_id)
        .bind(meta.json()?)
        .bind(&at)
        .execute(&mut *tx)
        .await?;
        record_report_in(&mut tx, &id, total_nanos, &total.currency, &at).await?;
        let bumped = bump_in(&mut tx, &oid).await?;
        tx.commit().await?;
        self.bump_cost_gen();
        Ok(bumped)
    }

    /// Owner summary over retained accounting ancestry, one read transaction.
    /// `None` when `id` is not an owner.
    pub async fn session_cost(&self, id: SessionId) -> anyhow::Result<Option<SessionCost>> {
        let sid = id.to_string();
        let mut tx = self.read.begin().await?;
        let head: Option<(String, i64)> =
            sqlx::query_as("SELECT history_coverage, revision FROM cost_owners WHERE id = ?")
                .bind(&sid)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((history_coverage, revision)) = head else {
            tx.rollback().await?;
            return Ok(None);
        };
        /// `?1` = subtree root, `?2` = depth cap; prefix for the three subtree reads.
        macro_rules! subtree {
            ($tail:literal) => {
                concat!(
                    "WITH RECURSIVE sub(id, depth) AS (SELECT ?1, 0 UNION ALL \
                     SELECT c.id, sub.depth + 1 FROM cost_owners c JOIN sub ON c.parent_id = sub.id \
                     WHERE sub.depth < ?2) ",
                    $tail
                )
            };
        }
        let owners: Vec<(String, Option<String>, bool)> = sqlx::query_as(subtree!(
            "SELECT c.id, c.parent_id, c.deleted_at IS NOT NULL FROM cost_owners c \
             WHERE c.id IN (SELECT id FROM sub)"
        ))
        .bind(&sid)
        .bind(LINEAGE_MAX)
        .fetch_all(&mut *tx)
        .await?;
        let calls: Vec<CallRow> = sqlx::query_as(subtree!(
            "SELECT owner_id, status, dispatched_at IS NOT NULL AS dispatched, returned_nanos, \
             returned_currency, estimated_nanos, estimated_currency, input_tokens, output_tokens, \
             cache_read_tokens, cache_write_tokens FROM model_calls WHERE owner_id IN (SELECT id FROM sub)"
        ))
        .bind(&sid)
        .bind(LINEAGE_MAX)
        .fetch_all(&mut *tx)
        .await?;
        let meters: Vec<MeterRow> = sqlx::query_as(subtree!(
            "SELECT owner_id, currency, attributed_nanos, coverage, source_metadata, scope \
             FROM remote_meters WHERE owner_id IN (SELECT id FROM sub)"
        ))
        .bind(&sid)
        .bind(LINEAGE_MAX)
        .fetch_all(&mut *tx)
        .await?;
        let turns = super::turn_usage::sums(&mut tx, &sid).await?;
        let names: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT c.id, s.name FROM cost_owners c LEFT JOIN sessions s ON s.id = c.id WHERE c.parent_id = ?",
        )
        .bind(&sid)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;

        let mut nodes: HashMap<String, Node> = owners
            .into_iter()
            .map(|(id, parent, deleted)| {
                (
                    id,
                    Node {
                        parent,
                        deleted,
                        direct: CostBucket::default(),
                        scope: CostScope::Native,
                    },
                )
            })
            .collect();
        for r in &calls {
            if let Some(n) = nodes.get_mut(&r.owner_id) {
                fold_call(&mut n.direct, r);
            }
        }
        for r in &turns {
            if let Some(n) = nodes.get_mut(r.owner()) {
                r.add_to(&mut n.direct.tokens);
            }
        }
        let remote_tokens = super::turn_usage::by_model(&turns);
        let mut remote_meter_gaps: u32 = 0;
        let mut delta_suspected = false;
        for m in &meters {
            if m.coverage != Coverage::Complete.as_str() {
                remote_meter_gaps = remote_meter_gaps.saturating_add(1);
            }
            delta_suspected |= MeterMetadata::parse(m.source_metadata.as_deref()).delta_suspected;
            let Some(n) = nodes.get_mut(&m.owner_id) else {
                continue;
            };
            n.scope = m.scope.parse().unwrap_or(CostScope::OpaqueRemoteInclusive);
            match money(m.attributed_nanos, Some(&m.currency)) {
                Some(money) if add_by_currency(&mut n.direct.returned, &money).is_ok() => {}
                _ => n.direct.unavailable = n.direct.unavailable.saturating_add(1),
            }
        }
        let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (id, n) in &nodes {
            if let Some(p) = &n.parent
                && p != id
            {
                children.entry(p.clone()).or_default().push(id.clone());
            }
        }
        // Deterministic child order (owner ids are time-ordered uuids).
        for v in children.values_mut() {
            v.sort();
        }
        let names: HashMap<String, Option<String>> = names.into_iter().collect();
        let mut child_costs = Vec::new();
        let mut descendants = CostBucket::default();
        for c in children.get(&sid).into_iter().flatten() {
            let total = total_of(c, &nodes, &children);
            descendants.absorb(&total);
            let n = &nodes[c];
            child_costs.push(ChildCost {
                session: parse_id(c)?,
                name: names.get(c).cloned().flatten(),
                deleted: n.deleted,
                total,
                scope: n.scope,
            });
        }
        let me = nodes
            .remove(&sid)
            .ok_or_else(|| anyhow::anyhow!("owner {sid} vanished"))?;
        let mut total = me.direct.clone();
        total.absorb(&descendants);
        Ok(Some(SessionCost {
            session: id,
            revision: u64::try_from(revision).unwrap_or(0),
            history_coverage: history_coverage.parse().unwrap_or(Coverage::Unknown),
            scope: me.scope,
            direct: me.direct,
            descendants,
            total,
            children: child_costs,
            remote_meter_gaps,
            delta_suspected,
            remote_tokens,
        }))
    }

    /// Model-call spend by local day (128 Rev 3): the last `days` local
    /// calendar days ending on `now_ms`'s day (clamped to 1..=31), the month
    /// to date, and the window's top 8 owners by root session. Local day =
    /// this host's timezone, computed here, not in SQL. 160 H5: `reported`
    /// (the cost cube's placed remote-meter money) is added to the days, the
    /// month and the owners' dollars at its placed time; it adds no calls.
    pub(crate) async fn spend_report(
        &self,
        now_ms: u64,
        days: u32,
        reported: &[crate::costs::Piece],
    ) -> anyhow::Result<SpendReport> {
        use chrono::{Datelike, Local, TimeZone};
        let days = days.clamp(1, 31);
        let now = chrono::Utc
            .timestamp_millis_opt(i64::try_from(now_ms).unwrap_or(i64::MAX))
            .single()
            .ok_or_else(|| anyhow::anyhow!("now_ms {now_ms} out of range"))?;
        let today = now.with_timezone(&Local).date_naive();
        let first = today - chrono::Days::new(u64::from(days - 1));
        let month_first = today.with_day(1).unwrap_or(today);
        // `created_at` is RFC3339 text, so the SQL bound is only a coarse
        // prefilter (one day early covers any stored offset); the exact day
        // test is on the parsed timestamp below.
        let since = (first.min(month_first) - chrono::Days::new(1))
            .and_hms_opt(0, 0, 0)
            .unwrap_or_default()
            .and_utc()
            .to_rfc3339();
        let rows: Vec<SpendRow> = sqlx::query_as(
            "SELECT m.created_at, m.status, m.returned_nanos, m.returned_currency, \
             m.estimated_nanos, m.estimated_currency, c.root_id \
             FROM model_calls m \
             LEFT JOIN cost_owners c ON c.id = m.owner_id \
             WHERE m.created_at >= ?",
        )
        .bind(&since)
        .fetch_all(&self.read)
        .await?;
        let roots: HashMap<String, (SpendOwnerKind, String)> = self
            .cost_roots()
            .await?
            .into_iter()
            .map(|r| {
                let owner = r.owner();
                (r.id, owner)
            })
            .collect();
        let owner_of = |root: Option<&str>| {
            root.and_then(|r| roots.get(r))
                .cloned()
                .unwrap_or((SpendOwnerKind::Other, "other".to_owned()))
        };

        let mut report = SpendReport {
            days: (0..days)
                .map(|i| SpendDay {
                    day: (first + chrono::Days::new(u64::from(i)))
                        .format("%Y-%m-%d")
                        .to_string(),
                    ..Default::default()
                })
                .collect(),
            month: SpendDay {
                day: today.format("%Y-%m").to_string(),
                ..Default::default()
            },
            owners: Vec::new(),
        };
        let mut owners: HashMap<(SpendOwnerKind, String), SpendOwner> = HashMap::new();
        let mut owner_add = |root: Option<&str>, usd: f64, calls: u32| {
            let (kind, name) = owner_of(root);
            let o = owners
                .entry((kind, name.clone()))
                .or_insert_with(|| SpendOwner {
                    kind,
                    name,
                    usd: 0.0,
                    calls: 0,
                });
            o.usd += usd;
            o.calls = o.calls.saturating_add(calls);
        };
        for r in &rows {
            if r.status.parse::<CallStatus>().ok() == Some(CallStatus::NotDispatched) {
                continue;
            }
            let Ok(at) = chrono::DateTime::parse_from_rfc3339(&r.created_at) else {
                continue;
            };
            let day = at.with_timezone(&Local).date_naive();
            if day > today {
                continue;
            }
            let usd = r.usd();
            if day >= month_first {
                fold_spend(&mut report.month, usd);
            }
            if day < first {
                continue;
            }
            let i = usize::try_from((day - first).num_days()).unwrap_or(0);
            fold_spend(&mut report.days[i], usd);
            owner_add(r.root_id.as_deref(), usd.unwrap_or(0.0), 1);
        }
        for p in reported {
            let Some(at) = chrono::Utc
                .timestamp_millis_opt(i64::try_from(p.at_ms).unwrap_or(i64::MAX))
                .single()
            else {
                continue;
            };
            let day = at.with_timezone(&Local).date_naive();
            if day > today {
                continue;
            }
            let usd = p.nanos as f64 / crate::cost::NANOS_PER_UNIT as f64;
            if day >= month_first {
                report.month.usd += usd;
            }
            if day < first {
                continue;
            }
            let i = usize::try_from((day - first).num_days()).unwrap_or(0);
            report.days[i].usd += usd;
            owner_add(Some(&p.root), usd, 0);
        }
        let mut owners: Vec<SpendOwner> = owners.into_values().collect();
        owners.sort_by(|a, b| {
            b.usd
                .total_cmp(&a.usd)
                .then_with(|| b.calls.cmp(&a.calls))
                .then_with(|| a.name.cmp(&b.name))
        });
        owners.truncate(8);
        report.owners = owners;
        Ok(report)
    }

    /// Child delete (see [`tombstone_owner_in`]).
    pub async fn tombstone_owner(&self, id: SessionId) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        tombstone_owner_in(&mut tx, id).await?;
        tx.commit().await?;
        self.bump_cost_gen();
        Ok(())
    }

    /// Root delete keeping the books (see [`tombstone_root_in`]).
    pub async fn tombstone_root(&self, root: SessionId) -> anyhow::Result<()> {
        let mut tx = self.begin_write().await?;
        tombstone_root_in(&mut tx, root).await?;
        tx.commit().await?;
        self.bump_cost_gen();
        Ok(())
    }

    /// 160 cube: every accounting root with its session row and tombstone.
    pub(crate) async fn cost_roots(&self) -> anyhow::Result<Vec<RootRow>> {
        Ok(sqlx::query_as(
            "SELECT c.id, s.title, s.desk, s.unattended, s.project, s.created_at, \
             t.root_id IS NOT NULL AS t_present, t.desk AS t_desk, t.unattended AS t_unattended, \
             t.routine AS t_routine, t.project AS t_project, t.created_at AS t_created_at \
             FROM cost_owners c LEFT JOIN sessions s ON s.id = c.id \
             LEFT JOIN cost_root_tombstones t ON t.root_id = c.id \
             WHERE c.id = c.root_id",
        )
        .fetch_all(&self.read)
        .await?)
    }

    /// 160 cube: `(owner, root, revision)` of every accounting owner.
    pub(crate) async fn cost_revisions(&self) -> anyhow::Result<Vec<(String, String, i64)>> {
        Ok(
            sqlx::query_as("SELECT id, root_id, revision FROM cost_owners")
                .fetch_all(&self.read)
                .await?,
        )
    }

    /// 160 H3: owners whose history predates the ledger.
    pub(crate) async fn cost_pre_ledger_sessions(&self) -> anyhow::Result<u32> {
        // 180: stand-ins and repaired roots carry the sentinel stamp; they are
        // owners whose real row has not replicated in, not pre-ledger sessions.
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cost_owners WHERE history_coverage = ? AND hlc IS NOT ?",
        )
        .bind(Coverage::Unknown.as_str())
        .bind(STAND_IN_HLC)
        .fetch_one(&self.read)
        .await?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }

    /// 160 cube, native leg: `model_calls ⋈ cost_owners` (not
    /// `not_dispatched`) grouped by UTC hour, root, provider, model, kind,
    /// money class and, for rows without money, the reason; rows without
    /// money but with tokens stay one group each (`solo`) so the builder
    /// reprices them exactly as `cost_calls` does. `roots`/`since` narrow an
    /// incremental refresh (`cost_owners_root` → `model_calls_created`).
    pub(crate) async fn cost_native(
        &self,
        roots: Option<&[String]>,
        since: Option<&str>,
    ) -> anyhow::Result<Vec<NativeGroup>> {
        macro_rules! cost_native_select {
            () => {
                "SELECT substr(m.created_at, 1, 13) AS hour, c.root_id, \
                 COALESCE(m.provider, '') AS provider, COALESCE(m.requested_model, '') AS model, m.kind, \
                 CASE WHEN m.returned_nanos IS NOT NULL THEN 0 WHEN m.estimated_nanos IS NOT NULL THEN 2 ELSE 3 END AS cls, \
                 CASE WHEN m.returned_nanos IS NULL AND m.estimated_nanos IS NULL \
                      THEN COALESCE(m.unknown_reason, m.status) END AS reason, \
                 CASE WHEN m.returned_nanos IS NULL AND m.estimated_nanos IS NULL \
                      AND (m.input_tokens IS NOT NULL OR m.output_tokens IS NOT NULL) THEN m.call_id END AS solo, \
                 COUNT(*) AS calls, \
                 SUM(m.status IN ('failed', 'cancelled', 'unresolved')) AS failed, \
                 SUM(CASE WHEN m.returned_nanos IS NOT NULL THEN IIF(m.returned_currency = 'USD', m.returned_nanos, 0) \
                     WHEN m.estimated_nanos IS NOT NULL THEN IIF(m.estimated_currency = 'USD', m.estimated_nanos, 0) \
                     ELSE 0 END) AS nanos, \
                 SUM(COALESCE(m.input_tokens, 0)) AS input, SUM(COALESCE(m.output_tokens, 0)) AS output, \
                 SUM(COALESCE(m.cache_read_tokens, 0)) AS cache_read, \
                 SUM(COALESCE(m.cache_write_tokens, 0)) AS cache_write, \
                 SUM(m.cache_write_5m_tokens) AS cache_write_5m, \
                 SUM(m.cache_write_1h_tokens) AS cache_write_1h "
            };
        }
        // Split filtered vs unfiltered queries so SQLite avoids `(?1 IS NULL OR ...)`
        // and drives filtered incremental refreshes via `cost_owners_root` index seeks.
        match roots {
            Some([]) => Ok(Vec::new()),
            Some(roots) => {
                let roots_json = serde_json::to_string(roots).unwrap_or_default();
                Ok(sqlx::query_as(concat!(
                    cost_native_select!(),
                    "FROM cost_owners c JOIN model_calls m ON m.owner_id = c.id AND m.created_at >= COALESCE(?2, '') \
                     WHERE c.root_id IN (SELECT value FROM json_each(?1)) \
                     AND m.status <> 'not_dispatched' \
                     GROUP BY 1, 2, 3, 4, 5, 6, 7, 8",
                ))
                .bind(roots_json)
                .bind(since)
                .fetch_all(&self.read)
                .await?)
            }
            None => Ok(sqlx::query_as(concat!(
                cost_native_select!(),
                "FROM cost_owners c JOIN model_calls m ON m.owner_id = c.id AND m.created_at >= COALESCE(?1, '') \
                 WHERE m.status <> 'not_dispatched' \
                 GROUP BY 1, 2, 3, 4, 5, 6, 7, 8",
            ))
            .bind(since)
            .fetch_all(&self.read)
            .await?),
        }
    }

    /// 01a25c7c-8688: cache-read tokens on the first settled `round` call that
    /// followed a successful `keep_warm` ping on the same session within the
    /// refreshed 1-hour cache window (<= 65 min to allow slight request latency),
    /// attributed to that `round` call's UTC hour so incremental cube refreshes
    /// reflect savings immediately across hour boundaries.
    pub(crate) async fn cost_keep_warm_saved(
        &self,
        roots: Option<&[String]>,
        since: Option<&str>,
    ) -> anyhow::Result<Vec<KeepWarmSavedRow>> {
        #[derive(FromRow)]
        struct RawCall {
            owner_id: String,
            root_id: String,
            provider: String,
            model: String,
            kind: String,
            created_at: String,
            cls: i64,
            cache_read: i64,
        }
        // UNF-25: the owners with a successful ping are found once (one index range
        // over `kind = 'keep_warm'`); only their calls are read. The correlated
        // `EXISTS` this replaces re-scanned an owner's whole call history for each of
        // its calls — O(calls²) per session, 8.7 h on P50, whose desks hold 100k+ calls — and
        // held one read snapshot the whole time, so no checkpoint could reset the WAL.
        let rows: Vec<RawCall> = match roots {
            Some([]) => return Ok(Vec::new()),
            Some(roots) => {
                let roots_json = serde_json::to_string(roots).unwrap_or_default();
                sqlx::query_as(KEEP_WARM_ROWS_FOR_ROOTS)
                    .bind(roots_json)
                    .fetch_all(&self.read)
                    .await?
            }
            None => sqlx::query_as(KEEP_WARM_ROWS).fetch_all(&self.read).await?,
        };

        // 1-hour cache window + 5 min request/clock latency allowance.
        const MAX_WARM_WINDOW_SECS: i64 = 65 * 60;
        let mut out: BTreeMap<(String, String, String, String, i64), i64> = BTreeMap::new();
        let mut prev_owner: Option<String> = None;
        let mut last_warm_ping_at: Option<chrono::DateTime<chrono::Utc>> = None;

        for row in rows {
            if prev_owner.as_deref() != Some(row.owner_id.as_str()) {
                prev_owner = Some(row.owner_id.clone());
                last_warm_ping_at = None;
            }
            let ts = chrono::DateTime::parse_from_rfc3339(&row.created_at)
                .ok()
                .map(|dt| dt.with_timezone(&chrono::Utc));
            if row.kind == "keep_warm" {
                last_warm_ping_at = if row.cache_read > 0 { ts } else { None };
                continue;
            }
            // `round` call: consume any pending successful ping on this session.
            if let (Some(ping_at), Some(round_at)) = (last_warm_ping_at.take(), ts) {
                let delta = round_at.signed_duration_since(ping_at).num_seconds();
                if (0..=MAX_WARM_WINDOW_SECS).contains(&delta) && row.cache_read > 0 {
                    let hour: String = row.created_at.chars().take(13).collect();
                    if since.is_none_or(|s| hour.as_str() >= s) {
                        *out.entry((hour, row.root_id, row.provider, row.model, row.cls))
                            .or_default() += row.cache_read;
                    }
                }
            }
        }

        Ok(out
            .into_iter()
            .map(
                |((hour, root_id, provider, model, cls), saved_read_tokens)| KeepWarmSavedRow {
                    hour,
                    root_id,
                    provider,
                    model,
                    cls,
                    saved_read_tokens,
                },
            )
            .collect())
    }

    /// 160 cube, reported leg: every remote meter with its owner's root and
    /// harness model (the live session's, else the one its tombstone kept).
    pub(crate) async fn cost_meters(&self) -> anyhow::Result<Vec<MeterInput>> {
        Ok(sqlx::query_as(
            "SELECT r.id, r.owner_id, c.root_id, r.origin, r.currency, \
             COALESCE(r.baseline_nanos, 0) AS baseline_nanos, COALESCE(r.attributed_nanos, 0) AS attributed_nanos, \
             r.updated_at, r.source_metadata, COALESCE(s.harness_model, c.harness_model) AS harness_model \
             FROM remote_meters r JOIN cost_owners c ON c.id = r.owner_id \
             LEFT JOIN sessions s ON s.id = r.owner_id",
        )
        .fetch_all(&self.read)
        .await?)
    }

    /// 160 H2: every kept meter report `(meter, cumulative nanos, currency, at)`.
    pub(crate) async fn cost_meter_reports(
        &self,
    ) -> anyhow::Result<Vec<(String, i64, String, String)>> {
        Ok(sqlx::query_as(
            "SELECT meter_id, amount_nanos, currency, at FROM remote_meter_reports ORDER BY meter_id, at",
        )
        .fetch_all(&self.read)
        .await?)
    }

    /// 160 cube, reported leg: every remote turn with its owner's root.
    pub(crate) async fn cost_turns(&self) -> anyhow::Result<Vec<TurnInput>> {
        Ok(sqlx::query_as(
            "SELECT t.owner_id, c.root_id, t.harness, t.model, t.input_tokens, t.output_tokens, \
             t.cache_read_tokens, t.cache_write_tokens, t.at \
             FROM remote_turns t JOIN cost_owners c ON c.id = t.owner_id ORDER BY t.owner_id, t.at",
        )
        .fetch_all(&self.read)
        .await?)
    }

    /// 160 §4: native ledger rows newest first with `created_at < upper`
    /// (and `>= lower`); `priced` = model ids the catalog prices, so a row
    /// without money but with tokens counts as estimated.
    ///
    /// 160 R2: the WHERE holds only the filters present (one `=` / `IN` term
    /// each), and the scan is driven by `f.driver`, an index forced with
    /// `INDEXED BY` that the caller picks from the cube's counts. The planner
    /// has no table statistics, so it guesses which filter is selective; the
    /// cube knows. A driving list of several values (a model's aliases, two
    /// providers) becomes one ordered, `LIMIT`ed branch per value, merged by
    /// `UNION ALL`, so no branch sorts its whole match set.
    pub(crate) async fn cost_call_rows(
        &self,
        f: &CallFilter<'_>,
        upper: &str,
        lower: Option<&str>,
        limit: u32,
    ) -> anyhow::Result<Vec<CallRowOut>> {
        use sqlx::{QueryBuilder, Sqlite};
        let (index, driving): (&str, Option<(&str, &[String])>) = match f.driver {
            CallDriver::Time | CallDriver::Roots => ("model_calls_created_at", None),
            CallDriver::Provider => (
                "model_calls_provider_created",
                f.providers.map(|v| ("m.provider", v)),
            ),
            CallDriver::Model => (
                "model_calls_model_created",
                f.models.map(|v| ("m.requested_model", v)),
            ),
            CallDriver::Kind => ("model_calls_kind_created", f.kinds.map(|v| ("m.kind", v))),
            CallDriver::Unpriced => ("model_calls_unpriced_created", None),
            CallDriver::Known => ("model_calls_known_created", None),
        };
        // One branch per value of the driving list; `None` = a single branch.
        let branches: Vec<Option<&str>> = match driving {
            Some((_, values)) => values.iter().map(|v| Some(v.as_str())).collect(),
            None => vec![None],
        };
        if branches.is_empty() {
            return Ok(Vec::new());
        }
        let roots_json = f
            .roots
            .map(|r| serde_json::to_string(r).unwrap_or_default());
        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new("");
        for (i, value) in branches.iter().enumerate() {
            if i > 0 {
                qb.push(" UNION ALL ");
            }
            qb.push(
                "SELECT * FROM (SELECT m.call_id, m.created_at, c.root_id, m.owner_id, m.provider, \
                 m.requested_model, m.kind, m.status, m.returned_nanos, m.returned_currency, \
                 m.estimated_nanos, m.estimated_currency, m.input_tokens, m.output_tokens, \
                 m.cache_read_tokens, m.cache_write_tokens, \
                 m.cache_write_5m_tokens, m.cache_write_1h_tokens, m.unknown_reason, \
                 CASE WHEN m.returned_nanos IS NOT NULL THEN 0 WHEN m.estimated_nanos IS NOT NULL THEN 2 \
                      WHEN (m.input_tokens IS NOT NULL OR m.output_tokens IS NOT NULL) \
                           AND m.requested_model IN (SELECT value FROM json_each(",
            );
            qb.push_bind(f.priced);
            qb.push(")) THEN 2 ELSE 3 END AS basis FROM ");
            match (&f.driver, &roots_json) {
                (CallDriver::Roots, Some(roots)) => {
                    qb.push("(SELECT DISTINCT value FROM json_each(");
                    qb.push_bind(roots.as_str());
                    qb.push(
                        ")) r CROSS JOIN cost_owners c ON c.root_id = r.value \
                         CROSS JOIN model_calls m ON m.owner_id = c.id",
                    );
                }
                _ => {
                    qb.push(format_args!(
                        "model_calls m INDEXED BY {index} JOIN cost_owners c ON c.id = m.owner_id"
                    ));
                }
            }
            qb.push(" WHERE m.created_at < ");
            qb.push_bind(upper);
            qb.push(" AND m.created_at >= ");
            qb.push_bind(lower.unwrap_or(""));
            qb.push(" AND m.status <> 'not_dispatched'");
            if let (Some((col, _)), Some(v)) = (driving, value) {
                qb.push(format_args!(" AND {col} = "));
                qb.push_bind(*v);
            }
            let lists: [(&str, Option<&[String]>, bool); 4] = [
                ("c.root_id", f.roots, f.driver == CallDriver::Roots),
                ("m.provider", f.providers, f.driver == CallDriver::Provider),
                ("m.requested_model", f.models, f.driver == CallDriver::Model),
                ("m.kind", f.kinds, f.driver == CallDriver::Kind),
            ];
            for (col, values, driven) in lists {
                let Some(values) = values.filter(|_| !driven) else {
                    continue;
                };
                qb.push(format_args!(" AND {col} IN ("));
                let mut sep = qb.separated(", ");
                for v in values {
                    sep.push_bind(v.as_str());
                }
                qb.push(")");
            }
            if let Some(bases) = f.bases {
                qb.push(" AND basis IN (");
                let mut sep = qb.separated(", ");
                for b in bases {
                    sep.push_bind(i64::from(b.code()));
                }
                qb.push(")");
            }
            // The partial indexes' own predicates (`INDEXED BY` needs them in the WHERE).
            match f.driver {
                CallDriver::Unpriced => {
                    qb.push(" AND m.returned_nanos IS NULL AND m.estimated_nanos IS NULL");
                }
                CallDriver::Known => {
                    qb.push(" AND m.returned_nanos IS NOT NULL");
                }
                _ => {}
            }
            qb.push(" ORDER BY m.created_at DESC LIMIT ");
            qb.push_bind(i64::from(limit));
            qb.push(")");
        }
        if branches.len() > 1 {
            qb.push(" ORDER BY created_at DESC LIMIT ");
            qb.push_bind(i64::from(limit));
        }
        Ok(qb.build_query_as().fetch_all(&self.read).await?)
    }

    /// Batched session-descendant lineage, descendant whole-session `model_calls` totals,
    /// and window-scoped checkout-session `model_calls` totals for `windows`, used by
    /// per-task cost rollups.
    ///
    /// Runs at most four indexed queries (no N+1):
    /// 1. Recursive descendants in `cost_owners` (keeps tombstoned children).
    /// 2. Recursive descendants in `sessions` (covers live children without a `cost_owners` row).
    /// 3. Batched `GROUP BY owner_id` over `model_calls` for descendant sessions (whole-session).
    /// 4. Batched `json_each` join over `model_calls` for checkout windows, indexed by
    ///    `model_calls_created(owner_id, created_at)` and filtered to `[start_ms, end_ms]`.
    pub async fn session_cost_rollup_snapshot(
        &self,
        windows: &[SessionCostWindow],
    ) -> anyhow::Result<SessionRollupSnapshot> {
        if windows.is_empty() {
            return Ok(SessionRollupSnapshot::default());
        }
        let mut unique_windows: Vec<SessionCostWindow> = windows.to_vec();
        unique_windows.sort();
        unique_windows.dedup();

        let mut unique_roots: Vec<&str> =
            unique_windows.iter().map(|w| w.session.as_str()).collect();
        unique_roots.sort_unstable();
        unique_roots.dedup();
        let roots_json = serde_json::to_string(&unique_roots)?;

        let parse_ms = |ts: Option<&str>| -> Option<u64> {
            let dt = chrono::DateTime::parse_from_rfc3339(ts?).ok()?;
            u64::try_from(dt.timestamp_millis()).ok()
        };

        type LinkRow = (String, String, Option<String>);
        let owner_links: Vec<LinkRow> = sqlx::query_as(
            "WITH RECURSIVE tree(id, parent_id, depth) AS (
                 SELECT value, NULL, 0 FROM json_each(?1)
                 UNION ALL
                 SELECT c.id, c.parent_id, t.depth + 1
                 FROM cost_owners c
                 JOIN tree t ON c.parent_id = t.id
                 WHERE t.depth < ?2
             )
             SELECT DISTINCT t.id, t.parent_id, s.created_at
             FROM tree t
             LEFT JOIN sessions s ON s.id = t.id
             WHERE t.parent_id IS NOT NULL",
        )
        .bind(&roots_json)
        .bind(LINEAGE_MAX)
        .fetch_all(&self.read)
        .await?;

        let session_links: Vec<LinkRow> = sqlx::query_as(
            "WITH RECURSIVE tree(id, parent_id, depth) AS (
                 SELECT value, NULL, 0 FROM json_each(?1)
                 UNION ALL
                 SELECT s.id, s.parent, t.depth + 1
                 FROM sessions s
                 JOIN tree t ON s.parent = t.id
                 WHERE t.depth < ?2
             )
             SELECT DISTINCT t.id, t.parent_id, s.created_at
             FROM tree t
             LEFT JOIN sessions s ON s.id = t.id
             WHERE t.parent_id IS NOT NULL",
        )
        .bind(&roots_json)
        .bind(LINEAGE_MAX)
        .fetch_all(&self.read)
        .await?;

        let mut links: BTreeMap<(String, String), Option<u64>> = BTreeMap::new();
        for (id, parent_id, created_at) in owner_links.into_iter().chain(session_links) {
            let ts = parse_ms(created_at.as_deref());
            links
                .entry((id, parent_id))
                .and_modify(|prev| {
                    if prev.is_none() {
                        *prev = ts;
                    }
                })
                .or_insert(ts);
        }

        let mut descendant_ids: Vec<String> = links.keys().map(|(id, _)| id.clone()).collect();
        descendant_ids.sort_unstable();
        descendant_ids.dedup();

        let mut usage = HashMap::new();
        let mut first_call_ms: HashMap<String, u64> = HashMap::new();
        if !descendant_ids.is_empty() {
            let desc_json = serde_json::to_string(&descendant_ids)?;
            type UsageRow = (String, i64, i64, i64, Option<String>);
            let rows: Vec<UsageRow> = sqlx::query_as(
                "SELECT
                     owner_id,
                     COUNT(*) AS calls,
                     COALESCE(SUM(CASE WHEN input_tokens > 0 THEN input_tokens ELSE 0 END), 0),
                     COALESCE(SUM(CASE WHEN output_tokens > 0 THEN output_tokens ELSE 0 END), 0),
                     MIN(created_at)
                 FROM model_calls
                 WHERE owner_id IN (SELECT value FROM json_each(?1))
                   AND status <> ?2
                 GROUP BY owner_id",
            )
            .bind(&desc_json)
            .bind(CallStatus::NotDispatched.as_str())
            .fetch_all(&self.read)
            .await?;

            usage.reserve(rows.len());
            for (owner_id, calls, input_tokens, output_tokens, first_at) in rows {
                if let Some(ms) = parse_ms(first_at.as_deref()) {
                    first_call_ms.insert(owner_id.clone(), ms);
                }
                usage.insert(
                    owner_id,
                    SessionCallTotals {
                        calls: u64::try_from(calls).unwrap_or(0),
                        input_tokens: u64::try_from(input_tokens).unwrap_or(0),
                        output_tokens: u64::try_from(output_tokens).unwrap_or(0),
                    },
                );
            }
        }

        #[derive(Serialize)]
        struct WindowParam<'a> {
            idx: i64,
            owner_id: &'a str,
            start_ms: i64,
            end_ms: Option<i64>,
            min_ts: String,
            max_ts: String,
        }
        let utc_coarse_floor = |ms: u64| -> String {
            let secs = i64::try_from((ms / 1000).saturating_sub(1)).unwrap_or(0);
            chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0)
                .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S").to_string())
                .unwrap_or_default()
        };
        let utc_coarse_ceil = |ms: Option<u64>| -> String {
            match ms {
                Some(end_ms) => {
                    let secs = i64::try_from((end_ms / 1000).saturating_add(2)).unwrap_or(i64::MAX);
                    chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0)
                        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S").to_string())
                        .unwrap_or_else(|| "9999-12-31T23:59:59Z".to_owned())
                }
                None => "9999-12-31T23:59:59Z".to_owned(),
            }
        };
        let window_params: Vec<WindowParam<'_>> = unique_windows
            .iter()
            .enumerate()
            .map(|(idx, w)| WindowParam {
                idx: idx as i64,
                owner_id: &w.session,
                start_ms: i64::try_from(w.start_ms).unwrap_or(i64::MAX),
                end_ms: w.end_ms.and_then(|e| i64::try_from(e).ok()),
                min_ts: utc_coarse_floor(w.start_ms),
                max_ts: utc_coarse_ceil(w.end_ms),
            })
            .collect();
        let windows_json = serde_json::to_string(&window_params)?;

        type WindowUsageRow = (i64, i64, i64, i64);
        let window_rows: Vec<WindowUsageRow> = sqlx::query_as(
            "WITH w(idx, owner_id, start_ms, end_ms, min_ts, max_ts) AS (
                 SELECT
                     CAST(json_extract(value, '$.idx') AS INTEGER),
                     json_extract(value, '$.owner_id'),
                     CAST(json_extract(value, '$.start_ms') AS INTEGER),
                     CAST(json_extract(value, '$.end_ms') AS INTEGER),
                     json_extract(value, '$.min_ts'),
                     json_extract(value, '$.max_ts')
                 FROM json_each(?1)
             )
             SELECT
                 w.idx,
                 COUNT(*) AS calls,
                 COALESCE(SUM(CASE WHEN m.input_tokens > 0 THEN m.input_tokens ELSE 0 END), 0),
                 COALESCE(SUM(CASE WHEN m.output_tokens > 0 THEN m.output_tokens ELSE 0 END), 0)
             FROM w
             JOIN model_calls m
               ON m.owner_id = w.owner_id
              AND m.created_at BETWEEN w.min_ts AND w.max_ts
             WHERE m.status <> ?2
               AND CAST(ROUND(unixepoch(m.created_at, 'subsec') * 1000.0) AS INTEGER) >= w.start_ms
               AND (
                   w.end_ms IS NULL
                   OR CAST(ROUND(unixepoch(m.created_at, 'subsec') * 1000.0) AS INTEGER) <= w.end_ms
               )
             GROUP BY w.idx",
        )
        .bind(&windows_json)
        .bind(CallStatus::NotDispatched.as_str())
        .fetch_all(&self.read)
        .await?;

        let mut window_usage = HashMap::with_capacity(window_rows.len());
        for (idx, calls, input_tokens, output_tokens) in window_rows {
            if let Ok(i) = usize::try_from(idx)
                && let Some(win) = unique_windows.get(i)
            {
                window_usage.insert(
                    win.clone(),
                    SessionCallTotals {
                        calls: u64::try_from(calls).unwrap_or(0),
                        input_tokens: u64::try_from(input_tokens).unwrap_or(0),
                        output_tokens: u64::try_from(output_tokens).unwrap_or(0),
                    },
                );
            }
        }

        let descendants = links
            .into_iter()
            .map(|((id, parent_id), created_at_ms)| SessionDescendant {
                created_at_ms: created_at_ms.or_else(|| first_call_ms.get(&id).copied()),
                id,
                parent_id,
            })
            .collect();

        Ok(SessionRollupSnapshot {
            descendants,
            usage,
            window_usage,
        })
    }
}

/// One inclusive checkout window `[start_ms, end_ms]` for a checkout session.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionCostWindow {
    /// Checkout session id.
    pub session: String,
    /// Inclusive start timestamp (ms since epoch).
    pub start_ms: u64,
    /// Inclusive end timestamp (ms since epoch); `None` if still open.
    pub end_ms: Option<u64>,
}

/// One descendant link returned by [`Store::session_cost_rollup_snapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDescendant {
    /// Child session id.
    pub id: String,
    /// Direct parent session id.
    pub parent_id: String,
    /// Spawn timestamp (epoch ms), from `sessions.created_at` or earliest `model_calls.created_at`.
    pub created_at_ms: Option<u64>,
}

/// Per-session `model_calls` totals returned by [`Store::session_cost_rollup_snapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionCallTotals {
    /// Non-`not_dispatched` model calls.
    pub calls: u64,
    /// Sum of `input_tokens`.
    pub input_tokens: u64,
    /// Sum of `output_tokens`.
    pub output_tokens: u64,
}

/// Batched session-tree descendants, whole-session descendant totals, and window-scoped
/// checkout-session totals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionRollupSnapshot {
    /// Direct and transitive descendants of the requested root sessions.
    pub descendants: Vec<SessionDescendant>,
    /// Whole-session totals for descendant sessions.
    pub usage: HashMap<String, SessionCallTotals>,
    /// Window-scoped totals for each requested checkout window.
    pub window_usage: HashMap<SessionCostWindow, SessionCallTotals>,
}

/// The index a [`Store::cost_call_rows`] scan runs on (160 R2), chosen by
/// the caller from the cost cube's counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CallDriver {
    /// `model_calls_created_at`, newest first, every filter checked per row.
    Time,
    /// From the root list through `cost_owners_root` → `model_calls_created`
    /// (reads every row of those roots, then sorts: for small root sets).
    Roots,
    /// `model_calls_provider_created`, one branch per provider.
    Provider,
    /// `model_calls_model_created`, one branch per model id.
    Model,
    /// `model_calls_kind_created`, one branch per kind.
    Kind,
    /// `model_calls_unpriced_created` (only when `bases` is `[unpriced]`).
    Unpriced,
    /// `model_calls_known_created` (only when `bases` is `[known]`).
    Known,
}

/// One group of [`Store::cost_native`].
#[derive(FromRow)]
pub(crate) struct NativeGroup {
    /// `YYYY-MM-DDTHH` (UTC).
    pub(crate) hour: String,
    pub(crate) root_id: String,
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) kind: String,
    /// 0 known · 2 estimated · 3 no money.
    pub(crate) cls: i64,
    pub(crate) reason: Option<String>,
    pub(crate) solo: Option<String>,
    pub(crate) calls: i64,
    pub(crate) failed: i64,
    pub(crate) nanos: i64,
    pub(crate) input: i64,
    pub(crate) output: i64,
    pub(crate) cache_read: i64,
    pub(crate) cache_write: i64,
    pub(crate) cache_write_5m: Option<i64>,
    pub(crate) cache_write_1h: Option<i64>,
}

/// Select list and order shared by the two keep-warm reads below.
macro_rules! keep_warm_rows {
    ($root_filter:literal) => {
        concat!(
            "SELECT m.owner_id, c.root_id, \
                    COALESCE(m.provider, '') AS provider, \
                    COALESCE(m.requested_model, '') AS model, \
                    m.kind, m.created_at, \
                    CASE WHEN m.returned_nanos IS NOT NULL THEN 0 \
                         WHEN m.estimated_nanos IS NOT NULL THEN 2 ELSE 3 END AS cls, \
                    COALESCE(m.cache_read_tokens, 0) AS cache_read \
             FROM (SELECT DISTINCT owner_id FROM model_calls \
                   WHERE kind = 'keep_warm' AND status = 'settled' \
                     AND cache_read_tokens > 0) w \
             JOIN cost_owners c ON c.id = w.owner_id \
             JOIN model_calls m ON m.owner_id = w.owner_id \
             WHERE m.status = 'settled' AND m.kind IN ('round', 'keep_warm') ",
            $root_filter,
            " ORDER BY m.owner_id, m.created_at, m.call_id"
        )
    };
}
/// UNF-25: settled `round`/`keep_warm` calls of every owner with a successful
/// (`cache_read_tokens > 0`) settled `keep_warm` ping, in per-owner time order.
pub(crate) const KEEP_WARM_ROWS: &str = keep_warm_rows!("");
/// [`KEEP_WARM_ROWS`] narrowed to the roots in the JSON array `?1`.
pub(crate) const KEEP_WARM_ROWS_FOR_ROOTS: &str =
    keep_warm_rows!("AND c.root_id IN (SELECT value FROM json_each(?1))");

/// 01a25c7c-8688: one group of [`Store::cost_keep_warm_saved`].
pub(crate) struct KeepWarmSavedRow {
    /// `YYYY-MM-DDTHH` (UTC) of the warm real turn.
    pub(crate) hour: String,
    pub(crate) root_id: String,
    pub(crate) provider: String,
    pub(crate) model: String,
    /// 0 known · 2 estimated · 3 unpriced (same basis code as `NativeGroup::cls`).
    pub(crate) cls: i64,
    /// Summed `cache_read_tokens` on the next real turn after each successful ping.
    pub(crate) saved_read_tokens: i64,
}

/// One meter of [`Store::cost_meters`].
#[derive(FromRow)]
pub(crate) struct MeterInput {
    pub(crate) id: String,
    pub(crate) owner_id: String,
    pub(crate) root_id: String,
    pub(crate) origin: String,
    pub(crate) currency: String,
    pub(crate) baseline_nanos: i64,
    pub(crate) attributed_nanos: i64,
    pub(crate) updated_at: String,
    pub(crate) source_metadata: Option<String>,
    pub(crate) harness_model: Option<String>,
}

/// One turn of [`Store::cost_turns`].
#[derive(FromRow)]
pub(crate) struct TurnInput {
    pub(crate) owner_id: String,
    pub(crate) root_id: String,
    pub(crate) harness: String,
    pub(crate) model: Option<String>,
    pub(crate) input_tokens: i64,
    pub(crate) output_tokens: i64,
    pub(crate) cache_read_tokens: i64,
    pub(crate) cache_write_tokens: i64,
    pub(crate) at: String,
}

/// SQL-side filter of [`Store::cost_call_rows`].
#[derive(Clone, Copy)]
pub(crate) struct CallFilter<'a> {
    pub(crate) roots: Option<&'a [String]>,
    pub(crate) providers: Option<&'a [String]>,
    pub(crate) models: Option<&'a [String]>,
    pub(crate) kinds: Option<&'a [String]>,
    pub(crate) bases: Option<&'a [crate::costs::CostBasis]>,
    /// JSON array of catalog-priced model ids.
    pub(crate) priced: &'a str,
    /// The index the scan runs on.
    pub(crate) driver: CallDriver,
}

/// One row of [`Store::cost_call_rows`].
#[derive(FromRow)]
pub(crate) struct CallRowOut {
    pub(crate) call_id: String,
    pub(crate) created_at: String,
    pub(crate) root_id: String,
    pub(crate) owner_id: String,
    pub(crate) provider: Option<String>,
    pub(crate) requested_model: Option<String>,
    pub(crate) kind: String,
    pub(crate) status: String,
    pub(crate) returned_nanos: Option<i64>,
    pub(crate) returned_currency: Option<String>,
    pub(crate) estimated_nanos: Option<i64>,
    pub(crate) estimated_currency: Option<String>,
    pub(crate) input_tokens: Option<i64>,
    pub(crate) output_tokens: Option<i64>,
    pub(crate) cache_read_tokens: Option<i64>,
    pub(crate) cache_write_tokens: Option<i64>,
    pub(crate) cache_write_5m_tokens: Option<i64>,
    pub(crate) cache_write_1h_tokens: Option<i64>,
    pub(crate) unknown_reason: Option<String>,
    pub(crate) basis: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    async fn fresh() -> (Store, crate::TestDir) {
        let scratch = crate::test_dir("acct");
        let store = Store::open(&scratch.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        (store, scratch)
    }

    fn usd(amount: f64) -> Money {
        Money::from_f64(amount, "USD").unwrap()
    }

    async fn charge(store: &Store, owner: SessionId, obs: CostObservation) -> CallId {
        let call = store
            .reserve_call(owner, "req", 0, None, CallKind::Round, Some("p"), Some("m"))
            .await
            .unwrap();
        store.mark_dispatched(&call).await.unwrap();
        store
            .settle_call(&call, CallStatus::Settled, obs)
            .await
            .unwrap();
        call
    }

    fn returned(b: &CostBucket) -> Vec<(&str, u64)> {
        b.returned
            .iter()
            .map(|m| (m.currency.as_str(), m.nanos))
            .collect()
    }

    #[tokio::test]
    async fn worked_example_lineage_replay_tombstone_delete() {
        let (store, _dir) = fresh().await;
        let (r, c, g) = (SessionId::new(), SessionId::new(), SessionId::new());
        store.ensure_owner(r, None).await.unwrap();
        store.ensure_owner(c, Some(r)).await.unwrap();
        store.ensure_owner(g, Some(c)).await.unwrap();
        assert!(
            store
                .ensure_owner(SessionId::new(), Some(SessionId::new()))
                .await
                .is_err()
        );

        charge(
            &store,
            r,
            CostObservation {
                returned: Some(usd(0.10)),
                ..Default::default()
            },
        )
        .await;
        charge(
            &store,
            c,
            CostObservation {
                returned: Some(usd(0.20)),
                ..Default::default()
            },
        )
        .await;
        let gc = charge(
            &store,
            g,
            CostObservation {
                returned: Some(usd(0.30)),
                ..Default::default()
            },
        )
        .await;

        let rc = store.session_cost(r).await.unwrap().unwrap();
        assert_eq!(returned(&rc.direct), vec![("USD", 100_000_000)]);
        assert_eq!(returned(&rc.total), vec![("USD", 600_000_000)]);
        assert_eq!(rc.total.calls, 3);
        assert_eq!(rc.history_coverage, Coverage::Complete);
        assert_eq!(rc.children.len(), 1);
        assert_eq!(rc.children[0].session, c);
        assert_eq!(returned(&rc.children[0].total), vec![("USD", 500_000_000)]);
        let gcst = store.session_cost(g).await.unwrap().unwrap();
        assert_eq!(returned(&gcst.total), vec![("USD", 300_000_000)]);

        // Replay: same call_id settled again → totals unchanged, revisions of the chain bumped.
        let before = rc.revision;
        let bumped = store
            .settle_call(
                &gc,
                CallStatus::Settled,
                CostObservation {
                    returned: Some(usd(0.30)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(bumped.len(), 3);
        let rc = store.session_cost(r).await.unwrap().unwrap();
        assert_eq!(returned(&rc.total), vec![("USD", 600_000_000)]);
        assert_eq!(rc.total.calls, 3);
        assert!(rc.revision > before);

        store.tombstone_owner(g).await.unwrap();
        store.tombstone_owner(c).await.unwrap();
        let rc = store.session_cost(r).await.unwrap().unwrap();
        assert_eq!(returned(&rc.total), vec![("USD", 600_000_000)]);
        assert!(rc.children[0].deleted);
        // A late settlement on a tombstoned child bumps only live ancestors.
        let bumped = store
            .settle_call(
                &gc,
                CallStatus::Failed,
                CostObservation {
                    returned: Some(usd(0.30)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(bumped.iter().map(|(s, _)| *s).collect::<Vec<_>>(), vec![r]);

        // 160 H1: a root delete keeps the books — owners tombstoned, rows kept.
        store.tombstone_root(r).await.unwrap();
        let rc = store.session_cost(r).await.unwrap().unwrap();
        assert_eq!(returned(&rc.total), vec![("USD", 600_000_000)]);
        let (calls, live): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM model_calls), \
             (SELECT COUNT(*) FROM cost_owners WHERE deleted_at IS NULL)",
        )
        .fetch_one(&store.read)
        .await
        .unwrap();
        assert_eq!((calls, live), (3, 0));
    }

    #[tokio::test]
    async fn partition_returned_estimate_unavailable() {
        let (store, _dir) = fresh().await;
        let o = SessionId::new();
        store.ensure_owner(o, None).await.unwrap();
        charge(
            &store,
            o,
            CostObservation {
                returned: Some(usd(0.10)),
                estimated: Some(usd(9.0)),
                ..Default::default()
            },
        )
        .await;
        charge(
            &store,
            o,
            CostObservation {
                estimated: Some(usd(0.02)),
                input_tokens: Some(5),
                ..Default::default()
            },
        )
        .await;
        charge(&store, o, CostObservation::default()).await;
        let skipped = store
            .reserve_call(o, "req", 0, None, CallKind::Title, None, None)
            .await
            .unwrap();
        store
            .mark_not_dispatched(&skipped, "no model")
            .await
            .unwrap();
        let open = store
            .reserve_call(o, "req2", 0, None, CallKind::Round, None, None)
            .await
            .unwrap();
        store.mark_dispatched(&open).await.unwrap();
        assert_eq!(store.unresolve_open_calls().await.unwrap(), 1);

        let c = store.session_cost(o).await.unwrap().unwrap();
        assert_eq!(returned(&c.direct), vec![("USD", 100_000_000)]);
        assert_eq!(c.direct.estimated_for_unavailable, vec![usd(0.02)]);
        assert_eq!(c.direct.unavailable, 1);
        assert_eq!(c.direct.unresolved, 1);
        assert_eq!(c.direct.calls, 4);
        assert_eq!(c.direct.dispatched, 4);
        assert_eq!(c.direct.tokens.unknown_calls, 2);
        assert_eq!(c.direct.tokens.input, 5);
        assert!(
            store
                .settle_call(&skipped, CallStatus::Pending, CostObservation::default())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn meter_state_machine() {
        let (store, _dir) = fresh().await;
        let (r, child) = (SessionId::new(), SessionId::new());
        store.ensure_owner(r, None).await.unwrap();
        store.ensure_owner(child, Some(r)).await.unwrap();
        charge(
            &store,
            r,
            CostObservation {
                returned: Some(usd(0.10)),
                ..Default::default()
            },
        )
        .await;
        let upd = |amount: f64, cur: &str, new: bool| MeterUpdate {
            origin: "omp".into(),
            external_session: "ext-1".into(),
            cumulative: Money::from_f64(amount, cur).unwrap(),
            confirmed_new_session: new,
            report_id: None,
        };
        store
            .apply_meter(child, upd(0.20, "USD", true))
            .await
            .unwrap();
        assert!(
            store
                .apply_meter(child, upd(0.20, "USD", true))
                .await
                .unwrap()
                .is_empty()
        );
        let bumped = store
            .apply_meter(child, upd(0.35, "USD", true))
            .await
            .unwrap();
        assert_eq!(bumped.len(), 2);
        let rc = store.session_cost(r).await.unwrap().unwrap();
        assert_eq!(returned(&rc.total), vec![("USD", 450_000_000)]);
        assert_eq!(rc.children[0].scope, CostScope::OpaqueRemoteInclusive);
        assert_eq!(rc.children[0].total.calls, 0);
        assert_eq!(rc.remote_meter_gaps, 0);

        // Lower total: ambiguous, high water kept.
        store
            .apply_meter(child, upd(0.30, "USD", true))
            .await
            .unwrap();
        let rc = store.session_cost(r).await.unwrap().unwrap();
        assert_eq!(returned(&rc.total), vec![("USD", 450_000_000)]);
        assert_eq!(rc.remote_meter_gaps, 1);

        // Currency change: new epoch, grouped separately, boundary unknown.
        store
            .apply_meter(child, upd(1.0, "EUR", true))
            .await
            .unwrap();
        store
            .apply_meter(child, upd(1.5, "EUR", true))
            .await
            .unwrap();
        let cc = store.session_cost(child).await.unwrap().unwrap();
        assert_eq!(
            returned(&cc.direct),
            vec![("EUR", 500_000_000), ("USD", 350_000_000)]
        );
        assert_eq!(cc.remote_meter_gaps, 2);

        // Imported baseline: first observation attributes nothing.
        let other = SessionId::new();
        store.ensure_owner(other, None).await.unwrap();
        let imported = |amount: f64, report: &str| MeterUpdate {
            origin: "omp".into(),
            external_session: "ext-2".into(),
            cumulative: usd(amount),
            confirmed_new_session: false,
            report_id: Some(report.into()),
        };
        store.apply_meter(other, imported(0.50, "a")).await.unwrap();
        let oc = store.session_cost(other).await.unwrap().unwrap();
        assert_eq!(returned(&oc.direct), vec![("USD", 0)]);
        assert_eq!(oc.remote_meter_gaps, 1);
        assert!(
            store
                .apply_meter(other, imported(0.70, "a"))
                .await
                .unwrap()
                .is_empty()
        );
        store.apply_meter(other, imported(0.70, "b")).await.unwrap();
        let oc = store.session_cost(other).await.unwrap().unwrap();
        assert_eq!(returned(&oc.direct), vec![("USD", 200_000_000)]);
        assert!(store.apply_meter(r, imported(0.80, "c")).await.is_err());
    }

    /// An omp child's connect-time known-zero meter over an estimate-only
    /// native parent: the parent's total carries `returned == [USD 0]` beside
    /// its estimate, and the parent is bumped. The UI's cost pill must not let
    /// that zero hide the estimate.
    #[tokio::test]
    async fn zero_child_meter_beside_parent_estimate() {
        let (store, _dir) = fresh().await;
        let (parent, child) = (SessionId::new(), SessionId::new());
        store.ensure_owner(parent, None).await.unwrap();
        charge(
            &store,
            parent,
            CostObservation {
                estimated: Some(usd(0.25)),
                ..Default::default()
            },
        )
        .await;
        store.ensure_owner(child, Some(parent)).await.unwrap();
        let bumped = store
            .apply_meter(
                child,
                MeterUpdate {
                    origin: "omp".into(),
                    external_session: "ext-0".into(),
                    cumulative: usd(0.0),
                    confirmed_new_session: true,
                    report_id: None,
                },
            )
            .await
            .unwrap();
        assert!(bumped.iter().any(|(s, _)| *s == parent));
        let pc = store.session_cost(parent).await.unwrap().unwrap();
        assert_eq!(returned(&pc.total), vec![("USD", 0)]);
        assert_eq!(pc.total.estimated_for_unavailable, vec![usd(0.25)]);
    }

    /// 141 §7.6: a watch-only child's `counted` meter rows are stored with
    /// the `observed` scope and read back as such on the child and on the
    /// parent's `children[]`, while rolling up like any child's spend; the
    /// harness's own rows stay `opaque_remote_inclusive`.
    #[tokio::test]
    async fn observed_meter_rows_keep_their_scope_and_roll_up() {
        let (store, _dir) = fresh().await;
        let (acp, child) = (SessionId::new(), SessionId::new());
        store.ensure_owner(acp, None).await.unwrap();
        store.ensure_owner(child, Some(acp)).await.unwrap();
        let upd = |ext: &str, amount: f64| MeterUpdate {
            origin: "omp".into(),
            external_session: ext.into(),
            cumulative: Money::from_f64(amount, "USD").unwrap(),
            confirmed_new_session: true,
            report_id: None,
        };
        store.apply_meter(acp, upd("s1", 0.13948325)).await.unwrap();
        store
            .apply_observed_meter(child, upd("s1/ReadA", 0.1149025))
            .await
            .unwrap();
        store
            .apply_observed_meter(child, upd("s1/ReadA", 0.12128025))
            .await
            .unwrap();
        let c = store.session_cost(child).await.unwrap().unwrap();
        assert_eq!(c.scope, CostScope::Observed);
        assert_eq!(
            returned(&c.direct),
            vec![("USD", 121_280_250)],
            "high water once"
        );
        let p = store.session_cost(acp).await.unwrap().unwrap();
        assert_eq!(p.scope, CostScope::OpaqueRemoteInclusive);
        assert_eq!(p.children[0].scope, CostScope::Observed);
        assert_eq!(returned(&p.total), vec![("USD", 260_763_500)]);
    }

    fn guard_upd(amount: f64, cur: &str) -> MeterUpdate {
        MeterUpdate {
            origin: "omp".into(),
            external_session: "ext-1".into(),
            cumulative: Money::from_f64(amount, cur).unwrap(),
            confirmed_new_session: true,
            report_id: None,
        }
    }

    async fn meters(store: &Store) -> Vec<(i64, String, String, Option<String>)> {
        sqlx::query_as(
            "SELECT epoch, currency, coverage, source_metadata FROM remote_meters ORDER BY epoch",
        )
        .fetch_all(&store.read)
        .await
        .unwrap()
    }

    /// 75 §6: the connect-time zero row is currency-agnostic; a first report
    /// in EUR takes over the row instead of opening an imported epoch.
    #[tokio::test]
    async fn zero_baseline_takes_first_currency() {
        let (store, _dir) = fresh().await;
        let child = SessionId::new();
        store.ensure_owner(child, None).await.unwrap();
        store
            .apply_meter(child, guard_upd(0.0, "USD"))
            .await
            .unwrap();
        store
            .apply_meter(child, guard_upd(1.0, "EUR"))
            .await
            .unwrap();
        let rows = meters(&store).await;
        assert_eq!(rows.len(), 1, "no new epoch");
        assert_eq!(
            (rows[0].0, rows[0].1.as_str(), rows[0].2.as_str()),
            (0, "EUR", "complete")
        );
        let cost = store.session_cost(child).await.unwrap().unwrap();
        assert_eq!(
            cost.direct.returned,
            vec![Money::from_f64(1.0, "EUR").unwrap()]
        );
        assert_eq!(cost.remote_meter_gaps, 0);
        // After attribution a currency change still opens an epoch.
        store
            .apply_meter(child, guard_upd(0.5, "USD"))
            .await
            .unwrap();
        assert_eq!(meters(&store).await.len(), 2);
    }

    /// 75 §6: a monotone (omp-like) series keeps the epoch complete with its
    /// raw reports kept; two lower totals flag a suspected per-turn reporter.
    #[tokio::test]
    async fn lower_totals_flag_delta_suspected() {
        let (store, _dir) = fresh().await;
        let child = SessionId::new();
        store.ensure_owner(child, None).await.unwrap();
        for amount in [0.0, 0.2, 0.2, 0.35, 0.5] {
            store
                .apply_meter(child, guard_upd(amount, "USD"))
                .await
                .unwrap();
        }
        let cost = store.session_cost(child).await.unwrap().unwrap();
        assert_eq!(cost.remote_meter_gaps, 0);
        let meta = |rows: &[(i64, String, String, Option<String>)]| {
            MeterMetadata::parse(rows[0].3.as_deref())
        };
        let m = meta(&meters(&store).await);
        assert_eq!(m.reports.len(), 5);
        assert!(!m.delta_suspected);

        store
            .apply_meter(child, guard_upd(0.1, "USD"))
            .await
            .unwrap();
        let m = meta(&meters(&store).await);
        assert_eq!((m.lower_totals, m.delta_suspected), (1, false));
        assert!(
            !store
                .session_cost(child)
                .await
                .unwrap()
                .unwrap()
                .delta_suspected
        );
        store
            .apply_meter(child, guard_upd(0.2, "USD"))
            .await
            .unwrap();
        let rows = meters(&store).await;
        let m = meta(&rows);
        assert_eq!((m.lower_totals, m.delta_suspected), (2, true));
        assert_eq!(rows[0].2, "ambiguous");
        // The ring keeps the last eight reports only.
        for amount in [0.3, 0.4, 0.6] {
            store
                .apply_meter(child, guard_upd(amount, "USD"))
                .await
                .unwrap();
        }
        let m = meta(&meters(&store).await);
        assert_eq!(m.reports.len(), RAW_REPORTS);
        assert_eq!(m.reports.back().unwrap().amount, 600_000_000);
        // High water is still the rule: 0.6 > 0.5 attributed the delta, nothing summed.
        let cost = store.session_cost(child).await.unwrap().unwrap();
        assert_eq!(
            cost.direct.returned,
            vec![Money::from_f64(0.6, "USD").unwrap()]
        );
        assert!(
            cost.delta_suspected,
            "surfaced on the summary for the cost dialog"
        );
    }

    /// 128 Rev 3: local-day buckets, month to date, `unresolved` for calls
    /// without money, another currency counted but not summed, and owners
    /// attributed by root session (desk → agent, unattended root → routine,
    /// plain root → `you`, gone root → `other`).
    #[tokio::test]
    async fn spend_report_buckets_days_month_and_owners() {
        use chrono::{Datelike, Local};
        let (store, _dir) = fresh().await;
        let now = chrono::Utc::now();
        let now_ms = u64::try_from(now.timestamp_millis()).unwrap();
        let today = now.with_timezone(&Local).date_naive();
        let yesterday = now - chrono::Duration::days(1);
        // Outside every window (≤ 31 days) and outside this month.
        let long_ago = now - chrono::Duration::days(40);
        async fn at(store: &Store, call: &CallId, when: chrono::DateTime<chrono::Utc>) {
            sqlx::query("UPDATE model_calls SET created_at = ? WHERE call_id = ?")
                .bind(when.to_rfc3339())
                .bind(&call.0)
                .execute(&store.read)
                .await
                .unwrap();
        }
        let obs = |m: Option<Money>, estimated: bool| CostObservation {
            returned: (!estimated).then(|| m.clone()).flatten(),
            estimated: estimated.then(|| m.clone()).flatten(),
            ..Default::default()
        };

        // The user's own root: today $1.00, yesterday $0.50 (estimate), 40 days ago $10,
        // today EUR 3 (counted, not summed), today no money (unresolved).
        let me = SessionId::new();
        store
            .create_session(me, "m", None, None, None)
            .await
            .unwrap();
        store.set_title(me, "my chat").await.unwrap();
        charge(&store, me, obs(Some(usd(1.0)), false)).await;
        let c = charge(&store, me, obs(Some(usd(0.5)), true)).await;
        at(&store, &c, yesterday).await;
        let c = charge(&store, me, obs(Some(usd(10.0)), false)).await;
        at(&store, &c, long_ago).await;
        charge(
            &store,
            me,
            obs(Some(Money::from_f64(3.0, "EUR").unwrap()), false),
        )
        .await;
        charge(&store, me, obs(None, false)).await;

        // An agent's desk root with the call on a child: attributed to the root's desk.
        let (desk, child) = (SessionId::new(), SessionId::new());
        store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();
        store.set_desk(desk, Some("builder")).await.unwrap();
        store
            .create_session(child, "m", Some(desk), Some("sub"), None)
            .await
            .unwrap();
        charge(&store, child, obs(Some(usd(2.0)), false)).await;

        // A scheduler root: `unattended`, titled `<name> · <subject>`.
        let routine = SessionId::new();
        store
            .create_session(routine, "m", None, None, None)
            .await
            .unwrap();
        store.set_unattended(routine).await.unwrap();
        store.set_title(routine, "nightly · report").await.unwrap();
        charge(&store, routine, obs(Some(usd(0.25)), false)).await;

        // A root whose session row is gone but whose ledger remains.
        let gone = SessionId::new();
        store
            .create_session(gone, "m", None, None, None)
            .await
            .unwrap();
        charge(&store, gone, obs(Some(usd(0.1)), false)).await;
        sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(gone.to_string())
            .execute(&store.read)
            .await
            .unwrap();

        let r = store.spend_report(now_ms, 7, &[]).await.unwrap();
        assert_eq!(r.days.len(), 7);
        assert_eq!(r.days[6].day, today.format("%Y-%m-%d").to_string());
        assert_eq!(
            r.days[0].day,
            (today - chrono::Days::new(6))
                .format("%Y-%m-%d")
                .to_string()
        );
        let t = &r.days[6];
        assert!((t.usd - 3.35).abs() < 1e-9, "{t:?}");
        assert_eq!((t.calls, t.unresolved), (6, 1));
        let y = &r.days[5];
        assert!((y.usd - 0.5).abs() < 1e-9, "{y:?}");
        assert_eq!((y.calls, y.unresolved), (1, 0));
        assert!(r.days[..5].iter().all(|d| d.usd == 0.0 && d.calls == 0));

        // Month to date: today's rows, yesterday's only when it is this month, never the old one.
        let yesterday_in_month =
            yesterday.with_timezone(&Local).date_naive().month() == today.month();
        let month = 3.35 + if yesterday_in_month { 0.5 } else { 0.0 };
        assert_eq!(r.month.day, today.format("%Y-%m").to_string());
        assert!((r.month.usd - month).abs() < 1e-9, "{:?}", r.month);
        assert_eq!(r.month.unresolved, 1);

        let owners: Vec<(SpendOwnerKind, &str, f64, u32)> = r
            .owners
            .iter()
            .map(|o| (o.kind, o.name.as_str(), o.usd, o.calls))
            .collect();
        assert_eq!(
            owners,
            vec![
                (SpendOwnerKind::Agent, "builder", 2.0, 1),
                (SpendOwnerKind::User, "you", 1.5, 4),
                (SpendOwnerKind::Routine, "nightly", 0.25, 1),
                (SpendOwnerKind::Other, "other", 0.1, 1),
            ]
        );

        // `days` is clamped: 0 → one day (today), 99 → 31.
        assert_eq!(
            store.spend_report(now_ms, 0, &[]).await.unwrap().days.len(),
            1
        );
        assert_eq!(
            store
                .spend_report(now_ms, 99, &[])
                .await
                .unwrap()
                .days
                .len(),
            31
        );
    }

    /// 136 R-1: the cap is per night — spend before `since` is not counted.
    /// A $0.90 night followed by a fresh $1 cap: the first call goes out,
    /// settles at $0.20, and the call after it (estimate $0.20) is refused.
    #[tokio::test]
    async fn budget_spent_windows_from_since() {
        let (store, _dir) = fresh().await;
        let s = SessionId::new();
        store.ensure_owner(s, None).await.unwrap();
        charge(
            &store,
            s,
            CostObservation {
                returned: Some(usd(0.90)),
                ..Default::default()
            },
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let since = now();
        let cap = 1_000_000_000;
        let (spent, est) = store.budget_spent(s, "USD", "m", &since).await.unwrap();
        assert_eq!(spent, 0, "last night's $0.90 is not tonight's");
        assert!(spent + est <= cap, "the first call of the night goes out");
        charge(
            &store,
            s,
            CostObservation {
                returned: Some(usd(0.20)),
                ..Default::default()
            },
        )
        .await;
        let (spent, est) = store.budget_spent(s, "USD", "m", &since).await.unwrap();
        assert_eq!((spent, est), (200_000_000, 200_000_000));
        // The lifetime view (since the epoch) still sees both rows.
        let (all, _) = store
            .budget_spent(s, "USD", "m", "2000-01-01T00:00:00+00:00")
            .await
            .unwrap();
        assert_eq!(all, 1_100_000_000);
    }

    /// 136 R-27: a call in flight counts one estimate toward the spend, so
    /// concurrent side calls cannot each pass the guard against the same total.
    #[tokio::test]
    async fn budget_spent_counts_in_flight_calls_at_the_estimate() {
        let (store, _dir) = fresh().await;
        let s = SessionId::new();
        store.ensure_owner(s, None).await.unwrap();
        let since = "2000-01-01T00:00:00+00:00";
        charge(
            &store,
            s,
            CostObservation {
                returned: Some(usd(0.30)),
                ..Default::default()
            },
        )
        .await;
        let a = store
            .reserve_call(s, "r1", 0, None, CallKind::Dream, Some("p"), Some("m"))
            .await
            .unwrap();
        store.mark_dispatched(&a).await.unwrap();
        let _pending = store
            .reserve_call(s, "r2", 0, None, CallKind::Dream, Some("p"), Some("m"))
            .await
            .unwrap();
        let (spent, est) = store.budget_spent(s, "USD", "m", since).await.unwrap();
        assert_eq!(est, 300_000_000);
        assert_eq!(spent, 900_000_000, "settled + 2 in flight × estimate");
        // Settling the dispatched row swaps its estimate for the real cost.
        store
            .settle_call(
                &a,
                CallStatus::Settled,
                CostObservation {
                    returned: Some(usd(0.10)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let (spent, est) = store.budget_spent(s, "USD", "m", since).await.unwrap();
        assert_eq!(est, 100_000_000, "newest settled attempt");
        assert_eq!(spent, 300_000_000 + 100_000_000 + 100_000_000);
    }

    #[tokio::test]
    async fn tree_budget_spent_sums_whole_subtree_only() {
        let (store, _dir) = fresh().await;
        let root_a = SessionId::new();
        let child_a = SessionId::new();
        let grandchild_a = SessionId::new();
        let dead_child_a = SessionId::new();
        let root_b = SessionId::new();
        let child_b = SessionId::new();

        store.ensure_owner(root_a, None).await.unwrap();
        store.ensure_owner(child_a, Some(root_a)).await.unwrap();
        store
            .ensure_owner(grandchild_a, Some(child_a))
            .await
            .unwrap();
        store
            .ensure_owner(dead_child_a, Some(root_a))
            .await
            .unwrap();
        store.ensure_owner(root_b, None).await.unwrap();
        store.ensure_owner(child_b, Some(root_b)).await.unwrap();

        // Spend before `since` must be excluded from the windowed sum.
        charge(
            &store,
            child_a,
            CostObservation {
                returned: Some(usd(0.90)),
                ..Default::default()
            },
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let since = now();

        // Tree A: root $0.10 (estimated), child $0.20 (returned), grandchild $0.30 (returned),
        // tombstoned child $0.15 (returned), plus EUR $0.50 (ignored for USD).
        charge(
            &store,
            root_a,
            CostObservation {
                estimated: Some(usd(0.10)),
                ..Default::default()
            },
        )
        .await;
        charge(
            &store,
            child_a,
            CostObservation {
                returned: Some(usd(0.20)),
                ..Default::default()
            },
        )
        .await;
        charge(
            &store,
            grandchild_a,
            CostObservation {
                returned: Some(usd(0.30)),
                ..Default::default()
            },
        )
        .await;
        charge(
            &store,
            dead_child_a,
            CostObservation {
                returned: Some(usd(0.15)),
                ..Default::default()
            },
        )
        .await;
        let mut tx = store.begin_write().await.unwrap();
        tombstone_owner_in(&mut tx, dead_child_a).await.unwrap();
        tx.commit().await.unwrap();
        charge(
            &store,
            grandchild_a,
            CostObservation {
                returned: Some(Money::from_f64(0.50, "EUR").unwrap()),
                ..Default::default()
            },
        )
        .await;

        // Tree B: must be completely excluded from Tree A's total.
        charge(
            &store,
            root_b,
            CostObservation {
                returned: Some(usd(5.00)),
                ..Default::default()
            },
        )
        .await;
        charge(
            &store,
            child_b,
            CostObservation {
                returned: Some(usd(3.00)),
                ..Default::default()
            },
        )
        .await;

        // Without model filter: settled sum only, estimate 0.
        let (spent_no_model, est_none) = store
            .tree_budget_spent(root_a, "USD", None, &since)
            .await
            .unwrap();
        assert_eq!(
            (spent_no_model, est_none),
            (750_000_000, 0),
            "tree A settled spend = 0.10 + 0.20 + 0.30 + 0.15 = $0.75, excluding tree B and pre-since"
        );

        // With model filter "m": newest settled attempt in tree A is EUR ($0.50 EUR -> 0 for USD),
        // so add one newer USD attempt of "m" ($0.05) on grandchild_a to verify newest estimate.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        charge(
            &store,
            grandchild_a,
            CostObservation {
                returned: Some(usd(0.05)),
                ..Default::default()
            },
        )
        .await;
        let (spent, est) = store
            .tree_budget_spent(root_a, "USD", Some("m"), &since)
            .await
            .unwrap();
        assert_eq!(spent, 800_000_000, "tree A spend = $0.80");
        assert_eq!(est, 50_000_000, "newest settled USD estimate in tree A");

        // Verify tree B's total is isolated as well.
        let (spent_b, _) = store
            .tree_budget_spent(root_b, "USD", Some("m"), &since)
            .await
            .unwrap();
        assert_eq!(spent_b, 8_000_000_000, "tree B spend = $8.00");

        // Verify owner_root resolves the whole lineage.
        assert_eq!(store.owner_root(root_a).await.unwrap(), Some(root_a));
        assert_eq!(store.owner_root(child_a).await.unwrap(), Some(root_a));
        assert_eq!(store.owner_root(grandchild_a).await.unwrap(), Some(root_a));

        // Verify EXPLAIN QUERY PLAN uses indexes (cost_owners_root + model_calls_created),
        // with no full table SCAN.
        let plan_sum: Vec<(i64, i64, i64, String)> = sqlx::query_as(
            "EXPLAIN QUERY PLAN \
             SELECT COALESCE(SUM(CASE \
                WHEN m.returned_nanos IS NOT NULL THEN IIF(m.returned_currency = ?2, m.returned_nanos, 0) \
                WHEN m.estimated_currency = ?2 THEN m.estimated_nanos ELSE 0 END), 0), \
                COALESCE(SUM(m.status IN (?4, ?5)), 0) \
             FROM cost_owners c \
             CROSS JOIN model_calls m ON m.owner_id = c.id \
             WHERE c.root_id = ?1 AND m.created_at >= ?3",
        )
        .bind(root_a.to_string())
        .bind("USD")
        .bind(&since)
        .bind(CallStatus::Pending.as_str())
        .bind(CallStatus::Dispatched.as_str())
        .fetch_all(&store.read)
        .await
        .unwrap();
        let plan_text: String = plan_sum
            .iter()
            .map(|r| r.3.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(
            plan_text.contains("cost_owners_root"),
            "sum query must use cost_owners_root index: {plan_text}"
        );
        assert!(
            plan_text.contains("model_calls_created"),
            "sum query must use model_calls_created index: {plan_text}"
        );
        assert!(
            !plan_text.contains("SCAN "),
            "sum query must not full-scan any table: {plan_text}"
        );

        let plan_est: Vec<(i64, i64, i64, String)> = sqlx::query_as(
            "EXPLAIN QUERY PLAN \
             SELECT m.returned_nanos, m.returned_currency, m.estimated_nanos, m.estimated_currency \
             FROM cost_owners c \
             CROSS JOIN model_calls m ON m.owner_id = c.id \
             WHERE c.root_id = ?1 AND m.requested_model = ?2 AND m.status = ?3 \
             ORDER BY m.created_at DESC LIMIT 1",
        )
        .bind(root_a.to_string())
        .bind("m")
        .bind(CallStatus::Settled.as_str())
        .fetch_all(&store.read)
        .await
        .unwrap();
        let est_plan_text: String = plan_est
            .iter()
            .map(|r| r.3.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(
            !est_plan_text.contains("SCAN "),
            "estimate query must not full-scan any table: {est_plan_text}"
        );
    }

    #[test]
    fn tree_reservations_zero_estimate_release_does_not_drop_other_guards_bucket() {
        let tracker = Arc::new(TreeBudgetReservations::default());
        let root = SessionId::new();

        // Two concurrent guards with estimate == 0 share the same (root, "USD") bucket.
        let mut g1 = tracker.reserve(root, "USD".into(), 0);
        let mut g2 = tracker.reserve(root, "USD".into(), 0);

        // Interleaving: g1 releases BEFORE g2 commits its DB row.
        // Without live-guard tracking, g1's release sees (nanos=0, committed_rows=0)
        // and deletes the bucket, so g2.mark_row_committed() misses the bucket while
        // still setting g2.committed_row = true and later decrements g3's committed_rows.
        g1.release();
        g2.mark_row_committed();
        assert_eq!(
            tracker.snapshot(root, "USD"),
            (0, 1),
            "g2's committed_row must still be tracked after zero-estimate g1 released"
        );

        let mut g3 = tracker.reserve(root, "USD".into(), 100);
        g3.mark_row_committed();
        assert_eq!(tracker.snapshot(root, "USD"), (100, 2));

        g2.release();
        assert_eq!(
            tracker.snapshot(root, "USD"),
            (100, 1),
            "releasing g2 must not corrupt g3's committed_rows"
        );

        g3.release();
        assert_eq!(tracker.snapshot(root, "USD"), (0, 0));
        assert!(
            tracker.active.lock().is_empty(),
            "bucket removed once all live guards release"
        );
    }

    /// `(id, root_id, parent_id, history_coverage, tombstoned, hlc)` of every ledger row, by id.
    type OwnerRow = (String, String, Option<String>, String, bool, Option<String>);
    async fn owners(pool: &sqlx::SqlitePool) -> Vec<OwnerRow> {
        sqlx::query_as(
            "SELECT id, root_id, parent_id, history_coverage, deleted_at IS NOT NULL, hlc \
             FROM cost_owners ORDER BY id",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    /// 180 D1a: an owner with neither a ledger row nor a `sessions` row has
    /// nothing to derive from: the reservation is refused, naming the
    /// session, and nothing is written.
    #[tokio::test]
    async fn unknown_session_still_refuses() {
        let (store, _dir) = fresh().await;
        let ghost = SessionId::new();
        let e = store
            .reserve_call(ghost, "req", 0, None, CallKind::Round, Some("p"), Some("m"))
            .await
            .unwrap_err();
        assert_eq!(format!("{e:#}"), format!("session {ghost} has no row here"));
        let rows: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM model_calls), (SELECT COUNT(*) FROM cost_owners)",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(rows, (0, 0));
    }

    /// 180 D3 on a store like xeus' (replication with foreign keys off):
    /// sessions without ledger rows (a root and its child), calls, a meter
    /// and a remote turn of owners nobody registered, a ledger child whose
    /// parent never arrived. Opening it derives the sessions' stand-ins
    /// (parent first), tombstones a root for every other referenced id,
    /// leaves `foreign_key_check` empty, and the cost cube's join now counts
    /// every call; a second open changes nothing.
    #[tokio::test]
    async fn repair_backfills_orphans() {
        let dir = crate::test_dir("acct-repair");
        let path = dir.path().join("sessions.sqlite");
        let store = Store::open(&path, None).await.unwrap();
        let (r, c) = (SessionId::new(), SessionId::new());
        store
            .create_session(r, "m", None, None, None)
            .await
            .unwrap();
        store
            .create_session(c, "m", Some(r), None, None)
            .await
            .unwrap();
        store.close().await;
        let [r, c, call_only, meter_only, turn_only, parent, child] = [
            r.to_string(),
            c.to_string(),
            SessionId::new().to_string(),
            SessionId::new().to_string(),
            SessionId::new().to_string(),
            SessionId::new().to_string(),
            SessionId::new().to_string(),
        ];
        let raw = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&path)
                    .foreign_keys(false),
            )
            .await
            .unwrap();
        let seed = [
            "DELETE FROM cost_owners".to_owned(),
            format!(
                "INSERT INTO model_calls (call_id, owner_id, request_id, attempt, kind, status, coverage, created_at, returned_nanos, returned_currency) \
                 VALUES ('c1', '{r}', 'q', 0, 'round', 'settled', 'complete', '2026-11-07T17:00:00Z', 1000, 'USD'), \
                        ('c2', '{c}', 'q', 0, 'round', 'settled', 'complete', '2026-11-07T17:00:00Z', 1000, 'USD'), \
                        ('c3', '{c}', 'q', 1, 'round', 'settled', 'complete', '2026-11-07T17:00:00Z', 1000, 'USD'), \
                        ('c4', '{call_only}', 'q', 0, 'round', 'settled', 'complete', '2026-11-07T17:00:00Z', 1000, 'USD')"
            ),
            format!(
                "INSERT INTO remote_meters (id, owner_id, origin, external_session, epoch, source, currency, \
                 baseline_kind, scope, coverage, updated_at) \
                 VALUES ('meter', '{meter_only}', 'acp', 'ext', 1, 'usage', 'USD', 'zero', 'native', 'complete', '2026-11-07T17:00:00Z')"
            ),
            format!(
                "INSERT INTO remote_turns (owner_id, turn_id, harness, model, input_tokens, output_tokens, \
                 cache_read_tokens, cache_write_tokens, at) VALUES ('{turn_only}', 't', 'omp', NULL, 1, 1, 0, 0, '2026-11-07T17:00:00Z')"
            ),
            // A pre-180 orphan: written with 0052's stand-in triggers out of
            // the way (they would give the parent a stand-in at once), then
            // the migration's own SQL puts them back.
            "DROP TRIGGER cost_owners_parent_stand_in_insert".to_owned(),
            "DROP TRIGGER cost_owners_parent_stand_in_update".to_owned(),
            format!(
                "INSERT INTO cost_owners (id, root_id, parent_id, history_coverage, revision) \
                 VALUES ('{child}', '{parent}', '{parent}', 'complete', 3)"
            ),
        ];
        for sql in seed {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&raw)
                .await
                .unwrap();
        }
        sqlx::raw_sql(include_str!(
            "../../migrations/0052_cost_owner_parent_stand_in.sql"
        ))
        .execute(&raw)
        .await
        .unwrap();
        raw.close().await;

        let store = Store::open(&path, None).await.unwrap();
        let (unknown, stand_in) = (
            Coverage::Unknown.as_str().to_owned(),
            Some(STAND_IN_HLC.to_owned()),
        );
        let tomb = |id: &str| {
            (
                id.to_owned(),
                id.to_owned(),
                None,
                unknown.clone(),
                true,
                stand_in.clone(),
            )
        };
        let mut want = vec![
            (
                r.clone(),
                r.clone(),
                None,
                unknown.clone(),
                false,
                stand_in.clone(),
            ),
            (
                c,
                r.clone(),
                Some(r),
                unknown.clone(),
                false,
                stand_in.clone(),
            ),
            tomb(&call_only),
            tomb(&meter_only),
            tomb(&turn_only),
            tomb(&parent),
            (
                child,
                parent.clone(),
                Some(parent),
                "complete".to_owned(),
                false,
                None,
            ),
        ];
        want.sort();
        let first = owners(store.pool()).await;
        assert_eq!(first, want);
        let fk: Vec<(String, Option<i64>, String, i64)> =
            sqlx::query_as("PRAGMA foreign_key_check")
                .fetch_all(store.pool())
                .await
                .unwrap();
        assert!(
            fk.iter().all(|r| !matches!(
                r.0.as_str(),
                "cost_owners" | "model_calls" | "remote_meters" | "remote_turns"
            )),
            "{fk:?}"
        );
        let counted: i64 = store
            .cost_native(None, None)
            .await
            .unwrap()
            .iter()
            .map(|g| g.calls)
            .sum();
        assert_eq!(counted, 4, "the cube's join counts every call, none added");
        assert_eq!(
            store.cost_pre_ledger_sessions().await.unwrap(),
            0,
            "stand-ins and repaired roots are not 'no usage data' sessions"
        );
        store.close().await;

        let store = Store::open(&path, None).await.unwrap();
        assert_eq!(owners(store.pool()).await, first);
        assert_eq!(
            super::super::repair_cost_owners(store.pool())
                .await
                .unwrap(),
            OwnersRepaired::default()
        );
        store.close().await;
    }

    /// A store with the record replica attached to its write pool (what
    /// `replicate_records` does in the engine).
    async fn replicated(
        store: &Store,
        dir: &crate::TestDir,
    ) -> (std::sync::Arc<replica::Engine>, replica::ReplicaHandle) {
        let engine = replica::Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let handle = engine
            .attach(&store.write, &["projects", "cost_owners"])
            .await
            .unwrap();
        (engine, handle)
    }

    /// `(id, root_id, parent_id, history_coverage, tombstoned)`: the ledger
    /// as the cube reads it, without the stamp.
    async fn lineage(
        pool: &sqlx::SqlitePool,
    ) -> Vec<(String, String, Option<String>, String, bool)> {
        owners(pool)
            .await
            .into_iter()
            .map(|(a, b, c, d, e, _)| (a, b, c, d, e))
            .collect()
    }

    async fn ledger_fk_clean(pool: &sqlx::SqlitePool) -> bool {
        let fk: Vec<(String, Option<i64>, String, i64)> =
            sqlx::query_as("PRAGMA foreign_key_check")
                .fetch_all(pool)
                .await
                .unwrap();
        fk.iter().all(|r| {
            !matches!(
                r.0.as_str(),
                "cost_owners" | "model_calls" | "remote_meters" | "remote_turns"
            )
        })
    }

    /// 180 D1b: the record replica applies a batch's rows in pk order, so a
    /// child whose id sorts before its parent's (or a child from one origin
    /// whose parent is in another's batch) arrives first. It used to fail
    /// the parent FK and be skipped for good; the 0052 trigger gives the
    /// parent a stand-in, the child lands, and the parent's real row then
    /// overwrites the stand-in in place.
    #[tokio::test]
    async fn record_child_owner_before_its_parent_still_lands() {
        let (da, db) = (crate::test_dir("acct-rec-a"), crate::test_dir("acct-rec-b"));
        let a = Store::open(&da.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        let b = Store::open(&db.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        let (ea, ha) = replicated(&a, &da).await;
        let (eb, _hb) = replicated(&b, &db).await;
        let mut feed = ea.subscribe();
        let child = SessionId::new();
        let parent = SessionId::new();
        assert!(
            child.to_string() < parent.to_string(),
            "the child applies first"
        );
        a.ensure_owner(parent, None).await.unwrap();
        a.ensure_owner(child, Some(parent)).await.unwrap();
        ha.flush().await.unwrap();
        let mut batches = Vec::new();
        while let Ok(batch) = feed.try_recv() {
            batches.push(batch);
        }
        // Should the poll have split them, the child's batch goes first.
        for batch in batches.iter().rev() {
            assert!(eb.apply(batch).await.unwrap());
        }
        assert_eq!(lineage(b.pool()).await, lineage(a.pool()).await);
        let parent_hlc = owners(b.pool())
            .await
            .into_iter()
            .find(|o| o.0 == parent.to_string())
            .and_then(|o| o.5);
        assert_ne!(
            parent_hlc.as_deref(),
            Some(STAND_IN_HLC),
            "the real row replaced it"
        );
        assert!(ledger_fk_clean(b.pool()).await);
    }

    /// 180 item 2: the real row replaces a stand-in by `UPDATE` in place —
    /// a delete-and-insert would cascade (`remote_turns … ON DELETE
    /// CASCADE`) and wipe the taker's remote turns.
    #[tokio::test]
    async fn stand_in_replaced_by_the_real_row_keeps_remote_turns() {
        let (da, db) = (
            crate::test_dir("acct-turn-a"),
            crate::test_dir("acct-turn-b"),
        );
        let a = Store::open(&da.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        let b = Store::open(&db.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        let s = SessionId::new();
        a.create_session(s, "m", None, None, None).await.unwrap();
        // B holds the replicated session row, not its ledger row (removed
        // before B's replica attaches, so the removal is no change of its own).
        b.create_session(s, "m", None, None, None).await.unwrap();
        sqlx::query("DELETE FROM cost_owners")
            .execute(b.pool())
            .await
            .unwrap();
        let (ea, ha) = replicated(&a, &da).await;
        let (eb, _hb) = replicated(&b, &db).await;
        b.record_remote_turn(
            s,
            TurnId::new(),
            "omp",
            None,
            &crate::cost::TokenTotals::default(),
            false,
        )
        .await
        .unwrap();
        let stand_in = owners(b.pool()).await;
        assert_eq!(stand_in.len(), 1);
        assert_eq!(stand_in[0].5.as_deref(), Some(STAND_IN_HLC));

        // A's row predates A's attach: the announce is what ships it.
        let mut feed = ea.subscribe();
        assert_eq!(ha.announce_unstamped().await.unwrap(), 1);
        let mut applied = 0;
        while let Ok(batch) = feed.try_recv() {
            applied += usize::from(eb.apply(&batch).await.unwrap());
        }
        assert!(applied > 0);
        let turns: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM remote_turns")
            .fetch_one(b.pool())
            .await
            .unwrap();
        assert_eq!(turns, 1, "the taker's remote turn survived");
        let row = owners(b.pool()).await.remove(0);
        assert_eq!(row.3, Coverage::Complete.as_str(), "the origin's coverage");
        assert_ne!(row.5.as_deref(), Some(STAND_IN_HLC));
        assert!(ledger_fk_clean(b.pool()).await);
    }

    #[tokio::test]
    async fn unresolve_open_calls_skips_remote_owned_and_fenced_calls() {
        let dir = crate::test_dir("acct-unresolve-fence");
        let path = dir.path().join("sessions.sqlite");
        // Seed as engine "peer-a": create two sessions and open calls for them.
        let remote_sess = SessionId::new();
        let fenced_sess = SessionId::new();
        let remote_call;
        let fenced_call;
        {
            let a = Store::open(&path, Some(mesh::EngineId("peer-a".into())))
                .await
                .unwrap();
            a.create_session(remote_sess, "m", None, None, None)
                .await
                .unwrap();
            remote_call = a
                .reserve_call(
                    remote_sess,
                    "req-remote",
                    1,
                    None,
                    CallKind::Round,
                    None,
                    None,
                )
                .await
                .unwrap();
            a.create_session(fenced_sess, "m", None, None, None)
                .await
                .unwrap();
            fenced_call = a
                .reserve_call(
                    fenced_sess,
                    "req-fenced",
                    1,
                    None,
                    CallKind::Round,
                    None,
                    None,
                )
                .await
                .unwrap();
            a.close().await;
        }
        // Reopen as engine "local-b".
        let b = Store::open(&path, Some(mesh::EngineId("local-b".into())))
            .await
            .unwrap();
        // Make `fenced_sess` look locally owned in `sessions`, but fenced to
        // `peer-a` at a higher epoch in `session_epochs` (mirrors WriteTx::log).
        sqlx::query("UPDATE sessions SET owner = 'local-b', epoch = 1 WHERE id = ?")
            .bind(fenced_sess.to_string())
            .execute(b.pool())
            .await
            .unwrap();
        sqlx::query(
            "INSERT OR REPLACE INTO session_epochs (session_id, owner, epoch) VALUES (?, 'peer-a', 2)",
        )
        .bind(fenced_sess.to_string())
        .execute(b.pool())
        .await
        .unwrap();

        // Create a locally owned session with a pending call.
        let local_sess = SessionId::new();
        b.create_session(local_sess, "m", None, None, None)
            .await
            .unwrap();
        let local_call = b
            .reserve_call(
                local_sess,
                "req-local",
                1,
                None,
                CallKind::Round,
                None,
                None,
            )
            .await
            .unwrap();

        // `unresolve_open_calls` must succeed (no NotOwner rollback!), resolve
        // only the local call, and leave both remote/fenced calls pending.
        let resolved = b.unresolve_open_calls().await.unwrap();
        assert_eq!(resolved, 1);

        let status = |id: &CallId| {
            let pool = b.pool().clone();
            let cid = id.0.clone();
            async move {
                sqlx::query_scalar::<_, String>("SELECT status FROM model_calls WHERE call_id = ?")
                    .bind(cid)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(status(&local_call).await, CallStatus::Unresolved.as_str());
        assert_eq!(status(&remote_call).await, CallStatus::Pending.as_str());
        assert_eq!(status(&fenced_call).await, CallStatus::Pending.as_str());

        // Second call with only remote open calls remaining is a clean 0-row no-op.
        assert_eq!(b.unresolve_open_calls().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn session_cost_rollup_snapshot_batches_descendants_tombstones_and_tokens() {
        let (store, _dir) = fresh().await;
        let root = SessionId::new();
        let child = SessionId::new();
        let grandchild = SessionId::new();
        let unrelated = SessionId::new();

        store
            .create_session(root, "m", None, None, None)
            .await
            .unwrap();
        store
            .create_session(child, "m", Some(root), Some("c1"), None)
            .await
            .unwrap();
        store
            .create_session(grandchild, "m", Some(child), Some("gc1"), None)
            .await
            .unwrap();
        store
            .create_session(unrelated, "m", None, None, None)
            .await
            .unwrap();

        for (sid, inp, out) in [
            (root, 100u32, 40u32),
            (child, 200, 60),
            (grandchild, 50, 25),
            (unrelated, 999, 999),
        ] {
            let call = store
                .reserve_call(
                    sid,
                    &format!("req-{sid}"),
                    1,
                    None,
                    CallKind::Round,
                    None,
                    None,
                )
                .await
                .unwrap();
            store
                .settle_call(
                    &call,
                    CallStatus::Settled,
                    CostObservation {
                        input_tokens: Some(inp),
                        output_tokens: Some(out),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        // `not_dispatched` call must be excluded.
        let skipped = store
            .reserve_call(root, "req-skip", 1, None, CallKind::Round, None, None)
            .await
            .unwrap();
        store
            .mark_not_dispatched(&skipped, "cancelled")
            .await
            .unwrap();

        // Tombstone grandchild (delete its `sessions` row while keeping `cost_owners`).
        store.delete_session(grandchild).await.unwrap();

        let root_win = SessionCostWindow {
            session: root.to_string(),
            start_ms: 0,
            end_ms: None,
        };
        let snap = store
            .session_cost_rollup_snapshot(std::slice::from_ref(&root_win))
            .await
            .unwrap();

        assert_eq!(snap.descendants.len(), 2);
        let child_link = snap
            .descendants
            .iter()
            .find(|d| d.id == child.to_string())
            .expect("child descendant");
        assert_eq!(child_link.parent_id, root.to_string());
        assert!(child_link.created_at_ms.is_some());

        let gc_link = snap
            .descendants
            .iter()
            .find(|d| d.id == grandchild.to_string())
            .expect("tombstoned grandchild descendant");
        assert_eq!(gc_link.parent_id, child.to_string());
        assert!(
            gc_link.created_at_ms.is_some(),
            "tombstoned grandchild falls back to earliest model_calls.created_at"
        );

        assert_eq!(
            snap.window_usage.get(&root_win),
            Some(&SessionCallTotals {
                calls: 1,
                input_tokens: 100,
                output_tokens: 40,
            })
        );
        assert_eq!(
            snap.usage.get(&child.to_string()),
            Some(&SessionCallTotals {
                calls: 1,
                input_tokens: 200,
                output_tokens: 60,
            })
        );
        assert_eq!(
            snap.usage.get(&grandchild.to_string()),
            Some(&SessionCallTotals {
                calls: 1,
                input_tokens: 50,
                output_tokens: 25,
            })
        );
        assert!(!snap.usage.contains_key(&unrelated.to_string()));
    }

    #[tokio::test]
    async fn session_cost_rollup_snapshot_windows_checkout_calls_and_keeps_descendants_whole() {
        let (store, _dir) = fresh().await;
        let desk = SessionId::new();
        let child = SessionId::new();

        store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();
        store
            .create_session(child, "m", Some(desk), Some("c1"), None)
            .await
            .unwrap();

        let record_at =
            |sid: SessionId, req: &'static str, ts: &'static str, inp: u32, out: u32| {
                let store = store.clone();
                async move {
                    let call = store
                        .reserve_call(sid, req, 1, None, CallKind::Round, None, None)
                        .await
                        .unwrap();
                    store
                        .settle_call(
                            &call,
                            CallStatus::Settled,
                            CostObservation {
                                input_tokens: Some(inp),
                                output_tokens: Some(out),
                                ..Default::default()
                            },
                        )
                        .await
                        .unwrap();
                    sqlx::query("UPDATE model_calls SET created_at = ? WHERE call_id = ?")
                        .bind(ts)
                        .bind(&call.0)
                        .execute(store.pool())
                        .await
                        .unwrap();
                }
            };

        // Calls on `desk` across five timestamps:
        // - before win_a (10:00:00.000)
        // - at win_a start (10:00:10.000) & end (10:00:20.000)
        // - between win_a and win_b (10:00:30.000)
        // - inside win_b (10:00:45.500)
        // - after win_b (10:01:00.000)
        record_at(desk, "r-before", "2026-10-01T10:00:00.000+00:00", 1000, 100).await;
        record_at(desk, "r-a1", "2026-10-01T10:00:10.000+00:00", 100, 20).await;
        record_at(desk, "r-a2", "2026-10-01T10:00:20.000+00:00", 50, 10).await;
        record_at(desk, "r-mid", "2026-10-01T10:00:30.000+00:00", 9000, 900).await;
        record_at(desk, "r-b1", "2026-10-01T10:00:45.500+00:00", 300, 75).await;
        record_at(desk, "r-after", "2026-10-01T10:01:00.000+00:00", 8000, 800).await;
        // Descendant call at an arbitrary later time stays whole-session.
        record_at(child, "r-child", "2026-10-01T12:00:00.000+00:00", 40, 15).await;

        let ms = |s: &str| {
            u64::try_from(
                chrono::DateTime::parse_from_rfc3339(s)
                    .unwrap()
                    .timestamp_millis(),
            )
            .unwrap()
        };
        let win_a = SessionCostWindow {
            session: desk.to_string(),
            start_ms: ms("2026-10-01T10:00:10.000+00:00"),
            end_ms: Some(ms("2026-10-01T10:00:20.000+00:00")),
        };
        let win_b = SessionCostWindow {
            session: desk.to_string(),
            start_ms: ms("2026-10-01T10:00:40.000+00:00"),
            end_ms: Some(ms("2026-10-01T10:00:50.000+00:00")),
        };
        let win_open = SessionCostWindow {
            session: desk.to_string(),
            start_ms: ms("2026-10-01T10:00:40.000+00:00"),
            end_ms: None,
        };

        let snap = store
            .session_cost_rollup_snapshot(&[win_a.clone(), win_b.clone(), win_open.clone()])
            .await
            .unwrap();

        assert_eq!(
            snap.window_usage.get(&win_a),
            Some(&SessionCallTotals {
                calls: 2,
                input_tokens: 150,
                output_tokens: 30,
            })
        );
        assert_eq!(
            snap.window_usage.get(&win_b),
            Some(&SessionCallTotals {
                calls: 1,
                input_tokens: 300,
                output_tokens: 75,
            })
        );
        assert_eq!(
            snap.window_usage.get(&win_open),
            Some(&SessionCallTotals {
                calls: 2,
                input_tokens: 8300,
                output_tokens: 875,
            })
        );
        assert_eq!(
            snap.usage.get(&child.to_string()),
            Some(&SessionCallTotals {
                calls: 1,
                input_tokens: 40,
                output_tokens: 15,
            })
        );
    }

    // ---- UNF-25: WAL checkpoints vs the cost cube's keep-warm read ----

    /// The planner statistics of a real 20 GB store (333, 2026-12-18): ~55 calls
    /// per owner, ~667 per `kind`. With them SQLite drives the old correlated
    /// `EXISTS` through `model_calls_created (owner_id=?)`, the plan P50 ran.
    const REAL_STATS: &str = "DELETE FROM sqlite_stat1; INSERT INTO sqlite_stat1 VALUES \
        ('model_calls','model_calls_kind_created','254321 667 1'), \
        ('model_calls','model_calls_created','254321 55 1'), \
        ('model_calls','sqlite_autoindex_model_calls_1','254321 1'), \
        ('cost_owners','sqlite_autoindex_cost_owners_1','1640 1'), \
        ('cost_owners','cost_owners_root','1640 5');";

    /// A store shaped like P50's: one desk owner with `calls` settled `round`
    /// calls and no successful keep-warm ping (the old query read all of them for
    /// nothing), one small owner with a ping, and the real planner statistics.
    async fn desk_sized_store(calls: u32) -> (Store, crate::TestDir) {
        let (store, dir) = fresh().await;
        sqlx::query(
            "INSERT INTO cost_owners (id, root_id, history_coverage) VALUES \
             ('desk', 'desk', 'complete'), ('warm', 'warm', 'complete')",
        )
        .execute(&store.write)
        .await
        .unwrap();
        sqlx::query(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1) \
             INSERT INTO model_calls (call_id, owner_id, request_id, attempt, kind, status, \
                 coverage, created_at, cache_read_tokens, returned_nanos, returned_currency) \
             SELECT 'd' || i, 'desk', 'r' || i, 0, 'round', 'settled', 'complete', \
                 printf('2026-12-18T%02d:%02d:%02dZ', (i / 3600) % 24, (i / 60) % 60, i % 60), \
                 100, 1000, 'USD' FROM n",
        )
        .bind(calls)
        .execute(&store.write)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO model_calls (call_id, owner_id, request_id, attempt, kind, status, \
                 coverage, created_at, cache_read_tokens, returned_nanos, returned_currency) VALUES \
             ('w1', 'warm', 'w1', 0, 'keep_warm', 'settled', 'complete', '2026-12-18T00:00:00Z', 900, 10, 'USD'), \
             ('w2', 'warm', 'w2', 0, 'round', 'settled', 'complete', '2026-12-18T00:30:00Z', 800, 10, 'USD')",
        )
        .execute(&store.write)
        .await
        .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "ANALYZE; {REAL_STATS} CREATE TABLE unf25_bump(x); DROP TABLE unf25_bump;"
        )))
        .execute(&store.write)
        .await
        .unwrap();
        (store, dir)
    }

    /// UNF-25 root cause, pinned: with the real planner statistics the engine's
    /// read connection runs the keep-warm reads without a per-row subquery over
    /// `model_calls`. The correlated `EXISTS` it replaced planned as
    /// `SEARCH k EXISTS USING INDEX model_calls_created (owner_id=?)` inside the
    /// loop over every call: O(calls²) per owner, 8.7 h on P50.
    #[tokio::test]
    async fn keep_warm_reads_have_no_per_call_subquery() {
        let (store, _dir) = desk_sized_store(100).await;
        let mut conn = store.read.acquire().await.unwrap();
        for (sql, roots) in [
            (KEEP_WARM_ROWS, None),
            (KEEP_WARM_ROWS_FOR_ROOTS, Some(r#"["desk"]"#)),
        ] {
            let mut q = sqlx::query_as::<_, (i64, i64, i64, String)>(sqlx::AssertSqlSafe(format!(
                "EXPLAIN QUERY PLAN {sql}"
            )));
            if let Some(r) = roots {
                q = q.bind(r);
            }
            let plan: Vec<String> = q
                .fetch_all(&mut *conn)
                .await
                .unwrap()
                .into_iter()
                .map(|p| p.3)
                .collect();
            assert!(
                !plan
                    .iter()
                    .any(|d| d.contains("EXISTS") || d.contains("CORRELATED")),
                "keep-warm read re-scans model_calls per call: {plan:?}"
            );
            // The calls are read once, by owner, only for owners with a ping.
            assert!(
                plan.iter()
                    .any(|d| d.contains("USING INDEX model_calls_kind_created (kind=?)")),
                "{plan:?}"
            );
        }
        // And the answer is the same: only the warm owner's calls come back.
        let rows = sqlx::query(KEEP_WARM_ROWS)
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
    }

    /// UNF-25 mechanism: a reader holding a snapshot (what a long statement on
    /// the read pool holds) makes `wal_checkpoint(TRUNCATE)` report busy — a
    /// result row, not an error, which the old code discarded — and the WAL watch
    /// turns it into a warning. Once the reader ends, the same checkpoint completes
    /// and the WAL file is truncated.
    #[tokio::test]
    async fn truncate_checkpoint_reports_busy_while_a_reader_holds_a_snapshot() {
        use platform::wal::{Checkpoint, Finding, Mode, WalWatch};
        use sqlx::Connection as _;
        let (store, _dir) = desk_sized_store(10).await;
        let path = store.path.clone().unwrap();
        // Connection 1: the reader, on the engine's read pool, mid-snapshot.
        let mut reader = store.read.acquire().await.unwrap();
        sqlx::query("BEGIN").execute(&mut *reader).await.unwrap();
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_calls")
            .fetch_one(&mut *reader)
            .await
            .unwrap();
        assert_eq!(n, 12);
        // A commit after the reader's snapshot: frames the reader does not see.
        sqlx::query("UPDATE cost_owners SET revision = revision + 1")
            .execute(&store.write)
            .await
            .unwrap();
        // Connection 2: the checkpoint, without waiting (busy_timeout 0).
        let mut ck = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .busy_timeout(Duration::ZERO),
        )
        .await
        .unwrap();
        let (busy, log, done): (i64, i64, i64) = sqlx::query_as(Mode::Truncate.pragma())
            .fetch_one(&mut ck)
            .await
            .unwrap();
        let cp = Checkpoint::from_row(busy, log, done);
        assert!(
            cp.busy && !cp.complete(),
            "a held snapshot must block TRUNCATE: {cp:?}"
        );
        let findings = WalWatch::new("sessions.sqlite", &path).observe(Mode::Truncate, cp);
        assert!(
            matches!(
                findings.as_slice(),
                [Finding::Busy {
                    mode: Mode::Truncate,
                    ..
                }]
            ),
            "{findings:?}"
        );
        // The reader ends; the store's own checkpoint completes.
        sqlx::query("COMMIT").execute(&mut *reader).await.unwrap();
        drop(reader);
        ck.close().await.unwrap();
        let cp = store.wal_checkpoint(Mode::Truncate).await.unwrap().unwrap();
        assert!(cp.complete(), "{cp:?}");
        assert_eq!(platform::wal::wal_bytes(&path), Some(0));
    }

    /// UNF-25 end to end: while the cost cube's real readers run back to back on
    /// a desk-sized owner, the store's `wal_checkpoint(TRUNCATE)` (5 s busy
    /// timeout, as in the maintenance tick) completes every time and leaves an
    /// empty WAL. Before the fix one keep-warm read outlived the busy timeout, so
    /// the checkpoint reported busy and the WAL could never be reset.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn truncate_checkpoints_complete_while_the_cost_cube_reads() {
        use platform::wal::Mode;
        let (store, _dir) = desk_sized_store(12_000).await;
        let path = store.path.clone().unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reads = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut readers = Vec::new();
        for _ in 0..2 {
            let (store, stop, reads) = (store.clone(), stop.clone(), reads.clone());
            readers.push(tokio::spawn(async move {
                let desk = vec!["desk".to_owned()];
                while !stop.load(Ordering::Relaxed) {
                    store.cost_keep_warm_saved(None, None).await.unwrap();
                    store
                        .cost_keep_warm_saved(Some(desk.as_slice()), None)
                        .await
                        .unwrap();
                    store
                        .cost_native(Some(desk.as_slice()), None)
                        .await
                        .unwrap();
                    reads.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        for i in 0..4 {
            sqlx::query("UPDATE cost_owners SET revision = ? WHERE id = 'warm'")
                .bind(i)
                .execute(&store.write)
                .await
                .unwrap();
            let started = std::time::Instant::now();
            let cp = store.wal_checkpoint(Mode::Truncate).await.unwrap().unwrap();
            assert!(
                cp.complete(),
                "TRUNCATE {i} did not complete under the cube's readers after {:?}: {cp:?}",
                started.elapsed()
            );
            assert_eq!(platform::wal::wal_bytes(&path), Some(0));
        }
        stop.store(true, Ordering::Relaxed);
        for r in readers {
            r.await.unwrap();
        }
        assert!(reads.load(Ordering::Relaxed) >= 2, "the readers ran");
    }
}
