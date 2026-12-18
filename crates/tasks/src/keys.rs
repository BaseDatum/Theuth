//! Human-readable project-scoped task and item keys (`T-412`) (01a25b20-f612).
//!
//! ## One shared sequence per project
//!
//! - Every project gets a unique short key matching `[A-Z][A-Z0-9]{0,5}` (e.g. `Theuth` → `T`;
//!   unfiled tasks/items without a project use `UNF`).
//! - Tasks and items in a project draw from the **same** monotonic per-project sequence, so every
//!   key is strictly `<KEY>-<n>` (letters/digits before the hyphen, digits only after). A key such
//!   as `T-41` belongs to either a task or an item, and never both.
//!
//! ## Replication-safe numbering scheme (deterministic tiebreak + renumber on conflict)
//!
//! - When creating a task or item locally (online or offline), the node atomically mints
//!   `<KEY>-<n>` using `max(project_keys.next_num, max_existing + 1, max_alias + 1)` across both
//!   `tasks` and `items` and bumps `project_keys.next_num` monotonically so deleted numbers are
//!   never reused.
//! - While offline, the user immediately sees a clean sequential key (e.g. `T-42`).
//! - `project_keys.next_num` replicates with a MAX-wins [`replica::ColumnMerge`] policy
//!   (`MaxIntMergePolicy`).
//! - If two partitioned or concurrent nodes mint the same `<KEY>-<n>` before syncing (whether two
//!   tasks, two items, or a task and an item), both nodes run [`Store::reconcile_keys`] on replica
//!   apply: conflicting rows across `tasks UNION ALL items` are ordered deterministically by
//!   `(created_ms ASC, id ASC, kind ASC)`. The earliest row keeps `<KEY>-<n>` and each later one
//!   is renumbered strictly above `max_used` with an advanced HLC and flushed back. Because the
//!   winner is deterministic and renumbering strictly increases numbers, all nodes converge to
//!   distinct, collision-free keys across any partition topology.
//! - Moving a task or item to another project records its old key in `key_aliases` and mints a
//!   fresh key in the destination project so both old and new keys resolve.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use agent::project::{UNFILED_PROJECT_KEY, derive_project_key, validate_project_key};
use sqlx::SqliteConnection;

use crate::store::Store;
use crate::types::{ItemId, ResolvedKey, TaskId};

/// Sentinel `project_keys.project` value for unfiled (`project IS NULL`) tasks and items.
pub const UNFILED_SENTINEL: &str = "";

/// Minimum length for a unique UUID prefix lookup.
pub const MIN_UUID_PREFIX_LEN: usize = 8;

/// Maximum number of candidate keys accepted in a single `resolve_task_keys` batch call.
pub const MAX_BATCH_KEYS: usize = 200;

/// Parse a human-readable key into `(prefix, number)`.
///
/// Accepts case-insensitively `<KEY>-<n>`, where `<KEY>` matches `[A-Z][A-Z0-9]{0,5}` and `<n>`
/// is a positive integer (`>= 1`, digits only — never letters after the hyphen).
pub fn parse_key(raw: &str) -> Option<(String, u64)> {
    let s = raw.trim();
    let (prefix, digits) = s.split_once('-')?;
    let upper_prefix = prefix.to_ascii_uppercase();
    validate_project_key(&upper_prefix).ok()?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num: u64 = digits.parse().ok()?;
    if num == 0 {
        return None;
    }
    Some((upper_prefix, num))
}

/// Normalize a candidate key to canonical uppercase `<KEY>-<n>`, if syntactically valid.
pub fn normalize_key(raw: &str) -> Option<String> {
    let (prefix, num) = parse_key(raw)?;
    Some(format!("{prefix}-{num}"))
}

/// True when `raw` matches the human-readable key syntax (`<KEY>-<n>`).
pub fn is_key_syntax(raw: &str) -> bool {
    parse_key(raw).is_some()
}

/// True when `raw` looks like a UUID prefix (at least [`MIN_UUID_PREFIX_LEN`] hex/hyphen chars).
fn looks_like_uuid_prefix(raw: &str) -> bool {
    raw.len() >= MIN_UUID_PREFIX_LEN
        && raw.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        && raw.bytes().any(|b| b.is_ascii_hexdigit())
}

/// Strip a `theuth://tasks/` or `theuth://items/` deep-link prefix if present, plus any `#` or `?`
/// fragment/query suffix.
pub fn strip_theuth_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    for prefix in ["theuth://tasks/", "theuth://items/"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.split(['#', '?']).next().unwrap_or(rest).trim();
        }
    }
    trimmed
}

/// [`replica::ColumnMerge`] policy for the monotonic integer counter `project_keys.next_num`:
/// the strictly larger integer wins regardless of HLC order, breaking ties by HLC. Guarantees
/// deleted task/item numbers are never reused across peers.
struct MaxIntMergePolicy;

impl replica::ColumnMerge for MaxIntMergePolicy {
    fn wins(&self, ctx: &replica::ColumnMergeContext<'_>) -> bool {
        match (ctx.local_value, ctx.incoming_value) {
            (replica::ColumnValue::Int(local), replica::ColumnValue::Int(incoming)) => {
                if incoming != local {
                    *incoming > *local
                } else {
                    ctx.incoming_hlc > ctx.local_hlc
                }
            }
            (replica::ColumnValue::Null, replica::ColumnValue::Int(_)) => true,
            (replica::ColumnValue::Int(_), replica::ColumnValue::Null) => false,
            _ => ctx.incoming_hlc > ctx.local_hlc,
        }
    }
}

/// Monotonic MAX-wins merge policy for `project_keys.next_num`.
pub fn max_int_merge_policy() -> Arc<dyn replica::ColumnMerge> {
    Arc::new(MaxIntMergePolicy)
}

fn project_slot(project: Option<&str>) -> &str {
    project
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNFILED_SENTINEL)
}

async fn load_project_keys(
    conn: &mut SqliteConnection,
) -> anyhow::Result<HashMap<String, (String, i64)>> {
    let rows: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT project, key, next_num FROM project_keys")
            .fetch_all(conn)
            .await?;
    Ok(rows.into_iter().map(|(p, k, n)| (p, (k, n))).collect())
}

async fn max_used_num_for_prefix(conn: &mut SqliteConnection, prefix: &str) -> anyhow::Result<u64> {
    let like = format!("{prefix}-%");
    let task_keys: Vec<String> = sqlx::query_scalar("SELECT key FROM tasks WHERE key LIKE ?")
        .bind(&like)
        .fetch_all(&mut *conn)
        .await?;
    let item_keys: Vec<String> = sqlx::query_scalar("SELECT key FROM items WHERE key LIKE ?")
        .bind(&like)
        .fetch_all(&mut *conn)
        .await?;
    let aliases: Vec<String> = sqlx::query_scalar("SELECT key FROM key_aliases WHERE key LIKE ?")
        .bind(&like)
        .fetch_all(&mut *conn)
        .await?;
    let mut max_n = 0u64;
    for k in task_keys.into_iter().chain(item_keys).chain(aliases) {
        if let Some((p, n)) = parse_key(&k)
            && p == prefix
        {
            max_n = max_n.max(n);
        }
    }
    Ok(max_n)
}

async fn upsert_project_key_row(
    store: &Store,
    conn: &mut SqliteConnection,
    slot: &str,
    key: &str,
    next_num: i64,
    now_ms: u64,
) -> anyhow::Result<()> {
    let prev_hlc_text: Option<String> =
        sqlx::query_scalar("SELECT hlc FROM project_keys WHERE project = ?")
            .bind(slot)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
    let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
    let next_hlc = store.stamp_hlc(now_ms, prev_hlc.as_ref());
    sqlx::query(
        "INSERT INTO project_keys (project, key, next_num, updated_ms, hlc) \
         VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT(project) DO UPDATE SET \
         key = excluded.key, \
         next_num = CASE WHEN excluded.next_num > project_keys.next_num THEN excluded.next_num ELSE project_keys.next_num END, \
         updated_ms = excluded.updated_ms, \
         hlc = excluded.hlc",
    )
    .bind(slot)
    .bind(key)
    .bind(next_num)
    .bind(now_ms as i64)
    .bind(&next_hlc)
    .execute(conn)
    .await?;
    Ok(())
}

async fn ensure_project_key_in_tx(
    store: &Store,
    conn: &mut SqliteConnection,
    slot: &str,
    preferred: Option<&str>,
    now_ms: u64,
) -> anyhow::Result<(String, i64)> {
    let existing = load_project_keys(conn).await?;
    if let Some((k, next_num)) = existing.get(slot)
        && !k.is_empty()
    {
        return Ok((k.clone(), (*next_num).max(1)));
    }
    let mut used: HashSet<String> = existing
        .values()
        .map(|(k, _)| k.clone())
        .filter(|k| !k.is_empty())
        .collect();
    let chosen = if slot == UNFILED_SENTINEL {
        UNFILED_PROJECT_KEY.to_owned()
    } else if let Some(pref) = preferred.and_then(|p| validate_project_key(p).ok())
        && !used.contains(&pref)
    {
        pref
    } else {
        used.insert(UNFILED_PROJECT_KEY.to_owned());
        derive_project_key(slot, &used)
    };
    let next_num = (max_used_num_for_prefix(conn, &chosen).await? + 1) as i64;
    upsert_project_key_row(store, conn, slot, &chosen, next_num, now_ms).await?;
    Ok((chosen, next_num))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum EntityKind {
    Item,
    Task,
}

impl Store {
    /// Backfill `tasks.key` and `items.key` for any rows where `key IS NULL`, in one combined
    /// creation-order sequence (`created_ms ASC, id ASC, kind ASC`) per project. Idempotent and
    /// fast when nothing is missing.
    pub async fn backfill_keys(&self) -> anyhow::Result<u64> {
        let missing_tasks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE key IS NULL")
            .fetch_one(self.pool())
            .await?;
        let missing_items: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM items WHERE key IS NULL")
            .fetch_one(self.pool())
            .await?;
        if missing_tasks == 0 && missing_items == 0 {
            return Ok(0);
        }

        let now = platform::time::now_ms();
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;

        let mut project_first_ms: HashMap<String, i64> = HashMap::new();
        type BackfillRow = (i64, String, EntityKind, Option<String>, Option<String>);
        let mut combined: Vec<BackfillRow> = Vec::new();

        let task_rows: Vec<(String, Option<String>, i64, Option<String>)> = sqlx::query_as(
            "SELECT id, project, created_ms, hlc FROM tasks WHERE key IS NULL ORDER BY created_ms ASC, id ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
        for (id, proj, created_ms, hlc) in task_rows {
            let slot = project_slot(proj.as_deref()).to_owned();
            project_first_ms
                .entry(slot)
                .and_modify(|m| *m = (*m).min(created_ms))
                .or_insert(created_ms);
            combined.push((created_ms, id, EntityKind::Task, proj, hlc));
        }

        let item_rows: Vec<(String, Option<String>, i64, Option<String>)> = sqlx::query_as(
            "SELECT id, project, created_ms, hlc FROM items WHERE key IS NULL ORDER BY created_ms ASC, id ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
        for (id, proj, created_ms, hlc) in item_rows {
            let slot = project_slot(proj.as_deref()).to_owned();
            project_first_ms
                .entry(slot)
                .and_modify(|m| *m = (*m).min(created_ms))
                .or_insert(created_ms);
            combined.push((created_ms, id, EntityKind::Item, proj, hlc));
        }

        combined.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let mut slots: Vec<(String, i64)> = project_first_ms.into_iter().collect();
        slots.sort_by(|(a, a_ms), (b, b_ms)| {
            let a_unfiled = a == UNFILED_SENTINEL;
            let b_unfiled = b == UNFILED_SENTINEL;
            let a_theuth = a.eq_ignore_ascii_case("theuth");
            let b_theuth = b.eq_ignore_ascii_case("theuth");
            b_unfiled
                .cmp(&a_unfiled)
                .then_with(|| b_theuth.cmp(&a_theuth))
                .then_with(|| a_ms.cmp(b_ms))
                .then_with(|| a.cmp(b))
        });

        let mut counters: HashMap<String, (String, u64)> = HashMap::new();
        for (slot, _) in slots {
            let (prefix, stored_next) =
                ensure_project_key_in_tx(self, &mut tx, &slot, None, now).await?;
            let max_used = max_used_num_for_prefix(&mut tx, &prefix).await?;
            counters.insert(
                slot,
                (prefix, (stored_next.max(1) as u64).max(max_used + 1)),
            );
        }

        let mut changed = 0u64;
        for (_, id, kind, proj, prev_hlc_text) in combined {
            let slot = project_slot(proj.as_deref());
            let (prefix, next_num) = counters
                .get_mut(slot)
                .expect("project slot initialized above");
            let num = *next_num;
            *next_num += 1;
            let key = format!("{prefix}-{num}");
            let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
            let next_hlc = self.stamp_hlc(now, prev_hlc.as_ref());
            let sql = match kind {
                EntityKind::Task => {
                    "UPDATE tasks SET key = ?, hlc = ? WHERE id = ? AND key IS NULL"
                }
                EntityKind::Item => {
                    "UPDATE items SET key = ?, hlc = ? WHERE id = ? AND key IS NULL"
                }
            };
            sqlx::query(sql)
                .bind(&key)
                .bind(&next_hlc)
                .bind(&id)
                .execute(&mut *tx)
                .await?;
            changed += 1;
        }

        for (slot, (prefix, next_num)) in counters {
            upsert_project_key_row(self, &mut tx, &slot, &prefix, next_num as i64, now).await?;
        }

        tx.commit().await?;
        Ok(changed)
    }

    /// Set or update the short key for `project` in `project_keys` (called when `agent::projects`
    /// creates/updates a project's key). Existing task/item keys keep resolving; new tasks/items
    /// in `project` mint under `key`.
    pub async fn set_project_key(
        &self,
        project: &str,
        key: &str,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        let key = validate_project_key(key).map_err(anyhow::Error::msg)?;
        let slot = project_slot(Some(project));
        anyhow::ensure!(slot != UNFILED_SENTINEL, "project name must not be empty");
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let existing = load_project_keys(&mut tx).await?;
        if let Some((other, _)) = existing
            .iter()
            .find(|(p, (k, _))| p.as_str() != slot && k == &key)
        {
            anyhow::bail!("project key {key:?} is already used by project {other:?}");
        }
        let prev = existing.get(slot);
        let max_used = max_used_num_for_prefix(&mut tx, &key).await?;
        let next_num = prev.map_or(1, |(_, n)| *n).max((max_used + 1) as i64);
        upsert_project_key_row(self, &mut tx, slot, &key, next_num, now_ms).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Read the current short key configured for `project` in `project_keys`, if any.
    pub async fn project_key(&self, project: Option<&str>) -> anyhow::Result<Option<String>> {
        let slot = project_slot(project);
        let k: Option<String> =
            sqlx::query_scalar("SELECT key FROM project_keys WHERE project = ?")
                .bind(slot)
                .fetch_optional(self.pool())
                .await?;
        Ok(k.filter(|s| !s.is_empty()))
    }

    /// Resolve a project reference by name or short project key (`"Theuth"` or `"T"`).
    /// `""` or `"none"` (case-insensitive) unfiles (`Ok(Ok(None))`).
    /// Exact project-name matches in `project_keys` take precedence over key matches;
    /// `"UNF"` (when no project is named `"UNF"`) unfiles (`Ok(Ok(None))`).
    /// An unknown valid name is returned as-is so implicit projects derive a key via
    /// `derive_project_key` on mint.
    pub async fn resolve_project_ref(
        &self,
        raw: &str,
    ) -> anyhow::Result<Result<Option<String>, String>> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            return Ok(Ok(None));
        }
        let norm = match agent::project::normalize_project(Some(trimmed)) {
            Ok(Some(n)) => n,
            Ok(None) => return Ok(Ok(None)),
            Err(e) => return Ok(Err(e)),
        };
        let mut conn = self.pool().acquire().await?;
        let existing = load_project_keys(&mut conn).await?;
        if existing.contains_key(&norm) && norm != UNFILED_SENTINEL {
            return Ok(Ok(Some(norm)));
        }
        let upper = norm.to_ascii_uppercase();
        if validate_project_key(&upper).is_ok() {
            if let Some((proj, _)) = existing.iter().find(|(_, (k, _))| k == &upper) {
                if proj == UNFILED_SENTINEL {
                    return Ok(Ok(None));
                }
                return Ok(Ok(Some(proj.clone())));
            }
            if upper == UNFILED_PROJECT_KEY {
                return Ok(Ok(None));
            }
        }
        Ok(Ok(Some(norm)))
    }

    /// Atomically mint the next shared `<KEY>-<n>` in `project` inside an open write transaction
    /// (never reusing deleted or aliased numbers across tasks or items).
    async fn mint_key_in_tx(
        &self,
        conn: &mut SqliteConnection,
        project: Option<&str>,
        now_ms: u64,
    ) -> anyhow::Result<String> {
        let slot = project_slot(project);
        let (prefix, stored_next) =
            ensure_project_key_in_tx(self, conn, slot, None, now_ms).await?;
        let max_used = max_used_num_for_prefix(conn, &prefix).await?;
        let num = (stored_next.max(1) as u64).max(max_used + 1);
        let key = format!("{prefix}-{num}");
        upsert_project_key_row(self, conn, slot, &prefix, (num + 1) as i64, now_ms).await?;
        Ok(key)
    }

    /// Atomically mint the next `<KEY>-<n>` for a new task in `project` (never reusing deleted
    /// or aliased numbers).
    pub async fn mint_task_key(
        &self,
        project: Option<&str>,
        now_ms: u64,
    ) -> anyhow::Result<String> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let key = self.mint_key_in_tx(&mut tx, project, now_ms).await?;
        tx.commit().await?;
        Ok(key)
    }

    /// Atomically mint the next `<KEY>-<n>` for a new item in `project` inside an open write
    /// transaction (draws from the same per-project counter as tasks).
    pub(crate) async fn mint_item_key_in_tx(
        &self,
        conn: &mut SqliteConnection,
        project: Option<&str>,
        now_ms: u64,
    ) -> anyhow::Result<String> {
        self.mint_key_in_tx(conn, project, now_ms).await
    }

    /// Atomically mint the next `<KEY>-<n>` for a new item in `project` (draws from the same
    /// per-project counter as tasks).
    pub async fn mint_item_key(
        &self,
        project: Option<&str>,
        now_ms: u64,
    ) -> anyhow::Result<String> {
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let key = self.mint_key_in_tx(&mut tx, project, now_ms).await?;
        tx.commit().await?;
        Ok(key)
    }

    /// Record an old key in `key_aliases` so it continues to resolve to `target_id` after
    /// moving projects.
    pub async fn add_key_alias(
        &self,
        old_key: &str,
        kind: &str,
        target_id: &str,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        let normalized =
            normalize_key(old_key).unwrap_or_else(|| old_key.trim().to_ascii_uppercase());
        if normalized.is_empty() {
            return Ok(());
        }
        let mut conn = self.pool().acquire().await?;
        let prev_hlc_text: Option<String> =
            sqlx::query_scalar("SELECT hlc FROM key_aliases WHERE key = ?")
                .bind(&normalized)
                .fetch_optional(&mut *conn)
                .await?
                .flatten();
        let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
        let next_hlc = self.stamp_hlc(now_ms, prev_hlc.as_ref());
        sqlx::query(
            "INSERT INTO key_aliases (key, kind, target_id, created_ms, hlc) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT(key) DO UPDATE SET \
             kind = excluded.kind, target_id = excluded.target_id, \
             created_ms = excluded.created_ms, hlc = excluded.hlc",
        )
        .bind(&normalized)
        .bind(kind)
        .bind(target_id)
        .bind(now_ms as i64)
        .bind(&next_hlc)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    async fn find_item_name_by_key(&self, norm: &str) -> anyhow::Result<Option<String>> {
        if let Some(name) = sqlx::query_scalar::<_, String>(
            "SELECT name FROM items WHERE key = ? ORDER BY created_ms ASC, id ASC LIMIT 1",
        )
        .bind(norm)
        .fetch_optional(self.pool())
        .await?
        {
            return Ok(Some(name));
        }
        let alias_name = sqlx::query_scalar::<_, String>(
            "SELECT i.name FROM key_aliases a \
             INNER JOIN items i ON i.id = a.target_id \
             WHERE a.kind = 'item' AND a.key = ? LIMIT 1",
        )
        .bind(norm)
        .fetch_optional(self.pool())
        .await?;
        Ok(alias_name)
    }

    async fn find_task_title_by_key(&self, norm: &str) -> anyhow::Result<Option<String>> {
        if let Some(title) = sqlx::query_scalar::<_, String>(
            "SELECT title FROM tasks WHERE key = ? ORDER BY created_ms ASC, id ASC LIMIT 1",
        )
        .bind(norm)
        .fetch_optional(self.pool())
        .await?
        {
            return Ok(Some(title));
        }
        let alias_title = sqlx::query_scalar::<_, String>(
            "SELECT t.title FROM key_aliases a \
             INNER JOIN tasks t ON t.id = a.target_id \
             WHERE a.kind = 'task' AND a.key = ? LIMIT 1",
        )
        .bind(norm)
        .fetch_optional(self.pool())
        .await?;
        Ok(alias_title)
    }

    /// Resolve a task reference (`T-412`, case-insensitive alias, full UUID, unique ≥8-char
    /// UUID prefix, or `theuth://tasks/T-412`) to its canonical [`TaskId`].
    ///
    /// Returns a clear `"<KEY> is an item"` error when the reference belongs to an item.
    pub async fn resolve_task_id(&self, raw: &str) -> anyhow::Result<Result<TaskId, String>> {
        let trimmed = strip_theuth_prefix(raw);
        if trimmed.is_empty() {
            return Ok(Err("no such task: empty id".to_owned()));
        }
        // 1. Exact UUID / id match in tasks.
        if let Some(id) = sqlx::query_scalar::<_, String>("SELECT id FROM tasks WHERE id = ?")
            .bind(trimmed)
            .fetch_optional(self.pool())
            .await?
        {
            return Ok(Ok(TaskId(id)));
        }
        // 2. Human-readable key match (current key, then alias), case-insensitive.
        if let Some(norm) = normalize_key(trimmed) {
            if let Some(id) = sqlx::query_scalar::<_, String>(
                "SELECT id FROM tasks WHERE key = ? ORDER BY created_ms ASC, id ASC LIMIT 1",
            )
            .bind(&norm)
            .fetch_optional(self.pool())
            .await?
            {
                return Ok(Ok(TaskId(id)));
            }
            if let Some(id) = sqlx::query_scalar::<_, String>(
                "SELECT a.target_id FROM key_aliases a \
                 INNER JOIN tasks t ON t.id = a.target_id \
                 WHERE a.kind = 'task' AND a.key = ? LIMIT 1",
            )
            .bind(&norm)
            .fetch_optional(self.pool())
            .await?
            {
                return Ok(Ok(TaskId(id)));
            }
            if let Some(item_name) = self.find_item_name_by_key(&norm).await? {
                return Ok(Err(format!(
                    "{norm} is an item ({item_name:?}), not a task; use an item tool instead"
                )));
            }
        }
        // 3. Unique UUID prefix match (≥ 8 chars).
        if looks_like_uuid_prefix(trimmed) {
            let lower = trimmed.to_ascii_lowercase();
            let pattern = format!("{lower}%");
            let matches: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM tasks WHERE lower(id) LIKE ? ORDER BY id ASC LIMIT 2",
            )
            .bind(&pattern)
            .fetch_all(self.pool())
            .await?;
            match matches.len() {
                1 => return Ok(Ok(TaskId(matches.into_iter().next().unwrap()))),
                2 => {
                    return Ok(Err(format!(
                        "task id prefix {trimmed:?} is ambiguous (matches multiple tasks)"
                    )));
                }
                _ => {}
            }
            // Check if the UUID actually belongs to an item.
            if let Some(item_name) =
                sqlx::query_scalar::<_, String>("SELECT name FROM items WHERE id = ?")
                    .bind(trimmed)
                    .fetch_optional(self.pool())
                    .await?
            {
                return Ok(Err(format!(
                    "{trimmed} is an item ({item_name:?}), not a task; use an item tool instead"
                )));
            }
        }
        Ok(Err(format!("no such task: {trimmed}")))
    }

    /// Resolve an item reference (`T-7`, case-insensitive alias, full UUID, unique ≥8-char
    /// UUID prefix, or `theuth://items/T-7` / `theuth://tasks/T-7`) to its canonical [`ItemId`].
    ///
    /// Returns a clear `"<KEY> is a task"` error when the reference belongs to a task.
    pub async fn resolve_item_id(&self, raw: &str) -> anyhow::Result<Result<ItemId, String>> {
        let trimmed = strip_theuth_prefix(raw);
        if trimmed.is_empty() {
            return Ok(Err("no such item: empty id".to_owned()));
        }
        // 1. Exact id match in items.
        if let Some(id) = sqlx::query_scalar::<_, String>("SELECT id FROM items WHERE id = ?")
            .bind(trimmed)
            .fetch_optional(self.pool())
            .await?
        {
            return Ok(Ok(ItemId(id)));
        }
        // 2. Human-readable key match (current key, then alias), case-insensitive.
        if let Some(norm) = normalize_key(trimmed) {
            if let Some(id) = sqlx::query_scalar::<_, String>(
                "SELECT id FROM items WHERE key = ? ORDER BY created_ms ASC, id ASC LIMIT 1",
            )
            .bind(&norm)
            .fetch_optional(self.pool())
            .await?
            {
                return Ok(Ok(ItemId(id)));
            }
            if let Some(id) = sqlx::query_scalar::<_, String>(
                "SELECT a.target_id FROM key_aliases a \
                 INNER JOIN items i ON i.id = a.target_id \
                 WHERE a.kind = 'item' AND a.key = ? LIMIT 1",
            )
            .bind(&norm)
            .fetch_optional(self.pool())
            .await?
            {
                return Ok(Ok(ItemId(id)));
            }
            if let Some(task_title) = self.find_task_title_by_key(&norm).await? {
                return Ok(Err(format!(
                    "{norm} is a task ({task_title:?}), not an item; use a task tool instead"
                )));
            }
        }
        // 3. Unique UUID prefix match (≥ 8 chars).
        if looks_like_uuid_prefix(trimmed) {
            let lower = trimmed.to_ascii_lowercase();
            let pattern = format!("{lower}%");
            let matches: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM items WHERE lower(id) LIKE ? ORDER BY id ASC LIMIT 2",
            )
            .bind(&pattern)
            .fetch_all(self.pool())
            .await?;
            match matches.len() {
                1 => return Ok(Ok(ItemId(matches.into_iter().next().unwrap()))),
                2 => {
                    return Ok(Err(format!(
                        "item id prefix {trimmed:?} is ambiguous (matches multiple items)"
                    )));
                }
                _ => {}
            }
            // Check if the UUID actually belongs to a task.
            if let Some(task_title) =
                sqlx::query_scalar::<_, String>("SELECT title FROM tasks WHERE id = ?")
                    .bind(trimmed)
                    .fetch_optional(self.pool())
                    .await?
            {
                return Ok(Err(format!(
                    "{trimmed} is a task ({task_title:?}), not an item; use a task tool instead"
                )));
            }
        }
        Ok(Err(format!("no such item: {trimmed}")))
    }

    /// Resolve a batch of candidate human-readable task/item keys (for UI linkification).
    /// Unknown keys (and invalid syntax such as `-I`) are omitted from the returned map.
    pub async fn resolve_keys_batch(
        &self,
        keys: &[String],
    ) -> anyhow::Result<BTreeMap<String, ResolvedKey>> {
        let mut out = BTreeMap::new();
        let mut seen = HashSet::new();
        for raw in keys.iter().take(MAX_BATCH_KEYS) {
            let trimmed = raw.trim();
            if trimmed.is_empty() || !seen.insert(trimmed.to_owned()) {
                continue;
            }
            let Some(norm) = normalize_key(trimmed) else {
                continue;
            };
            // 1. Live task with this key.
            if let Some((id, current_key, title)) = sqlx::query_as::<_, (String, Option<String>, String)>(
                "SELECT id, key, title FROM tasks WHERE key = ? ORDER BY created_ms ASC, id ASC LIMIT 1",
            )
            .bind(&norm)
            .fetch_optional(self.pool())
            .await?
            {
                out.insert(
                    trimmed.to_owned(),
                    ResolvedKey {
                        kind: "task".to_owned(),
                        id,
                        key: current_key.unwrap_or(norm),
                        title,
                    },
                );
                continue;
            }
            // 2. Live item with this key.
            if let Some((id, current_key, name)) = sqlx::query_as::<_, (String, Option<String>, String)>(
                "SELECT id, key, name FROM items WHERE key = ? ORDER BY created_ms ASC, id ASC LIMIT 1",
            )
            .bind(&norm)
            .fetch_optional(self.pool())
            .await?
            {
                out.insert(
                    trimmed.to_owned(),
                    ResolvedKey {
                        kind: "item".to_owned(),
                        id,
                        key: current_key.unwrap_or(norm),
                        title: name,
                    },
                );
                continue;
            }
            // 3. Task alias (moved project).
            if let Some((id, current_key, title)) =
                sqlx::query_as::<_, (String, Option<String>, String)>(
                    "SELECT t.id, t.key, t.title FROM key_aliases a \
                 INNER JOIN tasks t ON t.id = a.target_id \
                 WHERE a.kind = 'task' AND a.key = ? LIMIT 1",
                )
                .bind(&norm)
                .fetch_optional(self.pool())
                .await?
            {
                out.insert(
                    trimmed.to_owned(),
                    ResolvedKey {
                        kind: "task".to_owned(),
                        id,
                        key: current_key.unwrap_or(norm),
                        title,
                    },
                );
                continue;
            }
            // 4. Item alias (moved project).
            if let Some((id, current_key, name)) =
                sqlx::query_as::<_, (String, Option<String>, String)>(
                    "SELECT i.id, i.key, i.name FROM key_aliases a \
                 INNER JOIN items i ON i.id = a.target_id \
                 WHERE a.kind = 'item' AND a.key = ? LIMIT 1",
                )
                .bind(&norm)
                .fetch_optional(self.pool())
                .await?
            {
                out.insert(
                    trimmed.to_owned(),
                    ResolvedKey {
                        kind: "item".to_owned(),
                        id,
                        key: current_key.unwrap_or(norm),
                        title: name,
                    },
                );
            }
        }
        Ok(out)
    }

    /// Deterministically resolve any duplicate task/item keys introduced by concurrent or
    /// partitioned creation across mesh nodes (including task-vs-item collisions on the shared
    /// per-project sequence), and backfill any replicated rows missing a key.
    ///
    /// Tiebreak: `(created_ms ASC, id ASC, kind ASC)`. The earliest task/item keeps the colliding
    /// key; each later one is renumbered strictly above `max_used` across both `tasks` and `items`
    /// for its prefix and its HLC is advanced past its previous stamp so the fix propagates
    /// cleanly via `replica::attach`.
    pub async fn reconcile_keys(&self, now_ms: u64) -> anyhow::Result<u64> {
        let mut changed = self.backfill_keys().await?;

        // Fast read-only check across BOTH tasks and items before taking a write lock.
        let has_dups: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM (
                    SELECT key FROM tasks WHERE key IS NOT NULL
                    UNION ALL
                    SELECT key FROM items WHERE key IS NOT NULL
                )
                GROUP BY key
                HAVING COUNT(*) > 1
            )",
        )
        .fetch_one(self.pool())
        .await?;
        if !has_dups {
            return Ok(changed);
        }

        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;

        let dup_keys: Vec<String> = sqlx::query_scalar(
            "SELECT key FROM (
                SELECT key FROM tasks WHERE key IS NOT NULL
                UNION ALL
                SELECT key FROM items WHERE key IS NOT NULL
            )
            GROUP BY key
            HAVING COUNT(*) > 1
            ORDER BY key ASC",
        )
        .fetch_all(&mut *tx)
        .await?;

        type DupKeyRow = (String, String, Option<String>, i64, Option<String>);
        for dup_key in dup_keys {
            let rows: Vec<DupKeyRow> = sqlx::query_as(
                "SELECT 'item' AS kind, id, project, created_ms, hlc FROM items WHERE key = ? \
                 UNION ALL \
                 SELECT 'task' AS kind, id, project, created_ms, hlc FROM tasks WHERE key = ? \
                 ORDER BY created_ms ASC, id ASC, kind ASC",
            )
            .bind(&dup_key)
            .bind(&dup_key)
            .fetch_all(&mut *tx)
            .await?;
            // First row (earliest created_ms, smallest id) keeps `dup_key`.
            for (kind, id, project, _, prev_hlc_text) in rows.into_iter().skip(1) {
                let slot = project_slot(project.as_deref());
                let (default_prefix, stored_next) =
                    ensure_project_key_in_tx(self, &mut tx, slot, None, now_ms).await?;
                let prefix = parse_key(&dup_key)
                    .map(|(p, _)| p)
                    .unwrap_or(default_prefix);
                let max_used = max_used_num_for_prefix(&mut tx, &prefix).await?;
                let next_num = (stored_next.max(1) as u64).max(max_used + 1);
                let new_key = format!("{prefix}-{next_num}");
                let prev_hlc = prev_hlc_text.as_deref().and_then(replica::Hlc::parse);
                let next_hlc = self.stamp_hlc(now_ms, prev_hlc.as_ref());
                let sql = if kind == "item" {
                    "UPDATE items SET key = ?, hlc = ? WHERE id = ?"
                } else {
                    "UPDATE tasks SET key = ?, hlc = ? WHERE id = ?"
                };
                sqlx::query(sql)
                    .bind(&new_key)
                    .bind(&next_hlc)
                    .bind(&id)
                    .execute(&mut *tx)
                    .await?;
                upsert_project_key_row(self, &mut tx, slot, &prefix, (next_num + 1) as i64, now_ms)
                    .await?;
                changed += 1;
            }
        }

        tx.commit().await?;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::config::TasksConfig;
    use crate::ledger::Ledger;
    use crate::thread::Thread;
    use crate::types::{
        ItemCreate, ItemPatch, Owner, TaskCreate, TaskPatch, TaskState, WakeReason,
    };

    struct NoopThread;

    #[async_trait::async_trait]
    impl Thread for NoopThread {
        async fn create(&self, _: &str, _: &str, _: &str, _: Option<&str>) -> Option<String> {
            None
        }
        async fn set_home(&self, _: &str, _: &str) {}
        async fn append(&self, _: &str, _: &str) {}
        async fn read(&self, _: &str) -> Option<String> {
            None
        }
        async fn headings(&self, _: &str) -> Result<Option<document::DocHeadings>, String> {
            Ok(None)
        }
    }

    async fn test_ledger() -> (Ledger, tempfile::TempDir, Arc<AtomicU64>) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("tasks.sqlite")).await.unwrap();
        let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
        let c = clock.clone();
        let ledger = Ledger::new(
            store,
            TasksConfig::default(),
            Arc::new(NoopThread),
            Arc::new(move || c.fetch_add(10, Ordering::SeqCst)),
            "node-test".into(),
        );
        (ledger, dir, clock)
    }

    fn mk_create(title: &str, project: Option<&str>) -> TaskCreate {
        TaskCreate {
            state: TaskState::Todo,
            title: title.into(),
            brief: "brief".into(),
            owner: Owner::User,
            reviewer: None,
            parent: None,
            project: project.map(str::to_owned),
            where_: None,
            harness: None,
            external: vec![],
            done_when: None,
            attachments: vec![],
            priority: None,
            blockers: vec![],
            accent: None,
            why: None,
            item: None,
            graph: None,
            params: BTreeMap::new(),
            assign: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn backfill_numbers_in_creation_order_per_project() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("tasks.sqlite");
        let store = Store::open(&db_path).await.unwrap();

        // Insert legacy tasks and items with key = NULL out of creation order across two projects + unfiled.
        // In "Theuth", creation order interleaves items and tasks in ONE shared sequence:
        //   1000: item-1 -> T-1
        //   1500: task-1 -> T-2
        //   2000: item-2 -> T-3
        //   2500: task-2 -> T-4
        //   3000: task-3 -> T-5
        let rows = [
            (
                "01900000-0000-7000-8000-000000000003",
                "Theuth third",
                Some("Theuth"),
                3_000i64,
            ),
            (
                "01900000-0000-7000-8000-000000000001",
                "Theuth first",
                Some("Theuth"),
                1_500i64,
            ),
            (
                "01900000-0000-7000-8000-000000000002",
                "Theuth second",
                Some("Theuth"),
                2_500i64,
            ),
            (
                "01900000-0000-7000-8000-000000000005",
                "Alpha second",
                Some("Alpha"),
                5_000i64,
            ),
            (
                "01900000-0000-7000-8000-000000000004",
                "Alpha first",
                Some("Alpha"),
                4_000i64,
            ),
            (
                "01900000-0000-7000-8000-000000000006",
                "Unfiled one",
                None,
                6_000i64,
            ),
        ];
        for (id, title, proj, created_ms) in rows {
            sqlx::query(
                "INSERT INTO tasks (id, key, title, brief, owner, state, created_by, created_ms, updated_ms) \
                 VALUES (?, NULL, ?, '', 'user', 'todo', 'user', ?, ?)",
            )
            .bind(id)
            .bind(title)
            .bind(created_ms)
            .bind(created_ms)
            .execute(store.pool())
            .await
            .unwrap();
            if let Some(p) = proj {
                sqlx::query("UPDATE tasks SET project = ? WHERE id = ?")
                    .bind(p)
                    .bind(id)
                    .execute(store.pool())
                    .await
                    .unwrap();
            }
        }
        // Also insert two legacy items with key = NULL interleaved in creation order.
        for (id, name, created_ms) in [
            (
                "01900000-0000-7000-8000-100000000002",
                "Second item",
                2_000i64,
            ),
            (
                "01900000-0000-7000-8000-100000000001",
                "First item",
                1_000i64,
            ),
        ] {
            sqlx::query(
                "INSERT INTO items (id, key, project, name, outcome, owner, is_upkeep, created_ms, updated_ms) \
                 VALUES (?, NULL, 'Theuth', ?, '', 'user', 0, ?, ?)",
            )
            .bind(id)
            .bind(name)
            .bind(created_ms)
            .bind(created_ms)
            .execute(store.pool())
            .await
            .unwrap();
        }

        let changed = store.backfill_keys().await.unwrap();
        assert_eq!(changed, 8);

        assert_eq!(
            store
                .get_item(&ItemId("01900000-0000-7000-8000-100000000001".into()))
                .await
                .unwrap()
                .unwrap()
                .key
                .as_deref(),
            Some("T-1")
        );
        assert_eq!(
            store
                .get(&TaskId("01900000-0000-7000-8000-000000000001".into()))
                .await
                .unwrap()
                .unwrap()
                .key
                .as_deref(),
            Some("T-2")
        );
        assert_eq!(
            store
                .get_item(&ItemId("01900000-0000-7000-8000-100000000002".into()))
                .await
                .unwrap()
                .unwrap()
                .key
                .as_deref(),
            Some("T-3")
        );
        assert_eq!(
            store
                .get(&TaskId("01900000-0000-7000-8000-000000000002".into()))
                .await
                .unwrap()
                .unwrap()
                .key
                .as_deref(),
            Some("T-4")
        );
        assert_eq!(
            store
                .get(&TaskId("01900000-0000-7000-8000-000000000003".into()))
                .await
                .unwrap()
                .unwrap()
                .key
                .as_deref(),
            Some("T-5")
        );
        assert_eq!(
            store
                .get(&TaskId("01900000-0000-7000-8000-000000000004".into()))
                .await
                .unwrap()
                .unwrap()
                .key
                .as_deref(),
            Some("A-1")
        );
        assert_eq!(
            store
                .get(&TaskId("01900000-0000-7000-8000-000000000005".into()))
                .await
                .unwrap()
                .unwrap()
                .key
                .as_deref(),
            Some("A-2")
        );
        assert_eq!(
            store
                .get(&TaskId("01900000-0000-7000-8000-000000000006".into()))
                .await
                .unwrap()
                .unwrap()
                .key
                .as_deref(),
            Some("UNF-1")
        );
    }

    #[tokio::test]
    async fn create_assigns_next_number_and_never_reuses_after_delete() {
        let (ledger, _dir, _) = test_ledger().await;
        // First task in "Theuth" auto-creates Upkeep (T-1), then gets T-2.
        let t1 = ledger
            .create(
                mk_create("one", Some("Theuth")),
                "user",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let t2 = ledger
            .create(
                mk_create("two", Some("Theuth")),
                "user",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let item = ledger
            .create_item(
                ItemCreate {
                    name: "shared seq item".into(),
                    outcome: "outcome".into(),
                    project: Some("Theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let t3 = ledger
            .create(
                mk_create("three", Some("Theuth")),
                "user",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        assert_eq!(t1.key.as_deref(), Some("T-2"));
        assert_eq!(t2.key.as_deref(), Some("T-3"));
        assert_eq!(item.key.as_deref(), Some("T-4"));
        assert_eq!(t3.key.as_deref(), Some("T-5"));

        // Delete the highest-numbered task directly from the store; next create MUST NOT reuse T-5.
        sqlx::query("DELETE FROM tasks WHERE id = ?")
            .bind(&t3.id.0)
            .execute(ledger.store.pool())
            .await
            .unwrap();

        let t4 = ledger
            .create(
                mk_create("four", Some("Theuth")),
                "user",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        assert_eq!(t4.key.as_deref(), Some("T-6"));
    }

    #[tokio::test]
    async fn resolve_by_key_uuid_prefix_theuth_link_and_unknown_error() {
        let (mut ledger, _dir, _) = test_ledger().await;
        let mut c1 = mk_create("first", Some("Theuth"));
        c1.item = Some("none".into());
        let t1 = ledger
            .create(c1, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let mut c2 = mk_create("second", Some("Theuth"));
        c2.item = Some("none".into());
        let t2 = ledger
            .create(c2, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t1.key.as_deref(), Some("T-1"));
        assert_eq!(t2.key.as_deref(), Some("T-2"));

        // Key, lowercase key, theuth:// link, full UUID, and unique >=8-char prefix all resolve.
        assert_eq!(ledger.get(&TaskId("T-1".into())).await.unwrap().id, t1.id);
        assert_eq!(ledger.get(&TaskId("t-1".into())).await.unwrap().id, t1.id);
        assert_eq!(
            ledger
                .get(&TaskId("theuth://tasks/T-1".into()))
                .await
                .unwrap()
                .id,
            t1.id
        );
        assert_eq!(ledger.get(&t1.id).await.unwrap().id, t1.id);
        let prefix = &t1.id.0[..18];
        assert_eq!(
            ledger.get(&TaskId(prefix.to_owned())).await.unwrap().id,
            t1.id
        );

        // Keys also work in parent, blockers, update, and move_to.
        let mut child_in = mk_create("child", Some("Theuth"));
        child_in.item = Some("none".into());
        child_in.parent = Some(TaskId("T-1".into()));
        child_in.blockers = vec!["T-2".into()];
        let child = ledger
            .create(child_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(child.parent.as_ref(), Some(&t1.id));
        assert_eq!(child.blockers, vec![t2.id.0.clone()]);

        let moved = ledger
            .move_to(
                &TaskId("T-1".into()),
                TaskState::Doing,
                None,
                None,
                None,
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(moved.id, t1.id);
        assert_eq!(moved.state, TaskState::Doing);

        // Unknown key returns a clear error.
        let err = ledger.get(&TaskId("T-999".into())).await.unwrap_err();
        assert!(
            err.contains("no such task") && err.contains("T-999"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn moved_task_resolves_by_old_key_and_new_key() {
        let (mut ledger, _dir, _) = test_ledger().await;
        let mut tc = mk_create("migrate me", Some("Theuth"));
        tc.item = Some("none".into());
        let t = ledger
            .create(tc, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t.key.as_deref(), Some("T-1"));

        let updated = ledger
            .update(
                &TaskId("T-1".into()),
                TaskPatch {
                    project: Some("Ops".into()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(updated.key.as_deref(), Some("O-1"));

        // Both old key ("T-1") and new key ("O-1") resolve to the same task.
        assert_eq!(ledger.get(&TaskId("T-1".into())).await.unwrap().id, t.id);
        assert_eq!(ledger.get(&TaskId("O-1".into())).await.unwrap().id, t.id);

        // Batch resolution resolves both old and new keys and omits unknown ones.
        let batch = ledger
            .store
            .resolve_keys_batch(&["T-1".into(), "O-1".into(), "NOPE-9".into()])
            .await
            .unwrap();
        assert_eq!(
            batch.get("T-1").map(|r| r.id.as_str()),
            Some(t.id.0.as_str())
        );
        assert_eq!(batch.get("T-1").map(|r| r.key.as_str()), Some("O-1"));
        assert_eq!(
            batch.get("O-1").map(|r| r.id.as_str()),
            Some(t.id.0.as_str())
        );
        assert!(!batch.contains_key("NOPE-9"));
    }

    #[tokio::test]
    async fn item_keys_mint_move_and_resolve() {
        let (ledger, _dir, _) = test_ledger().await;
        let item = ledger
            .create_item(
                ItemCreate {
                    name: "Task Keys".into(),
                    outcome: "Human-readable task keys everywhere".into(),
                    project: Some("Theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        assert_eq!(item.key.as_deref(), Some("T-1"));

        // Item resolves by key, lowercase key, theuth://items/ and theuth://tasks/ links, UUID, and >=8-char prefix.
        assert_eq!(
            ledger.get_item(&ItemId("T-1".into())).await.unwrap().id,
            item.id
        );
        assert_eq!(
            ledger.get_item(&ItemId("t-1".into())).await.unwrap().id,
            item.id
        );
        assert_eq!(
            ledger
                .get_item(&ItemId("theuth://items/T-1".into()))
                .await
                .unwrap()
                .id,
            item.id
        );
        assert_eq!(
            ledger
                .get_item(&ItemId("theuth://tasks/T-1".into()))
                .await
                .unwrap()
                .id,
            item.id
        );
        let prefix = &item.id.0[..18];
        assert_eq!(
            ledger
                .get_item(&ItemId(prefix.to_owned()))
                .await
                .unwrap()
                .id,
            item.id
        );

        // Filing a task with item = "T-1" resolves to the canonical item UUID and mints T-2.
        let mut tc = mk_create("inside item", Some("Theuth"));
        tc.item = Some("T-1".into());
        let task = ledger
            .create(tc, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(task.item.as_ref(), Some(&item.id));
        assert_eq!(task.key.as_deref(), Some("T-2"));

        // Moving the item to another project mints O-1 and aliases T-1.
        let moved = ledger
            .update_item(
                &ItemId("T-1".into()),
                ItemPatch {
                    project: Some("Ops".into()),
                    ..Default::default()
                },
                "user",
            )
            .await
            .unwrap();
        assert_eq!(moved.key.as_deref(), Some("O-1"));
        assert_eq!(
            ledger.get_item(&ItemId("T-1".into())).await.unwrap().id,
            item.id
        );
        assert_eq!(
            ledger.get_item(&ItemId("O-1".into())).await.unwrap().id,
            item.id
        );

        let batch = ledger
            .store
            .resolve_keys_batch(&["T-1".into(), "O-1".into(), "T-2".into()])
            .await
            .unwrap();
        assert_eq!(batch.get("T-1").map(|r| r.kind.as_str()), Some("item"));
        assert_eq!(
            batch.get("O-1").map(|r| r.id.as_str()),
            Some(item.id.0.as_str())
        );
        assert_eq!(batch.get("T-2").map(|r| r.kind.as_str()), Some("task"));
        assert_eq!(
            batch.get("T-2").map(|r| r.id.as_str()),
            Some(task.id.0.as_str())
        );
    }

    #[tokio::test]
    async fn kind_mismatch_resolution_returns_clear_error() {
        let (ledger, _dir, _) = test_ledger().await;
        let item = ledger
            .create_item(
                ItemCreate {
                    name: "Auth rollout".into(),
                    outcome: "Ship auth".into(),
                    project: Some("Theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let item_key = item.key.clone().expect("item has key");
        assert_eq!(item_key, "T-1");

        let mut tc = mk_create("Add login button", Some("Theuth"));
        tc.item = Some(item_key.clone());
        let task = ledger
            .create(tc, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let task_key = task.key.clone().expect("task has key");
        assert_eq!(task_key, "T-2");

        // Task lookup given an item key returns a clear "<KEY> is an item" error.
        let err = ledger.get(&TaskId(item_key.clone())).await.unwrap_err();
        assert!(
            err.contains(&format!("{item_key} is an item")),
            "expected '{item_key} is an item' error, got: {err}"
        );
        let link_err = ledger
            .get(&TaskId(format!("theuth://tasks/{item_key}")))
            .await
            .unwrap_err();
        assert!(
            link_err.contains(&format!("{item_key} is an item")),
            "expected '{item_key} is an item' error for deep link, got: {link_err}"
        );

        // Item lookup given a task key returns a clear "<KEY> is a task" error.
        let err = ledger
            .get_item(&ItemId(task_key.clone()))
            .await
            .unwrap_err();
        assert!(
            err.contains(&format!("{task_key} is a task")),
            "expected '{task_key} is a task' error, got: {err}"
        );
        let link_err = ledger
            .get_item(&ItemId(format!("theuth://items/{task_key}")))
            .await
            .unwrap_err();
        assert!(
            link_err.contains(&format!("{task_key} is a task")),
            "expected '{task_key} is a task' error for deep link, got: {link_err}"
        );
    }

    #[tokio::test]
    async fn no_dash_i_key_is_ever_generated_or_parsed() {
        // `-I` syntax must never parse or normalize.
        assert!(parse_key("T-I1").is_none(), "T-I1 must not parse");
        assert!(parse_key("t-i42").is_none(), "t-i42 must not parse");
        assert!(normalize_key("T-I7").is_none(), "T-I7 must not normalize");

        let (mut ledger, _dir, _) = test_ledger().await;
        let item = ledger
            .create_item(
                ItemCreate {
                    name: "Feature X".into(),
                    outcome: "Done".into(),
                    project: Some("Theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let mut tc = mk_create("Task 1", Some("Theuth"));
        tc.item = Some(item.id.0.clone());
        let task = ledger
            .create(tc, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        // Also auto-create Upkeep via a task without explicit item in another project.
        let upkeep_task = ledger
            .create(
                mk_create("Upkeep task", Some("Ops")),
                "user",
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap();
        let moved_item = ledger
            .update_item(
                &item.id,
                ItemPatch {
                    project: Some("Ops".into()),
                    ..Default::default()
                },
                "user",
            )
            .await
            .unwrap();
        let moved_task = ledger
            .update(
                &task.id,
                TaskPatch {
                    project: Some("Ops".into()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();

        let batch_invalid = ledger
            .store
            .resolve_keys_batch(&["T-I1".into(), "O-I1".into()])
            .await
            .unwrap();
        assert!(
            batch_invalid.is_empty(),
            "-I keys must never resolve in batch: {batch_invalid:?}"
        );

        let all_keys = [
            item.key.unwrap(),
            task.key.unwrap(),
            upkeep_task.key.unwrap(),
            moved_item.key.unwrap(),
            moved_task.key.unwrap(),
        ];
        for k in &all_keys {
            let (prefix, suffix) = k.split_once('-').expect("key has hyphen");
            assert!(
                !prefix.is_empty()
                    && prefix
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()),
                "invalid prefix in {k}"
            );
            assert!(
                !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()),
                "key {k} must have digits only after '-', never letters like -I"
            );
        }
    }
}
