//! Items: the level above tasks (01a25098-b8c4).
//!
//! An item groups an ordered list of tasks toward a one-sentence `outcome`,
//! exposes computed status (never set by hand), per-state task counts,
//! `waiting_on_you` reviews/decisions addressed to the user, cross-item
//! dependency edges `(from, to, count)`, and item-level move/lifecycle events.
//! Each project has one built-in `"Upkeep"` item auto-created on first use
//! that never closes.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::ledger::Ledger;
use crate::packet::{self, PacketKind};
use crate::store::StoredItem;
use crate::types::{
    CrossItemEdge, Item, ItemChangeKind, ItemChanged, ItemCounts, ItemCreate, ItemDep, ItemEvent,
    ItemFilter, ItemId, ItemPatch, ItemStatus, ItemWaiting, Owner, Task, TaskFilter, TaskId,
    TaskState,
};

/// Canonical name of the built-in per-project Upkeep item.
pub const UPKEEP_NAME: &str = "Upkeep";

/// Default outcome for an auto-created built-in Upkeep item.
pub const UPKEEP_OUTCOME: &str = "Bugs and follow-ups that belong to no item";

type R<T> = Result<T, String>;

fn db(e: anyhow::Error) -> String {
    format!("tasks store: {e:#}")
}

/// Compute an item's status from its tasks, blockers, and close state (never set by hand):
/// - Moving: any task is `doing`.
/// - In review: none `doing`, some in `review`.
/// - Waiting: everything open is `blocked` ONLY by unresolved open tasks in other items.
/// - Blocked: everything open is `blocked`, with at least one task blocked by a task in this item,
///   a non-task blocker (`decision:`, `person:`, …), an unitemed task, or no listed blocker.
/// - Ready: some `todo`/`backlog` (or empty item; Upkeep never closes).
/// - Done: every task is `done` or `cancelled` (or the last open task left a non-Upkeep item).
pub fn compute_item_status(
    item_id: &ItemId,
    tasks: &[Task],
    closed_ms: Option<u64>,
    is_upkeep: bool,
    task_to_item: &HashMap<&str, (&ItemId, TaskState)>,
) -> ItemStatus {
    let mut has_doing = false;
    let mut has_review = false;
    let mut has_blocked = false;
    let mut has_ready = false;
    let mut blocked_only_externally = true;

    for t in tasks {
        match t.state {
            TaskState::Doing => has_doing = true,
            TaskState::Review => has_review = true,
            TaskState::Blocked => {
                has_blocked = true;
                if t.blockers.is_empty()
                    || !t.blockers.iter().all(|blk| {
                        task_to_item
                            .get(blk.as_str())
                            .is_some_and(|(other_item, other_state)| {
                                *other_item != item_id
                                    && !matches!(
                                        other_state,
                                        TaskState::Done | TaskState::Cancelled
                                    )
                            })
                    })
                {
                    blocked_only_externally = false;
                }
            }
            TaskState::Todo | TaskState::Backlog => has_ready = true,
            TaskState::Done | TaskState::Cancelled => {}
        }
    }

    if has_doing {
        ItemStatus::Moving
    } else if has_review {
        ItemStatus::InReview
    } else if has_blocked && !has_ready {
        if blocked_only_externally {
            ItemStatus::Waiting
        } else {
            ItemStatus::Blocked
        }
    } else if has_ready || is_upkeep {
        ItemStatus::Ready
    } else if !tasks.is_empty() || closed_ms.is_some() {
        ItemStatus::Done
    } else {
        ItemStatus::Ready
    }
}

/// Count tasks in an item by [`TaskState`].
pub fn compute_item_counts(tasks: &[Task]) -> ItemCounts {
    let mut c = ItemCounts::default();
    for t in tasks {
        match t.state {
            TaskState::Backlog => c.backlog += 1,
            TaskState::Todo => c.todo += 1,
            TaskState::Doing => c.doing += 1,
            TaskState::Review => c.review += 1,
            TaskState::Blocked => c.blocked += 1,
            TaskState::Done => c.done += 1,
            TaskState::Cancelled => c.cancelled += 1,
        }
    }
    c
}

/// Sort `tasks` according to the item's explicit `task_order` (unlisted tasks follow in creation order).
pub(crate) fn order_tasks(mut tasks: Vec<Task>, task_order: &[TaskId]) -> Vec<Task> {
    if task_order.is_empty() {
        tasks.sort_by(|a, b| {
            a.created_ms
                .cmp(&b.created_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        return tasks;
    }
    let rank: HashMap<&str, usize> = task_order
        .iter()
        .enumerate()
        .map(|(i, id)| (id.0.as_str(), i))
        .collect();
    tasks.sort_by(|a, b| {
        let ra = rank.get(a.id.0.as_str()).copied().unwrap_or(usize::MAX);
        let rb = rank.get(b.id.0.as_str()).copied().unwrap_or(usize::MAX);
        ra.cmp(&rb)
            .then_with(|| a.created_ms.cmp(&b.created_ms))
            .then_with(|| a.id.cmp(&b.id))
    });
    tasks
}

/// Compute outgoing cross-item edges for `item_id`: for each open task in `item_id`,
/// count every blocker that names an open task in another item `B != item_id`, grouped by `(item_id, B)`.
pub fn compute_cross_item_edges(
    item_id: &ItemId,
    item_tasks: &[Task],
    task_to_item: &HashMap<&str, (&ItemId, TaskState)>,
) -> Vec<CrossItemEdge> {
    let mut by_to: BTreeMap<&str, u32> = BTreeMap::new();
    for t in item_tasks {
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            continue;
        }
        for blk in &t.blockers {
            if let Some((other_item, other_state)) = task_to_item.get(blk.as_str())
                && *other_item != item_id
                && !matches!(other_state, TaskState::Done | TaskState::Cancelled)
            {
                *by_to.entry(other_item.0.as_str()).or_insert(0) += 1;
            }
        }
    }
    by_to
        .into_iter()
        .map(|(to, count)| CrossItemEdge {
            from: item_id.clone(),
            to: ItemId(to.to_owned()),
            count,
        })
        .collect()
}

fn sort_item_deps(deps: &mut [ItemDep]) {
    deps.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.item.cmp(&b.item))
    });
}

/// Compute `depends_on` for `item_id`: other items holding open blocker tasks that open tasks in `item_id` wait on.
pub fn compute_item_depends_on(
    item_id: &ItemId,
    item_tasks: &[Task],
    task_to_item: &HashMap<&str, (&ItemId, TaskState)>,
    item_names: &HashMap<&str, &str>,
) -> Vec<ItemDep> {
    let mut by_other: BTreeMap<&str, u32> = BTreeMap::new();
    for t in item_tasks {
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            continue;
        }
        for blk in &t.blockers {
            if let Some((other_item, other_state)) = task_to_item.get(blk.as_str())
                && *other_item != item_id
                && !matches!(other_state, TaskState::Done | TaskState::Cancelled)
            {
                *by_other.entry(other_item.0.as_str()).or_insert(0) += 1;
            }
        }
    }
    let mut deps: Vec<ItemDep> = by_other
        .into_iter()
        .map(|(other, count)| ItemDep {
            item: ItemId(other.to_owned()),
            name: item_names.get(other).copied().unwrap_or(other).to_owned(),
            count,
        })
        .collect();
    sort_item_deps(&mut deps);
    deps
}

/// Compute `blocks` for `item_id`: other items whose open tasks wait on open blocker tasks in `item_id`.
pub fn compute_item_blocks(
    item_id: &ItemId,
    all_tasks: &[Task],
    task_to_item: &HashMap<&str, (&ItemId, TaskState)>,
    item_names: &HashMap<&str, &str>,
) -> Vec<ItemDep> {
    let mut by_other: BTreeMap<&str, u32> = BTreeMap::new();
    for t in all_tasks {
        if matches!(t.state, TaskState::Done | TaskState::Cancelled) {
            continue;
        }
        let Some(t_item) = t.item.as_ref() else {
            continue;
        };
        if t_item == item_id {
            continue;
        }
        for blk in &t.blockers {
            if let Some((blocker_item, blocker_state)) = task_to_item.get(blk.as_str())
                && *blocker_item == item_id
                && !matches!(blocker_state, TaskState::Done | TaskState::Cancelled)
            {
                *by_other.entry(t_item.0.as_str()).or_insert(0) += 1;
            }
        }
    }
    let mut deps: Vec<ItemDep> = by_other
        .into_iter()
        .map(|(other, count)| ItemDep {
            item: ItemId(other.to_owned()),
            name: item_names.get(other).copied().unwrap_or(other).to_owned(),
            count,
        })
        .collect();
    sort_item_deps(&mut deps);
    deps
}

/// Whether a raw `item` argument names the built-in Upkeep item.
pub(crate) fn is_upkeep_arg(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case(UPKEEP_NAME)
}

/// Whether a raw `item` argument explicitly clears the item (`""` or `"none"`).
pub(crate) fn is_clear_item_arg(raw: &str) -> bool {
    let t = raw.trim();
    t.is_empty() || t.eq_ignore_ascii_case("none")
}

impl Ledger {
    /// Emit an [`ItemChanged`] event on the ledger's listener channel.
    pub(crate) fn emit_item_changed(
        &self,
        id: &ItemId,
        project: Option<&str>,
        kind: ItemChangeKind,
    ) {
        if let Some(tx) = &self.item_changed {
            let _ = tx.send(ItemChanged {
                id: id.clone(),
                project: project.map(str::to_owned),
                kind,
            });
        }
    }

    /// Return (auto-creating on first use) the built-in Upkeep item for `project`.
    pub async fn ensure_upkeep(&self, project: Option<&str>) -> R<StoredItem> {
        let project = match project {
            Some(raw) if raw.trim().is_empty() => None,
            Some(raw) => agent::project::normalize_project(Some(raw))?,
            None => None,
        };
        let now = self.now();
        let (row, created) = self
            .store
            .ensure_upkeep(project.as_deref(), UPKEEP_NAME, UPKEEP_OUTCOME, now)
            .await
            .map_err(db)?;
        if created {
            self.emit_item_changed(&row.id, row.project.as_deref(), ItemChangeKind::Created);
        }
        Ok(row)
    }

    /// Resolve an explicit `item` argument on `task_create` or `task_update`.
    pub(crate) async fn resolve_item_ref(
        &self,
        raw: &str,
        project: Option<&str>,
    ) -> R<Option<StoredItem>> {
        if is_clear_item_arg(raw) {
            return Ok(None);
        }
        if is_upkeep_arg(raw) {
            return Ok(Some(self.ensure_upkeep(project).await?));
        }
        let id = self.store.resolve_item_id(raw).await.map_err(db)??;
        let item = self
            .store
            .get_item(&id)
            .await
            .map_err(db)?
            .ok_or_else(|| format!("item {id}: no such item"))?;
        Ok(Some(item))
    }

    /// Resolve a task's initial item on `task_create`:
    /// 1. Explicit `item` always wins (`""` / `"none"` detaches, `"Upkeep"` ensures Upkeep, else item id).
    /// 2. Else, if `parent` has an item, inherit the parent's item.
    /// 3. Else, if `project` is set, default to the project's built-in Upkeep item (auto-created if missing).
    /// 4. Else (`project` is `None`), leave `item: None` without inventing a project.
    pub(crate) async fn resolve_create_item(
        &self,
        explicit: Option<&str>,
        parent: Option<&Task>,
        project: Option<&str>,
    ) -> R<Option<StoredItem>> {
        if let Some(raw) = explicit {
            return self.resolve_item_ref(raw, project).await;
        }
        if let Some(iid) = parent.and_then(|p| p.item.as_ref())
            && let Some(item) = self.store.get_item(iid).await.map_err(db)?
        {
            return Ok(Some(item));
        }
        if let Some(proj) = project {
            return Ok(Some(self.ensure_upkeep(Some(proj)).await?));
        }
        Ok(None)
    }

    /// Build a full hydrated [`Item`] from a [`StoredItem`], pre-loaded tasks, packets, and optional events.
    async fn hydrate_item(
        &self,
        row: StoredItem,
        all_tasks: &[Task],
        task_to_item: &HashMap<&str, (&ItemId, TaskState)>,
        item_names: &HashMap<&str, &str>,
        include_events: bool,
    ) -> R<Item> {
        let raw_tasks: Vec<Task> = all_tasks
            .iter()
            .filter(|t| t.item.as_ref() == Some(&row.id))
            .cloned()
            .collect();
        let mut tasks = order_tasks(raw_tasks, &row.task_order);
        self.enrich_costs(&mut tasks).await;
        let counts = compute_item_counts(&tasks);
        let status =
            compute_item_status(&row.id, &tasks, row.closed_ms, row.is_upkeep, task_to_item);
        let waiting_on_you = self.compute_item_waiting(&tasks).await?;
        let cross_item_edges = compute_cross_item_edges(&row.id, &tasks, task_to_item);
        let depends_on = compute_item_depends_on(&row.id, &tasks, task_to_item, item_names);
        let blocks = compute_item_blocks(&row.id, all_tasks, task_to_item, item_names);
        let events = if include_events {
            self.store.item_events(&row.id).await.map_err(db)?
        } else {
            Vec::new()
        };
        Ok(Item {
            id: row.id,
            key: row.key,
            project: row.project,
            name: row.name,
            outcome: row.outcome,
            owner: row.owner,
            is_upkeep: row.is_upkeep,
            created_ms: row.created_ms,
            closed_ms: row.closed_ms,
            status,
            counts,
            waiting_on_you,
            cross_item_edges,
            depends_on,
            blocks,
            tasks,
            events,
        })
    }

    /// Compute reviews or decisions on `tasks` whose reviewer or target is the user.
    async fn compute_item_waiting(&self, tasks: &[Task]) -> R<Vec<ItemWaiting>> {
        let open: Vec<&Task> = tasks
            .iter()
            .filter(|t| !matches!(t.state, TaskState::Done | TaskState::Cancelled))
            .collect();
        if open.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<TaskId> = open.iter().map(|t| t.id.clone()).collect();
        let packets = self.store.packets_for(&ids).await.map_err(db)?;
        let mut out = Vec::new();
        let mut review_tasks_seen: HashSet<&str> = HashSet::new();

        for p in packets {
            if p.to.as_deref() != Some("user") {
                continue;
            }
            let Some(&t) = open.iter().find(|t| t.id == p.task) else {
                continue;
            };
            match p.kind {
                PacketKind::Decision => {
                    if t.blockers.contains(&p.key) {
                        out.push(ItemWaiting {
                            task: t.id.clone(),
                            task_key: t.key.clone(),
                            title: t.title.clone(),
                            kind: PacketKind::Decision,
                            key: p.key,
                            since_ms: p.at_ms,
                            head: packet::head_sentence(
                                p.question.as_deref().unwrap_or_default(),
                                packet::ROW_BUDGET,
                            ),
                        });
                    }
                }
                PacketKind::Review => {
                    if t.state == TaskState::Review && review_tasks_seen.insert(t.id.0.as_str()) {
                        out.push(ItemWaiting {
                            task: t.id.clone(),
                            task_key: t.key.clone(),
                            title: t.title.clone(),
                            kind: PacketKind::Review,
                            key: p.key,
                            since_ms: p.at_ms,
                            head: packet::head_sentence(&p.summary, packet::ROW_BUDGET),
                        });
                    }
                }
            }
        }

        // Also include tasks in `review` whose effective reviewer is the user even when no review
        // packet was stored (e.g. direct `task_update` / `task_move` to `review`).
        for &t in &open {
            if t.state == TaskState::Review
                && !review_tasks_seen.contains(t.id.0.as_str())
                && self.effective_reviewer(t, None) == Owner::User
            {
                out.push(ItemWaiting {
                    task: t.id.clone(),
                    task_key: t.key.clone(),
                    title: t.title.clone(),
                    kind: PacketKind::Review,
                    key: packet::review_key(&t.id),
                    since_ms: t.updated_ms,
                    head: packet::head_sentence(&t.title, packet::ROW_BUDGET),
                });
            }
        }

        out.sort_by(|a, b| a.since_ms.cmp(&b.since_ms).then_with(|| a.key.cmp(&b.key)));
        Ok(out)
    }

    /// Create an item. Creating one named `"Upkeep"` returns/creates the project's built-in Upkeep item.
    pub async fn create_item(&self, input: ItemCreate, actor: &str) -> R<Item> {
        let name = input.name.trim().to_owned();
        if name.is_empty() {
            return Err("item name cannot be empty".into());
        }
        let project = match input.project.as_deref() {
            Some(raw) if raw.trim().is_empty() => None,
            Some(raw) => agent::project::normalize_project(Some(raw))?,
            None => None,
        };
        tools::project_gate::check_not_archived(project.as_deref())?;
        if is_upkeep_arg(&name) {
            let upkeep = self.ensure_upkeep(project.as_deref()).await?;
            return self.get_item(&upkeep.id).await;
        }
        let now = self.now();
        let item_key = self
            .store
            .mint_item_key(project.as_deref(), now)
            .await
            .map_err(db)?;
        let row = StoredItem {
            id: ItemId::new(),
            key: Some(item_key),
            project,
            name,
            outcome: input.outcome.trim().to_owned(),
            owner: input.owner,
            is_upkeep: false,
            task_order: Vec::new(),
            created_ms: now,
            closed_ms: None,
            updated_ms: now,
        };
        self.store.put_item(&row).await.map_err(db)?;
        let _ = self
            .store
            .add_item_event(&ItemEvent {
                id: String::new(),
                item: row.id.clone(),
                kind: "created".into(),
                task: None,
                from_item: None,
                to_item: None,
                actor: actor.to_owned(),
                at_ms: now,
            })
            .await
            .map_err(db)?;
        self.emit_item_changed(&row.id, row.project.as_deref(), ItemChangeKind::Created);
        self.get_item(&row.id).await
    }

    /// Patch an item's editable fields (`name`, `outcome`, `owner`, `project`, `task_order`).
    /// Computed status is never set by hand.
    pub async fn update_item(&self, id: &ItemId, patch: ItemPatch, actor: &str) -> R<Item> {
        let resolved_id = self.store.resolve_item_id(&id.0).await.map_err(db)??;
        let mut row = self
            .store
            .get_item(&resolved_id)
            .await
            .map_err(db)?
            .ok_or_else(|| "no such item".to_owned())?;
        let mut changed = false;
        let mut old_key_to_alias: Option<String> = None;
        if let Some(name) = patch.name {
            let trimmed = name.trim().to_owned();
            if trimmed.is_empty() {
                return Err("item name cannot be empty".into());
            }
            if row.is_upkeep && !is_upkeep_arg(&trimmed) {
                return Err("cannot rename the built-in Upkeep item".into());
            }
            if trimmed != row.name {
                row.name = trimmed;
                changed = true;
            }
        }
        if let Some(outcome) = patch.outcome {
            let trimmed = outcome.trim().to_owned();
            if trimmed != row.outcome {
                row.outcome = trimmed;
                changed = true;
            }
        }
        if let Some(owner) = patch.owner
            && owner != row.owner
        {
            row.owner = owner;
            changed = true;
        }
        if let Some(raw_project) = patch.project {
            let next_project = if raw_project.trim().is_empty() {
                None
            } else {
                agent::project::normalize_project(Some(&raw_project))?
            };
            if next_project != row.project && row.is_upkeep {
                return Err("cannot move the built-in Upkeep item to another project".into());
            }
            tools::project_gate::check_not_archived(next_project.as_deref())?;
            if next_project != row.project {
                let now = self.now();
                if let Some(old_k) = row.key.take() {
                    old_key_to_alias = Some(old_k);
                }
                row.key = Some(
                    self.store
                        .mint_item_key(next_project.as_deref(), now)
                        .await
                        .map_err(db)?,
                );
                row.project = next_project;
                changed = true;
            }
        }
        if let Some(order) = patch.task_order {
            let mut deduped = Vec::with_capacity(order.len());
            for tid in order {
                let resolved_tid = match self.store.resolve_task_id(&tid.0).await.map_err(db)? {
                    Ok(canon) => canon,
                    Err(_) => tid,
                };
                if !deduped.contains(&resolved_tid) {
                    deduped.push(resolved_tid);
                }
            }
            if deduped != row.task_order {
                row.task_order = deduped;
                changed = true;
            }
        }
        if changed {
            let now = self.now();
            if let Some(old_k) = old_key_to_alias {
                self.store
                    .add_key_alias(&old_k, "item", &row.id.0, now)
                    .await
                    .map_err(db)?;
            }
            row.updated_ms = now;
            self.store.put_item(&row).await.map_err(db)?;
            let _ = self
                .store
                .add_item_event(&ItemEvent {
                    id: String::new(),
                    item: row.id.clone(),
                    kind: "updated".into(),
                    task: None,
                    from_item: None,
                    to_item: None,
                    actor: actor.to_owned(),
                    at_ms: now,
                })
                .await
                .map_err(db)?;
            self.emit_item_changed(&row.id, row.project.as_deref(), ItemChangeKind::Updated);
        }
        self.get_item(&row.id).await
    }

    /// Read one hydrated item including its ordered tasks, counts, `waiting_on_you`,
    /// `cross_item_edges`, `depends_on`, `blocks`, and item-level `events`.
    pub async fn get_item(&self, id: &ItemId) -> R<Item> {
        let resolved_id = self.store.resolve_item_id(&id.0).await.map_err(db)??;
        let row = self
            .store
            .get_item(&resolved_id)
            .await
            .map_err(db)?
            .ok_or_else(|| "no such item".to_owned())?;
        let all_items = self.store.list_items(None, None).await.map_err(db)?;
        let item_names: HashMap<&str, &str> = all_items
            .iter()
            .map(|it| (it.id.0.as_str(), it.name.as_str()))
            .collect();
        let all_tasks = self.store.list(&TaskFilter::default()).await.map_err(db)?;
        let task_to_item: HashMap<&str, (&ItemId, TaskState)> = all_tasks
            .iter()
            .filter_map(|t| {
                t.item
                    .as_ref()
                    .map(|item| (t.id.0.as_str(), (item, t.state)))
            })
            .collect();
        self.hydrate_item(row, &all_tasks, &task_to_item, &item_names, true)
            .await
    }

    /// List hydrated items matching `filter`.
    pub async fn list_items(&self, filter: &ItemFilter) -> R<Vec<Item>> {
        let rows = self
            .store
            .list_items(filter.project.as_deref(), filter.owner.as_deref())
            .await
            .map_err(db)?;
        let extra_items = if filter.project.is_some() || filter.owner.is_some() {
            Some(self.store.list_items(None, None).await.map_err(db)?)
        } else {
            None
        };
        let all_items: &[StoredItem] = extra_items.as_deref().unwrap_or(&rows);
        let item_names: HashMap<String, String> = all_items
            .iter()
            .map(|it| (it.id.0.clone(), it.name.clone()))
            .collect();
        let item_name_refs: HashMap<&str, &str> = item_names
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let all_tasks = self.store.list(&TaskFilter::default()).await.map_err(db)?;
        let task_to_item: HashMap<&str, (&ItemId, TaskState)> = all_tasks
            .iter()
            .filter_map(|t| {
                t.item
                    .as_ref()
                    .map(|item| (t.id.0.as_str(), (item, t.state)))
            })
            .collect();
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if filter.include_closed == Some(false) && row.closed_ms.is_some() {
                continue;
            }
            let item = self
                .hydrate_item(row, &all_tasks, &task_to_item, &item_name_refs, false)
                .await?;
            if let Some(statuses) = &filter.status
                && !statuses.contains(&item.status)
            {
                continue;
            }
            out.push(item);
        }
        Ok(out)
    }

    /// Record a task attachment on `task_create` (append to `task_order`, reopen closed item if open).
    pub(crate) async fn on_task_added_to_item(&self, item_id: &ItemId, task: &Task) -> R<()> {
        let Some(mut row) = self.store.get_item(item_id).await.map_err(db)? else {
            return Ok(());
        };
        let mut dirty = false;
        if !row.task_order.contains(&task.id) {
            row.task_order.push(task.id.clone());
            dirty = true;
        }
        if !matches!(task.state, TaskState::Done | TaskState::Cancelled) && row.closed_ms.is_some()
        {
            row.closed_ms = None;
            dirty = true;
        }
        if dirty {
            row.updated_ms = self.now();
            self.store.put_item(&row).await.map_err(db)?;
        }
        self.emit_item_changed(&row.id, row.project.as_deref(), ItemChangeKind::Updated);
        Ok(())
    }

    /// Handle moving `task` from `from_item` to `to_item`:
    /// - update both items' `task_order`;
    /// - record an `item_events` row (`kind = "task_moved"`) on BOTH items;
    /// - if the last open task left `from_item` (and it is not Upkeep), close `from_item` as done;
    /// - if an open task entered a closed `to_item`, reopen `to_item`;
    /// - emit `ItemChanged` for both items.
    pub(crate) async fn handle_task_item_move(
        &self,
        task: &Task,
        from_item: Option<&ItemId>,
        to_item: Option<&ItemId>,
        actor: &str,
    ) -> R<()> {
        let now = self.now();
        if let Some(src_id) = from_item {
            let _ = self
                .store
                .add_item_event(&ItemEvent {
                    id: String::new(),
                    item: src_id.clone(),
                    kind: "task_moved".into(),
                    task: Some(task.id.clone()),
                    from_item: from_item.cloned(),
                    to_item: to_item.cloned(),
                    actor: actor.to_owned(),
                    at_ms: now,
                })
                .await
                .map_err(db)?;
            if let Some(mut src_row) = self.store.get_item(src_id).await.map_err(db)? {
                src_row.task_order.retain(|tid| tid != &task.id);
                let remaining = self.store.tasks_in_item(src_id).await.map_err(db)?;
                let has_open = remaining
                    .iter()
                    .any(|t| !matches!(t.state, TaskState::Done | TaskState::Cancelled));
                let mut closed_now = false;
                if !has_open && !src_row.is_upkeep && src_row.closed_ms.is_none() {
                    src_row.closed_ms = Some(now);
                    closed_now = true;
                }
                src_row.updated_ms = now;
                self.store.put_item(&src_row).await.map_err(db)?;
                self.emit_item_changed(
                    &src_row.id,
                    src_row.project.as_deref(),
                    ItemChangeKind::TaskMoved,
                );
                if closed_now {
                    let _ = self
                        .store
                        .add_item_event(&ItemEvent {
                            id: String::new(),
                            item: src_id.clone(),
                            kind: "closed".into(),
                            task: Some(task.id.clone()),
                            from_item: from_item.cloned(),
                            to_item: to_item.cloned(),
                            actor: actor.to_owned(),
                            at_ms: now,
                        })
                        .await
                        .map_err(db)?;
                    self.emit_item_changed(
                        &src_row.id,
                        src_row.project.as_deref(),
                        ItemChangeKind::Closed,
                    );
                }
            }
        }
        if let Some(dst_id) = to_item {
            let _ = self
                .store
                .add_item_event(&ItemEvent {
                    id: String::new(),
                    item: dst_id.clone(),
                    kind: "task_moved".into(),
                    task: Some(task.id.clone()),
                    from_item: from_item.cloned(),
                    to_item: to_item.cloned(),
                    actor: actor.to_owned(),
                    at_ms: now,
                })
                .await
                .map_err(db)?;
            if let Some(mut dst_row) = self.store.get_item(dst_id).await.map_err(db)? {
                if !dst_row.task_order.contains(&task.id) {
                    dst_row.task_order.push(task.id.clone());
                }
                if !matches!(task.state, TaskState::Done | TaskState::Cancelled)
                    && dst_row.closed_ms.is_some()
                {
                    dst_row.closed_ms = None;
                }
                dst_row.updated_ms = now;
                self.store.put_item(&dst_row).await.map_err(db)?;
                self.emit_item_changed(
                    &dst_row.id,
                    dst_row.project.as_deref(),
                    ItemChangeKind::TaskMoved,
                );
            }
        }
        Ok(())
    }

    /// Reconcile an item's `closed_ms` after one of its tasks changes state (done/cancelled or reopened).
    pub(crate) async fn reconcile_item_state(&self, item_id: &ItemId, actor: &str) -> R<()> {
        let Some(mut row) = self.store.get_item(item_id).await.map_err(db)? else {
            return Ok(());
        };
        if row.is_upkeep {
            return Ok(());
        }
        let tasks = self.store.tasks_in_item(item_id).await.map_err(db)?;
        if tasks.is_empty() {
            return Ok(());
        }
        let has_open = tasks
            .iter()
            .any(|t| !matches!(t.state, TaskState::Done | TaskState::Cancelled));
        let now = self.now();
        if !has_open && row.closed_ms.is_none() {
            row.closed_ms = Some(now);
            row.updated_ms = now;
            self.store.put_item(&row).await.map_err(db)?;
            let _ = self
                .store
                .add_item_event(&ItemEvent {
                    id: String::new(),
                    item: row.id.clone(),
                    kind: "closed".into(),
                    task: None,
                    from_item: None,
                    to_item: None,
                    actor: actor.to_owned(),
                    at_ms: now,
                })
                .await
                .map_err(db)?;
            self.emit_item_changed(&row.id, row.project.as_deref(), ItemChangeKind::Closed);
        } else if has_open && row.closed_ms.is_some() {
            row.closed_ms = None;
            row.updated_ms = now;
            self.store.put_item(&row).await.map_err(db)?;
            let _ = self
                .store
                .add_item_event(&ItemEvent {
                    id: String::new(),
                    item: row.id.clone(),
                    kind: "reopened".into(),
                    task: None,
                    from_item: None,
                    to_item: None,
                    actor: actor.to_owned(),
                    at_ms: now,
                })
                .await
                .map_err(db)?;
            self.emit_item_changed(&row.id, row.project.as_deref(), ItemChangeKind::Updated);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::tests::rig;
    use crate::packet::{Ask, PacketKind};
    use crate::types::{TaskCreate, TaskPatch, WakeReason};
    use kameo::actor::Spawn;

    fn mk_task(title: &str, owner: Owner) -> TaskCreate {
        TaskCreate {
            state: TaskState::Todo,
            title: title.into(),
            brief: String::new(),
            owner,
            reviewer: None,
            parent: None,
            project: Some("theuth".into()),
            where_: None,
            harness: None,
            external: vec![],
            done_when: Some("done".into()),
            attachments: vec![],
            priority: None,
            blockers: vec![],
            accent: None,
            why: None,
            item: None,
            graph: None,
            params: Default::default(),
            assign: Default::default(),
        }
    }

    /// 1. The five status rules (Moving, InReview, Waiting, Ready, Done) plus empty item = Ready.
    #[tokio::test]
    async fn item_status_rules_and_empty_item_ready() {
        let mut r = rig().await;
        let item = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Status rules".into(),
                    outcome: "All 5 statuses work".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        // Empty item is Ready.
        assert_eq!(item.status, ItemStatus::Ready);
        assert_eq!(item.counts, ItemCounts::default());

        // Only todo -> Ready.
        let mut t1_in = mk_task("t1", Owner::Agent("ops".into()));
        t1_in.item = Some(item.id.0.clone());
        let t1 = r
            .ledger
            .create(t1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let got = r.ledger.get_item(&item.id).await.unwrap();
        assert_eq!(got.status, ItemStatus::Ready);
        assert_eq!(got.counts.todo, 1);

        // Add a second task and block both -> everything left is blocked -> Waiting.
        let mut t2_in = mk_task("t2", Owner::Agent("ops".into()));
        t2_in.item = Some(item.id.0.clone());
        let t2 = r
            .ledger
            .create(t2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        r.blocked(&t1.id, "person:alice", "user").await.unwrap();
        // t1 blocked, t2 still todo -> not everything left is blocked -> Ready.
        assert_eq!(
            r.ledger.get_item(&item.id).await.unwrap().status,
            ItemStatus::Ready
        );
        r.blocked(&t2.id, "person:bob", "user").await.unwrap();
        let got = r.ledger.get_item(&item.id).await.unwrap();
        assert_eq!(got.status, ItemStatus::Blocked);
        assert_eq!(got.counts.blocked, 2);

        // Unblock t1 and move to review -> none doing, some in review -> InReview.
        r.ledger
            .update(
                &t1.id,
                TaskPatch {
                    blockers: Some(vec![]),
                    state: Some(TaskState::Review),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        let got = r.ledger.get_item(&item.id).await.unwrap();
        assert_eq!(got.status, ItemStatus::InReview);
        assert_eq!(got.counts.review, 1);
        assert_eq!(got.counts.blocked, 1);

        // Unblock t2 and check it out (doing) -> any task doing -> Moving.
        r.ledger
            .update(
                &t2.id,
                TaskPatch {
                    blockers: Some(vec![]),
                    state: Some(TaskState::Todo),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        r.ledger
            .checkout(&t2.id, "s-work", "agent:ops")
            .await
            .unwrap();
        let got = r.ledger.get_item(&item.id).await.unwrap();
        assert_eq!(got.status, ItemStatus::Moving);
        assert_eq!(got.counts.doing, 1);
        assert_eq!(got.counts.review, 1);

        // Close both (one done, one cancelled) -> every task is done or cancelled -> Done.
        r.done(&t1.id, crate::DoneBecause::IntentMet, "user")
            .await
            .unwrap();
        r.set_state(&t2.id, TaskState::Cancelled, "user")
            .await
            .unwrap();
        let got = r.ledger.get_item(&item.id).await.unwrap();
        assert_eq!(got.status, ItemStatus::Done);
        assert_eq!(got.counts.done, 1);
        assert_eq!(got.counts.cancelled, 1);
        assert!(got.closed_ms.is_some());
    }

    /// 2. Child task inherits parent's item unless `item` is set explicitly.
    #[tokio::test]
    async fn item_child_inheritance_and_explicit_override() {
        let r = rig().await;
        let item_a = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Item A".into(),
                    outcome: "Outcome A".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let item_b = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Item B".into(),
                    outcome: "Outcome B".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        let mut parent_in = mk_task("parent", Owner::Agent("ops".into()));
        parent_in.item = Some(item_a.id.0.clone());
        let parent = r
            .ledger
            .create(parent_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(parent.item.as_ref(), Some(&item_a.id));

        // Child with item=None inherits parent's item (item_a).
        let mut child_inherit_in = mk_task("child-inherit", Owner::Agent("ops".into()));
        child_inherit_in.parent = Some(parent.id.clone());
        let child_inherit = r
            .ledger
            .create(child_inherit_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(child_inherit.item.as_ref(), Some(&item_a.id));

        // Child with explicit item=item_b overrides inheritance.
        let mut child_override_in = mk_task("child-override", Owner::Agent("ops".into()));
        child_override_in.parent = Some(parent.id.clone());
        child_override_in.item = Some(item_b.id.0.clone());
        let child_override = r
            .ledger
            .create(child_override_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(child_override.item.as_ref(), Some(&item_b.id));

        // Child with explicit item="none" detaches instead of inheriting.
        let mut child_none_in = mk_task("child-none", Owner::Agent("ops".into()));
        child_none_in.parent = Some(parent.id.clone());
        child_none_in.item = Some("none".into());
        let child_none = r
            .ledger
            .create(child_none_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(child_none.item, None);
    }

    /// 3. waiting_on_you exposes reviews and decisions whose reviewer or target is the user.
    #[tokio::test]
    async fn item_waiting_on_you() {
        let mut r = rig().await;
        let item = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Waiting item".into(),
                    outcome: "Surface user reviews and decisions".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        // Task 1: in review with user as reviewer -> counts in waiting_on_you.
        let mut t1_in = mk_task("needs user review", Owner::Agent("ops".into()));
        t1_in.reviewer = Some(Owner::User);
        t1_in.item = Some(item.id.0.clone());
        let t1 = r
            .ledger
            .create(t1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        r.ledger
            .update(
                &t1.id,
                TaskPatch {
                    state: Some(TaskState::Review),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();

        // Task 2: in review with an agent as reviewer -> NOT in waiting_on_you.
        let mut t2_in = mk_task("needs agent review", Owner::Agent("ops".into()));
        t2_in.reviewer = Some(Owner::Agent("eng-lead".into()));
        t2_in.item = Some(item.id.0.clone());
        let t2 = r
            .ledger
            .create(t2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        r.ledger
            .update(
                &t2.id,
                TaskPatch {
                    state: Some(TaskState::Review),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();

        // Task 3: escalated decision targeting the user (agent:lead reports to user) -> counts in waiting_on_you.
        crate::ledger::tests::board(&r.thread, "board-1", &packet::DECISION_SECTIONS);
        let mut t3_in = mk_task("needs user decision", Owner::Agent("lead".into()));
        t3_in.item = Some(item.id.0.clone());
        let t3 = r
            .ledger
            .create(t3_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        r.ledger
            .checkout(&t3.id, "s-lead", "agent:lead")
            .await
            .unwrap();
        let (decision_key, manager) = r
            .ledger
            .escalate(
                &t3.id,
                Ask {
                    question: "Ship option A or B?".into(),
                    summary: Some("Decision summary".into()),
                    board: Some("board-1".into()),
                    options: vec![
                        packet::PacketOption {
                            label: "A".into(),
                            description: Some("fast".into()),
                        },
                        packet::PacketOption {
                            label: "B".into(),
                            description: Some("safe".into()),
                        },
                    ],
                    recommended: Some(0),
                    pointers: vec![],
                    recommendation: None,
                    items: vec![],
                    if_wrong: Some("Easy to revert".into()),
                    if_yes: None,
                    if_no: None,
                },
                "agent:lead",
                Some("s-lead"),
            )
            .await
            .unwrap();
        assert_eq!(manager, Owner::User);

        // Task 4: escalated decision targeting agent:lead (agent:ops reports to lead) -> NOT in waiting_on_you.
        let mut t4_in = mk_task("needs lead decision", Owner::Agent("ops".into()));
        t4_in.item = Some(item.id.0.clone());
        let t4 = r
            .ledger
            .create(t4_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        r.ledger
            .checkout(&t4.id, "s-ops", "agent:ops")
            .await
            .unwrap();
        let (_lead_dec, lead_mgr) = r
            .ledger
            .escalate(
                &t4.id,
                Ask {
                    question: "Pick cache size?".into(),
                    summary: Some("For lead".into()),
                    board: None,
                    options: vec![packet::PacketOption {
                        label: "64MB".into(),
                        description: None,
                    }],
                    recommended: Some(0),
                    pointers: vec![],
                    recommendation: None,
                    items: vec![],
                    if_wrong: None,
                    if_yes: None,
                    if_no: None,
                },
                "agent:ops",
                Some("s-ops"),
            )
            .await
            .unwrap();
        assert_eq!(lead_mgr, Owner::Agent("lead".into()));

        let got = r.ledger.get_item(&item.id).await.unwrap();
        assert_eq!(got.waiting_on_you.len(), 2);
        assert!(
            got.waiting_on_you
                .iter()
                .any(|w| w.task == t1.id && w.kind == PacketKind::Review),
            "expected review on t1 in {:?}",
            got.waiting_on_you
        );
        assert!(
            got.waiting_on_you.iter().any(|w| w.task == t3.id
                && w.kind == PacketKind::Decision
                && w.key == decision_key),
            "expected decision on t3 in {:?}",
            got.waiting_on_you
        );
        assert!(
            !got.waiting_on_you
                .iter()
                .any(|w| w.task == t2.id || w.task == t4.id),
            "agent-targeted t2/t4 must not appear in waiting_on_you"
        );
    }

    /// 4. Cross-item edge counting: task in A has blocker in B, counted per (A, B) pair.
    #[tokio::test]
    async fn item_cross_item_edges() {
        let r = rig().await;
        let item_a = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Item A".into(),
                    outcome: "Depends on B and C".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let item_b = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Item B".into(),
                    outcome: "Blocker B".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let item_c = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Item C".into(),
                    outcome: "Blocker C".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        let mut b1_in = mk_task("b1", Owner::Agent("ops".into()));
        b1_in.item = Some(item_b.id.0.clone());
        let b1 = r
            .ledger
            .create(b1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let mut b2_in = mk_task("b2", Owner::Agent("ops".into()));
        b2_in.item = Some(item_b.id.0.clone());
        let b2 = r
            .ledger
            .create(b2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let mut c1_in = mk_task("c1", Owner::Agent("ops".into()));
        c1_in.item = Some(item_c.id.0.clone());
        let c1 = r
            .ledger
            .create(c1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        // Intra-item blocker in A (must NOT be counted as a cross-item edge).
        let mut a0_in = mk_task("a0", Owner::Agent("ops".into()));
        a0_in.item = Some(item_a.id.0.clone());
        let a0 = r
            .ledger
            .create(a0_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        // a1 in A waits on a0 (same item), b1 (B), and c1 (C).
        let mut a1_in = mk_task("a1", Owner::Agent("ops".into()));
        a1_in.item = Some(item_a.id.0.clone());
        a1_in.blockers = vec![a0.id.0.clone(), b1.id.0.clone(), c1.id.0.clone()];
        r.ledger
            .create(a1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        // a2 in A waits on b1 and b2 (both in B) -> total (A, B) = 3, (A, C) = 1.
        let mut a2_in = mk_task("a2", Owner::Agent("ops".into()));
        a2_in.item = Some(item_a.id.0.clone());
        a2_in.blockers = vec![b1.id.0.clone(), b2.id.0.clone()];
        r.ledger
            .create(a2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        let got_a = r.ledger.get_item(&item_a.id).await.unwrap();
        assert_eq!(got_a.cross_item_edges.len(), 2);
        assert!(
            got_a.cross_item_edges.contains(&CrossItemEdge {
                from: item_a.id.clone(),
                to: item_b.id.clone(),
                count: 3,
            }),
            "expected (A, B, 3) in {:?}",
            got_a.cross_item_edges
        );
        assert!(
            got_a.cross_item_edges.contains(&CrossItemEdge {
                from: item_a.id.clone(),
                to: item_c.id.clone(),
                count: 1,
            }),
            "expected (A, C, 1) in {:?}",
            got_a.cross_item_edges
        );
        let got_b = r.ledger.get_item(&item_b.id).await.unwrap();
        assert!(got_b.cross_item_edges.is_empty());
    }

    /// 5. Moving the last open task out closes the source item done, and BOTH items record the move event.
    #[tokio::test]
    async fn item_move_last_open_task_closes_source_and_records_both_events() {
        let mut r = rig().await;
        let src = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Source".into(),
                    outcome: "Will close when task leaves".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let dst = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Destination".into(),
                    outcome: "Receives moved task".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        let mut t_in = mk_task("only open task", Owner::Agent("ops".into()));
        t_in.item = Some(src.id.0.clone());
        let task = r
            .ledger
            .create(t_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        r.tick(50);

        let moved = r
            .ledger
            .update(
                &task.id,
                TaskPatch {
                    item: Some(dst.id.0.clone()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();
        assert_eq!(moved.item.as_ref(), Some(&dst.id));

        let src_after = r.ledger.get_item(&src.id).await.unwrap();
        let dst_after = r.ledger.get_item(&dst.id).await.unwrap();

        // Source closed as done.
        assert_eq!(src_after.status, ItemStatus::Done);
        assert!(src_after.closed_ms.is_some());
        assert!(src_after.tasks.is_empty());

        // Destination holds the task and stays open.
        assert_eq!(dst_after.status, ItemStatus::Ready);
        assert!(dst_after.closed_ms.is_none());
        assert_eq!(dst_after.tasks.len(), 1);
        assert_eq!(dst_after.tasks[0].id, task.id);

        // Both items record the move event naming the task, from_item, to_item, actor, ts.
        let src_move = src_after
            .events
            .iter()
            .find(|e| e.kind == "task_moved")
            .expect("source item must record task_moved event");
        assert_eq!(src_move.task.as_ref(), Some(&task.id));
        assert_eq!(src_move.from_item.as_ref(), Some(&src.id));
        assert_eq!(src_move.to_item.as_ref(), Some(&dst.id));
        assert_eq!(src_move.actor, "user");

        let dst_move = dst_after
            .events
            .iter()
            .find(|e| e.kind == "task_moved")
            .expect("destination item must record task_moved event");
        assert_eq!(dst_move.task.as_ref(), Some(&task.id));
        assert_eq!(dst_move.from_item.as_ref(), Some(&src.id));
        assert_eq!(dst_move.to_item.as_ref(), Some(&dst.id));
        assert_eq!(dst_move.actor, "user");
    }

    /// 6. Upkeep is auto-created on first use per project and never closes.
    #[tokio::test]
    async fn item_upkeep_auto_created_and_never_closes() {
        let mut r = rig().await;
        let dst = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Target".into(),
                    outcome: "Takes task from Upkeep".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        // Auto-create Upkeep on first use via item="Upkeep".
        let mut t1_in = mk_task("upkeep bug 1", Owner::Agent("ops".into()));
        t1_in.item = Some("Upkeep".into());
        let t1 = r
            .ledger
            .create(t1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let upkeep_id = t1.item.clone().expect("task assigned to Upkeep");
        let upkeep = r.ledger.get_item(&upkeep_id).await.unwrap();
        assert_eq!(upkeep.name, UPKEEP_NAME);
        assert!(upkeep.is_upkeep);
        assert_eq!(upkeep.project.as_deref(), Some("theuth"));
        assert!(upkeep.closed_ms.is_none());

        // Second use reuses the same per-project Upkeep (does not create a duplicate).
        let mut t2_in = mk_task("upkeep bug 2", Owner::Agent("ops".into()));
        t2_in.item = Some("upkeep".into());
        let t2 = r
            .ledger
            .create(t2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t2.item.as_ref(), Some(&upkeep_id));

        // Finish t2 as done, then move the last open task t1 out -> Upkeep STILL never closes!
        r.done(&t2.id, crate::DoneBecause::IntentMet, "user")
            .await
            .unwrap();
        r.ledger
            .update(
                &t1.id,
                TaskPatch {
                    item: Some(dst.id.0.clone()),
                    ..Default::default()
                },
                "user",
                None,
            )
            .await
            .unwrap();

        let upkeep_after = r.ledger.get_item(&upkeep_id).await.unwrap();
        assert!(
            upkeep_after.closed_ms.is_none(),
            "Upkeep must never close: {:?}",
            upkeep_after.closed_ms
        );
        assert_eq!(upkeep_after.status, ItemStatus::Ready);
    }

    /// 7. Tool/RPC round trip: create an item, a task in it, move it, and get (plus ItemChanged events).
    #[tokio::test]
    async fn item_tool_and_rpc_round_trip() {
        use crate::rpc_hub::TasksHubApiServer as _;

        let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
        struct UnregisterGuard;
        impl Drop for UnregisterGuard {
            fn drop(&mut self) {
                let mut reg = kameo::registry::ACTOR_REGISTRY
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                reg.remove(crate::TASKS_ACTOR);
                reg.remove(::tools::REGISTRY_ACTOR);
                reg.remove(::tools::APPROVAL_ACTOR);
                reg.remove(::tools::ASK_ACTOR);
                reg.remove(::tools::JOBS_ACTOR);
            }
        }
        let _guard = UnregisterGuard;

        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&dir.path().join("tasks.sqlite"))
            .await
            .unwrap();
        let mut ledger = Ledger::new(
            store,
            crate::TasksConfig::default(),
            std::sync::Arc::new(crate::ledger::tests::MemThread::default()),
            std::sync::Arc::new(platform::time::now_ms),
            "test-engine".into(),
        );
        let session = runtime::SessionId::new();
        let router = std::sync::Arc::new(crate::ledger::tests::MemRouter::default());
        router
            .owner_sessions
            .lock()
            .unwrap()
            .insert(session.to_string());
        ledger.router = Some(router);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ItemChanged>();
        ledger.item_changed = Some(tx);
        let actor = crate::Tasks::spawn(crate::Tasks {
            ledger,
            escalations: crate::escalate::Escalations::default(),
            action_runner: Default::default(),
        });
        actor.register(crate::TASKS_ACTOR).unwrap();

        let cfg = figment::Figment::new()
            .merge(("tools.approvals", false))
            .merge(("tools.login_path", false));
        let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());
        let reg = ::tools::registry::start(&rt).await.unwrap();
        crate::tools::register(&reg).await;
        let server = rpc_core::Server::new(rt);
        let ext = jsonrpsee::Extensions::new();

        // 1) RPC round trip: item_create, item_update, item_list, item_get.
        let rpc_a = server
            .item_create(
                &ext,
                ItemCreate {
                    name: "RPC Item A".into(),
                    outcome: "RPC outcome A".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
            )
            .await
            .unwrap();
        let rpc_b = server
            .item_create(
                &ext,
                ItemCreate {
                    name: "RPC Item B".into(),
                    outcome: "RPC outcome B".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
            )
            .await
            .unwrap();
        let rpc_a_upd = server
            .item_update(
                &ext,
                rpc_a.id.0.clone(),
                ItemPatch {
                    outcome: Some("Updated outcome A".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(rpc_a_upd.outcome, "Updated outcome A");

        // 2) Tool round trip through ToolRegistry: item_create, item_update, task_create(item=),
        //    task_list(item=), task_update(item=), item_get, item_list.
        let ic_out = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "ic1".into(),
                name: "item_create".into(),
                args: serde_json::json!({
                    "name": "Tool Item",
                    "outcome": "Ship via tools",
                    "project": "theuth",
                    "owner": "user",
                }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!ic_out.is_error, "item_create failed: {}", ic_out.content);
        let tool_item: Item = serde_json::from_value(ic_out.structured.unwrap()).unwrap();

        let iu_out = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "iu1".into(),
                name: "item_update".into(),
                args: serde_json::json!({
                    "id": tool_item.id.0,
                    "outcome": "Ship via tools v2",
                }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!iu_out.is_error, "item_update failed: {}", iu_out.content);
        let tool_item_upd: Item = serde_json::from_value(iu_out.structured.unwrap()).unwrap();
        assert_eq!(tool_item_upd.outcome, "Ship via tools v2");

        let tc_out = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "tc1".into(),
                name: "task_create".into(),
                args: serde_json::json!({
                    "title": "task in item A",
                    "brief": "brief",
                    "state": "todo",
                    "owner": "user",
                    "project": "theuth",
                    "done_when": "done",
                    "item": rpc_a.id.0,
                }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!tc_out.is_error, "task_create failed: {}", tc_out.content);

        // Filter tasks by item via task_list tool.
        let tl_out = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "tl1".into(),
                name: "task_list".into(),
                args: serde_json::json!({ "item": rpc_a.id.0 }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!tl_out.is_error, "task_list failed: {}", tl_out.content);
        let tl_json = tl_out.structured.unwrap();
        assert_eq!(tl_json["count"], 1, "expected 1 task in rpc_a: {tl_json}");
        let task_id = TaskId(tl_json["tasks"][0]["id"].as_str().unwrap().to_owned());

        // Move task from rpc_a to rpc_b via task_update(item=).
        let tu_out = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "tu1".into(),
                name: "task_update".into(),
                args: serde_json::json!({
                    "id": task_id.0,
                    "item": rpc_b.id.0,
                }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!tu_out.is_error, "task_update failed: {}", tu_out.content);

        // Read via item_get tool AND RPC item_get + item_list.
        let ig_out = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "ig1".into(),
                name: "item_get".into(),
                args: serde_json::json!({ "id": rpc_a.id.0 }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!ig_out.is_error, "item_get failed: {}", ig_out.content);
        let got_a_tool: Item = serde_json::from_value(ig_out.structured.unwrap()).unwrap();
        assert_eq!(got_a_tool.status, ItemStatus::Done);
        assert!(got_a_tool.events.iter().any(|e| e.kind == "task_moved"));

        let got_b_rpc = server.item_get(rpc_b.id.0.clone()).await.unwrap();
        assert_eq!(got_b_rpc.tasks.len(), 1);
        assert_eq!(got_b_rpc.tasks[0].id, task_id);
        assert!(got_b_rpc.events.iter().any(|e| e.kind == "task_moved"));

        let listed_rpc = server
            .item_list(ItemFilter {
                project: Some("theuth".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(listed_rpc.iter().any(|i| i.id == rpc_a.id));
        assert!(listed_rpc.iter().any(|i| i.id == rpc_b.id));
        assert!(listed_rpc.iter().any(|i| i.id == tool_item.id));

        let il_out = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "il1".into(),
                name: "item_list".into(),
                args: serde_json::json!({ "project": "theuth" }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!il_out.is_error, "item_list failed: {}", il_out.content);
        assert_eq!(il_out.structured.unwrap()["count"], 3);

        // 3) Cross-item blocker surfaced via item_get/item_list tools and RPCs.
        let tc2_out = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "tc2".into(),
                name: "task_create".into(),
                args: serde_json::json!({
                    "title": "blocked on rpc_b task",
                    "brief": "brief",
                    "state": "todo",
                    "owner": "user",
                    "project": "theuth",
                    "done_when": "done",
                    "item": tool_item.id.0,
                    "blockers": [task_id.0],
                }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(
            !tc2_out.is_error,
            "task_create tc2 failed: {}",
            tc2_out.content
        );

        let ig_tool_out = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "ig2".into(),
                name: "item_get".into(),
                args: serde_json::json!({ "id": tool_item.id.0 }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!ig_tool_out.is_error);
        let got_tool_item: Item = serde_json::from_value(ig_tool_out.structured.unwrap()).unwrap();
        assert_eq!(got_tool_item.status, ItemStatus::Waiting);
        assert_eq!(
            got_tool_item.depends_on,
            vec![ItemDep {
                item: rpc_b.id.clone(),
                name: "RPC Item B".into(),
                count: 1,
            }]
        );
        let got_b_rpc2 = server.item_get(rpc_b.id.0.clone()).await.unwrap();
        assert_eq!(
            got_b_rpc2.blocks,
            vec![ItemDep {
                item: tool_item.id.clone(),
                name: "Tool Item".into(),
                count: 1,
            }]
        );
        let il_wait_out = reg
            .ask(::tools::Invoke(::tools::ToolCall {
                id: "il2".into(),
                name: "item_list".into(),
                args: serde_json::json!({ "project": "theuth", "status": "waiting" }),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(!il_wait_out.is_error);
        assert!(il_wait_out.content.contains("waiting on RPC Item B (1)"));
        assert_eq!(il_wait_out.structured.unwrap()["count"], 1);

        // Verify ItemChanged events streamed out.
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(
            events
                .iter()
                .any(|e| e.id == rpc_a.id && e.kind == ItemChangeKind::Created)
        );
        assert!(
            events
                .iter()
                .any(|e| e.id == rpc_a.id && e.kind == ItemChangeKind::Closed)
        );
        assert!(
            events
                .iter()
                .any(|e| e.id == rpc_b.id && e.kind == ItemChangeKind::TaskMoved)
        );
    }

    /// 8. `items` and `item_events` satisfy `replica::attach` alongside the existing task tables.
    #[tokio::test]
    async fn items_tables_attach_to_replica() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&dir.path().join("tasks.sqlite"))
            .await
            .unwrap();
        let engine = std::sync::Arc::new(
            replica::Engine::open(&dir.path().join("replica.sqlite"))
                .await
                .unwrap(),
        );
        let _handle = crate::attach_replica(&engine, &store).await.unwrap();
        let ledger = Ledger::new(
            store,
            crate::TasksConfig::default(),
            std::sync::Arc::new(crate::ledger::tests::MemThread::default()),
            std::sync::Arc::new(platform::time::now_ms),
            "test-engine".into(),
        );
        let item = ledger
            .create_item(
                ItemCreate {
                    name: "Replicated item".into(),
                    outcome: "Shows on every machine".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let got = ledger.get_item(&item.id).await.unwrap();
        assert_eq!(got.name, "Replicated item");
        assert!(!got.events.is_empty());
    }

    /// 9. Concurrent `ensure_upkeep` calls (across two Ledgers on one Store) yield
    /// ONE Upkeep item per project — including a non-ASCII UTF-8 project and unfiled (`None`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_ensure_upkeep_yields_single_item_including_non_ascii() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&dir.path().join("tasks.sqlite"))
            .await
            .unwrap();
        let mk_ledger = |s: crate::store::Store| {
            Ledger::new(
                s,
                crate::TasksConfig::default(),
                std::sync::Arc::new(crate::ledger::tests::MemThread::default()),
                std::sync::Arc::new(platform::time::now_ms),
                "test-engine".into(),
            )
        };
        let l1 = std::sync::Arc::new(mk_ledger(store.clone()));
        let l2 = std::sync::Arc::new(mk_ledger(store.clone()));

        let spawn_all = |inputs: Vec<(std::sync::Arc<Ledger>, Option<&'static str>)>| async move {
            let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(inputs.len()));
            let handles: Vec<_> = inputs
                .into_iter()
                .map(|(ledger, proj)| {
                    let b = barrier.clone();
                    tokio::spawn(async move {
                        b.wait().await;
                        ledger.ensure_upkeep(proj).await
                    })
                })
                .collect();
            let mut out = Vec::with_capacity(handles.len());
            for h in handles {
                out.push(h.await.unwrap());
            }
            out
        };

        // 8 concurrent ensure_upkeep calls across spawned tasks and two Ledgers.
        let ascii_results = spawn_all(vec![
            (l1.clone(), Some("theuth")),
            (l2.clone(), Some("theuth")),
            (l1.clone(), Some("  theuth  ")),
            (l2.clone(), Some("theuth")),
            (l1.clone(), Some("theuth")),
            (l2.clone(), Some(" theuth")),
            (l1.clone(), Some("theuth")),
            (l2.clone(), Some("theuth")),
        ])
        .await;
        let expected_ascii = ItemId::upkeep_for(Some("theuth"));
        assert!(
            uuid::Uuid::parse_str(&expected_ascii.0).is_ok(),
            "deterministic id must be valid UUID: {}",
            expected_ascii.0
        );
        for res in ascii_results {
            let row = res.unwrap();
            assert_eq!(row.id, expected_ascii);
            assert_eq!(row.project.as_deref(), Some("theuth"));
            assert!(row.is_upkeep);
        }
        let ascii_items = l1
            .list_items(&ItemFilter {
                project: Some("theuth".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            ascii_items.iter().filter(|i| i.is_upkeep).count(),
            1,
            "expected exactly one Upkeep item for 'theuth', got: {ascii_items:?}"
        );

        // Non-ASCII UTF-8 project (with surrounding whitespace normalized before derivation).
        let utf8_proj = "プロジェクト🚀";
        let utf8_results = spawn_all(vec![
            (l1.clone(), Some("  プロジェクト🚀  ")),
            (l2.clone(), Some(utf8_proj)),
            (l1.clone(), Some(utf8_proj)),
            (l2.clone(), Some("\u{3000}プロジェクト🚀")),
            (l1.clone(), Some(utf8_proj)),
            (l2.clone(), Some("プロジェクト🚀 ")),
            (l1.clone(), Some(utf8_proj)),
            (l2.clone(), Some(utf8_proj)),
        ])
        .await;
        let expected_utf8 = ItemId::upkeep_for(Some(utf8_proj));
        assert!(uuid::Uuid::parse_str(&expected_utf8.0).is_ok());
        assert_ne!(expected_utf8, expected_ascii);
        for res in utf8_results {
            let row = res.unwrap();
            assert_eq!(row.id, expected_utf8);
            assert_eq!(row.project.as_deref(), Some(utf8_proj));
        }
        let utf8_items = l1
            .list_items(&ItemFilter {
                project: Some(utf8_proj.into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(utf8_items.iter().filter(|i| i.is_upkeep).count(), 1);

        // Unfiled (None / whitespace-only) is distinct from a project literally named "unfiled".
        let unfiled_results = spawn_all(vec![
            (l1.clone(), None),
            (l2.clone(), Some("   ")),
            (l1.clone(), None),
            (l2.clone(), None),
        ])
        .await;
        let expected_unfiled = ItemId::upkeep_for(None);
        assert_ne!(expected_unfiled, ItemId::upkeep_for(Some("unfiled")));
        for res in unfiled_results {
            let row = res.unwrap();
            assert_eq!(row.id, expected_unfiled);
            assert_eq!(row.project, None);
        }
        let all_items = l1.list_items(&ItemFilter::default()).await.unwrap();
        assert_eq!(all_items.iter().filter(|i| i.is_upkeep).count(), 3);

        // Built-in Upkeep item cannot be moved to another project via update_item.
        let move_err = l1
            .update_item(
                &expected_ascii,
                ItemPatch {
                    project: Some("other".into()),
                    ..Default::default()
                },
                "user",
            )
            .await
            .unwrap_err();
        assert!(
            move_err.contains("cannot move the built-in Upkeep item"),
            "unexpected error: {move_err}"
        );
    }

    #[tokio::test]
    async fn task_create_no_item_inherits_parent_item() {
        let r = rig().await;
        let item_a = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Parent Item".into(),
                    outcome: "Ship parent work".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        let mut parent_in = mk_task("parent task", Owner::Agent("ops".into()));
        parent_in.item = Some(item_a.id.0.clone());
        let parent = r
            .ledger
            .create(parent_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        let mut child_in = mk_task("child task", Owner::Agent("ops".into()));
        child_in.parent = Some(parent.id.clone());
        child_in.item = None;
        let child = r
            .ledger
            .create(child_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(child.item.as_ref(), Some(&item_a.id));
    }

    #[tokio::test]
    async fn task_create_no_item_no_parent_defaults_to_project_upkeep() {
        let r = rig().await;
        assert!(
            r.ledger
                .list_items(&ItemFilter {
                    project: Some("theuth".into()),
                    ..Default::default()
                })
                .await
                .unwrap()
                .is_empty(),
            "no Upkeep should exist before the first defaulted task"
        );

        let mut t1_in = mk_task("standalone bug 1", Owner::Agent("ops".into()));
        t1_in.parent = None;
        t1_in.item = None;
        let t1 = r
            .ledger
            .create(t1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let upkeep_id = t1
            .item
            .clone()
            .expect("task with project and no item/parent must default to Upkeep");
        let upkeep = r.ledger.get_item(&upkeep_id).await.unwrap();
        assert!(upkeep.is_upkeep);
        assert_eq!(upkeep.name, UPKEEP_NAME);
        assert_eq!(upkeep.project.as_deref(), Some("theuth"));

        // Second task reuses the same per-project Upkeep without creating a duplicate.
        let mut t2_in = mk_task("standalone bug 2", Owner::Agent("ops".into()));
        t2_in.parent = None;
        t2_in.item = None;
        let t2 = r
            .ledger
            .create(t2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(t2.item.as_ref(), Some(&upkeep_id));
        let listed = r
            .ledger
            .list_items(&ItemFilter {
                project: Some("theuth".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);

        // Task with no project and no parent stays unfiled (does not invent a project).
        let mut no_proj_in = mk_task("unscoped task", Owner::Agent("ops".into()));
        no_proj_in.project = None;
        no_proj_in.parent = None;
        no_proj_in.item = None;
        let no_proj = r
            .ledger
            .create(no_proj_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(no_proj.project, None);
        assert_eq!(no_proj.item, None);
    }

    #[tokio::test]
    async fn task_create_explicit_item_wins_over_parent() {
        let r = rig().await;
        let item_a = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Item A".into(),
                    outcome: "Outcome A".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let item_b = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Item B".into(),
                    outcome: "Outcome B".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        let mut parent_in = mk_task("parent", Owner::Agent("ops".into()));
        parent_in.item = Some(item_a.id.0.clone());
        let parent = r
            .ledger
            .create(parent_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        let mut child_in = mk_task("child override", Owner::Agent("ops".into()));
        child_in.parent = Some(parent.id.clone());
        child_in.item = Some(item_b.id.0.clone());
        let child = r
            .ledger
            .create(child_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(child.item.as_ref(), Some(&item_b.id));

        // Explicit "none" detaches even when both parent and project exist.
        let mut detach_in = mk_task("child detached", Owner::Agent("ops".into()));
        detach_in.parent = Some(parent.id.clone());
        detach_in.item = Some("none".into());
        let detached = r
            .ledger
            .create(detach_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        assert_eq!(detached.item, None);
    }

    /// 9. Cross-item blockers yield `depends_on` and `blocks` with item id, name, and count
    ///    on both items in `item_get` and `item_list` (ledger + tools).
    #[tokio::test]
    async fn item_depends_on_and_blocks_in_get_and_list() {
        let r = rig().await;
        let profiles = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Tool profiles".into(),
                    outcome: "Profiles ship".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let graphs = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Task graphs".into(),
                    outcome: "Graphs ship".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        let mut p1_in = mk_task("profiles-1", Owner::Agent("ops".into()));
        p1_in.item = Some(profiles.id.0.clone());
        let p1 = r
            .ledger
            .create(p1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let mut p2_in = mk_task("profiles-2", Owner::Agent("ops".into()));
        p2_in.item = Some(profiles.id.0.clone());
        let p2 = r
            .ledger
            .create(p2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        // Two tasks in Task graphs wait on Tool profiles (3 crossing edges total).
        let mut g1_in = mk_task("graphs-1", Owner::Agent("ops".into()));
        g1_in.item = Some(graphs.id.0.clone());
        g1_in.blockers = vec![p1.id.0.clone(), p2.id.0.clone()];
        r.ledger
            .create(g1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let mut g2_in = mk_task("graphs-2", Owner::Agent("ops".into()));
        g2_in.item = Some(graphs.id.0.clone());
        g2_in.blockers = vec![p2.id.0.clone()];
        r.ledger
            .create(g2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        let expected_dep = ItemDep {
            item: profiles.id.clone(),
            name: "Tool profiles".into(),
            count: 3,
        };
        let expected_blk = ItemDep {
            item: graphs.id.clone(),
            name: "Task graphs".into(),
            count: 3,
        };

        // item_get on both sides.
        let got_graphs = r.ledger.get_item(&graphs.id).await.unwrap();
        assert_eq!(got_graphs.depends_on, vec![expected_dep.clone()]);
        assert!(got_graphs.blocks.is_empty());

        let got_profiles = r.ledger.get_item(&profiles.id).await.unwrap();
        assert!(got_profiles.depends_on.is_empty());
        assert_eq!(got_profiles.blocks, vec![expected_blk.clone()]);

        // item_list returns the same derived edges on both items.
        let listed = r
            .ledger
            .list_items(&ItemFilter {
                project: Some("theuth".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let list_graphs = listed.iter().find(|i| i.id == graphs.id).unwrap();
        let list_profiles = listed.iter().find(|i| i.id == profiles.id).unwrap();
        assert_eq!(list_graphs.depends_on, vec![expected_dep]);
        assert!(list_graphs.blocks.is_empty());
        assert!(list_profiles.depends_on.is_empty());
        assert_eq!(list_profiles.blocks, vec![expected_blk]);
    }

    /// 10. Closing the last crossing blocker removes the derived edge on both items.
    #[tokio::test]
    async fn closing_last_crossing_blocker_removes_item_dep_edge() {
        let mut r = rig().await;
        let upstream = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Upstream".into(),
                    outcome: "Blocker item".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let downstream = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Downstream".into(),
                    outcome: "Waiting item".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        let mut u1_in = mk_task("u1", Owner::Agent("ops".into()));
        u1_in.item = Some(upstream.id.0.clone());
        let u1 = r
            .ledger
            .create(u1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        let mut d1_in = mk_task("d1", Owner::Agent("ops".into()));
        d1_in.item = Some(downstream.id.0.clone());
        d1_in.blockers = vec![u1.id.0.clone()];
        r.ledger
            .create(d1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        let before_down = r.ledger.get_item(&downstream.id).await.unwrap();
        assert_eq!(before_down.depends_on.len(), 1);
        assert_eq!(before_down.depends_on[0].count, 1);
        assert_eq!(before_down.status, ItemStatus::Waiting);
        let before_up = r.ledger.get_item(&upstream.id).await.unwrap();
        assert_eq!(before_up.blocks.len(), 1);

        // Close the crossing blocker -> edge disappears on both sides.
        r.done(&u1.id, crate::DoneBecause::CriteriaMet, "user")
            .await
            .unwrap();

        let after_down = r.ledger.get_item(&downstream.id).await.unwrap();
        assert!(
            after_down.depends_on.is_empty(),
            "depends_on must clear when last crossing blocker closes: {:?}",
            after_down.depends_on
        );
        assert_eq!(after_down.status, ItemStatus::Ready);

        let after_up = r.ledger.get_item(&upstream.id).await.unwrap();
        assert!(
            after_up.blocks.is_empty(),
            "blocks must clear when last crossing blocker closes: {:?}",
            after_up.blocks
        );
    }

    /// 11. Blocked only by tasks in other items -> `waiting`; blocked inside or on non-task blocker -> `blocked`.
    #[tokio::test]
    async fn item_status_waiting_across_items_vs_blocked_inside() {
        let mut r = rig().await;
        let other = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Other".into(),
                    outcome: "External dependency".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let waiting_item = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Only cross-item".into(),
                    outcome: "Waits on Other".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let inside_item = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Blocked inside".into(),
                    outcome: "Has internal blocker".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let non_task_item = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Blocked on person".into(),
                    outcome: "Has non-task blocker".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        let mut o1_in = mk_task("o1", Owner::Agent("ops".into()));
        o1_in.item = Some(other.id.0.clone());
        let o1 = r
            .ledger
            .create(o1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        // Waiting item: every open task is blocked solely by o1 (in Other).
        let mut w1_in = mk_task("w1", Owner::Agent("ops".into()));
        w1_in.item = Some(waiting_item.id.0.clone());
        w1_in.blockers = vec![o1.id.0.clone()];
        r.ledger
            .create(w1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        // Inside-blocked item: i1 is blocked on person:alice, i2 is blocked on i1 (same item).
        let mut i1_in = mk_task("i1", Owner::Agent("ops".into()));
        i1_in.item = Some(inside_item.id.0.clone());
        let i1 = r
            .ledger
            .create(i1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        r.blocked(&i1.id, "decision:d-1", "user").await.unwrap();
        let mut i2_in = mk_task("i2", Owner::Agent("ops".into()));
        i2_in.item = Some(inside_item.id.0.clone());
        i2_in.blockers = vec![i1.id.0.clone()];
        r.ledger
            .create(i2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        // Non-task blocked item: blocked on person:alice.
        let mut n1_in = mk_task("n1", Owner::Agent("ops".into()));
        n1_in.item = Some(non_task_item.id.0.clone());
        let n1 = r
            .ledger
            .create(n1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        r.blocked(&n1.id, "person:alice", "user").await.unwrap();

        let got_waiting = r.ledger.get_item(&waiting_item.id).await.unwrap();
        assert_eq!(got_waiting.status, ItemStatus::Waiting);
        assert_eq!(got_waiting.depends_on.len(), 1);
        assert_eq!(got_waiting.depends_on[0].item, other.id);

        let got_inside = r.ledger.get_item(&inside_item.id).await.unwrap();
        assert_eq!(got_inside.status, ItemStatus::Blocked);

        let got_non_task = r.ledger.get_item(&non_task_item.id).await.unwrap();
        assert_eq!(got_non_task.status, ItemStatus::Blocked);
    }

    /// 12. An item with BOTH a cross-item blocker and an internal/non-task blocker reads `blocked`.
    #[tokio::test]
    async fn item_status_blocked_when_both_cross_item_and_internal() {
        let r = rig().await;
        let other = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "External".into(),
                    outcome: "External".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let mixed = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Mixed blockers".into(),
                    outcome: "Has both cross-item and internal blockers".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        let mut ext_in = mk_task("ext", Owner::Agent("ops".into()));
        ext_in.item = Some(other.id.0.clone());
        let ext = r
            .ledger
            .create(ext_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        // Task 1: blocked only on external item.
        let mut m1_in = mk_task("m1", Owner::Agent("ops".into()));
        m1_in.item = Some(mixed.id.0.clone());
        m1_in.blockers = vec![ext.id.0.clone()];
        let m1 = r
            .ledger
            .create(m1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        // Task 2: blocked on m1 (same item) AND ext (other item).
        let mut m2_in = mk_task("m2", Owner::Agent("ops".into()));
        m2_in.item = Some(mixed.id.0.clone());
        m2_in.blockers = vec![ext.id.0.clone(), m1.id.0.clone()];
        r.ledger
            .create(m2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        let got = r.ledger.get_item(&mixed.id).await.unwrap();
        assert_eq!(got.status, ItemStatus::Blocked);
        assert_eq!(
            got.depends_on,
            vec![ItemDep {
                item: other.id.clone(),
                name: "External".into(),
                count: 2,
            }]
        );

        // Also test non-task + cross-item on a single task.
        let mixed2 = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Mixed non-task".into(),
                    outcome: "Cross-item + person".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();
        let mut k1_in = mk_task("k1", Owner::Agent("ops".into()));
        k1_in.item = Some(mixed2.id.0.clone());
        k1_in.blockers = vec![ext.id.0.clone(), "person:alice".into()];
        r.ledger
            .create(k1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();
        let got2 = r.ledger.get_item(&mixed2.id).await.unwrap();
        assert_eq!(got2.status, ItemStatus::Blocked);
        assert_eq!(got2.depends_on.len(), 1);
    }

    /// 13. An intra-item blocker yields no `depends_on` or `blocks` edge.
    #[tokio::test]
    async fn intra_item_blocker_yields_no_item_dep_edge() {
        let r = rig().await;
        let solo = r
            .ledger
            .create_item(
                ItemCreate {
                    name: "Solo".into(),
                    outcome: "Self-contained".into(),
                    project: Some("theuth".into()),
                    owner: Owner::User,
                },
                "user",
            )
            .await
            .unwrap();

        let mut t1_in = mk_task("t1", Owner::Agent("ops".into()));
        t1_in.item = Some(solo.id.0.clone());
        let t1 = r
            .ledger
            .create(t1_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        let mut t2_in = mk_task("t2", Owner::Agent("ops".into()));
        t2_in.item = Some(solo.id.0.clone());
        t2_in.blockers = vec![t1.id.0.clone()];
        r.ledger
            .create(t2_in, "user", None, WakeReason::Assigned)
            .await
            .unwrap();

        let got = r.ledger.get_item(&solo.id).await.unwrap();
        assert!(got.depends_on.is_empty());
        assert!(got.blocks.is_empty());
        assert!(got.cross_item_edges.is_empty());
    }
}
