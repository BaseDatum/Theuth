//! `agent.auto_archive`: the sweep that archives inactive root chats and
//! finished subagent children ([`crate::auto_archive`] holds the rules), plus
//! the bulk [`ArchiveFinishedSubagents`] action.
//!
//! [`AutoArchiveSweep`] snapshots nothing itself: the Jobs counts, checked-out
//! task sessions, open `child_result` waits, `last_stop` reasons, and durable
//! sessions are read off the mailbox, then [`AutoArchiveRound`] applies the
//! eligibility rules and archives through [`Agents::archive_session`] — the
//! path the sidebar's Archive action takes.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use runtime::SessionId;

use super::Agents;
use crate::auto_archive::{self, ArchiveFinishedSubagentsResult, AutoArchiveConfig};
use crate::{
    AgentEvent, ArchiveFinishedSubagents, AutoArchiveSweep, ObservedState, SessionSummary,
    SetAutoArchive,
};

/// How often the sweep runs.
pub(super) const SWEEP_EVERY: Duration = Duration::from_secs(3600);
/// The first sweep waits this long after startup, so interrupted turns resume
/// (and count as running) first.
pub(super) const FIRST_SWEEP: Duration = Duration::from_secs(120);
/// Longest the Jobs actor or tasks checkout provider may take to answer; a
/// round they do not answer in is skipped (fail closed).
const JOBS_PROBE: Duration = Duration::from_secs(5);

/// Off-mailbox snapshot for one [`AutoArchiveSweep`] round.
struct SweepSnapshot {
    jobs: HashSet<SessionId>,
    checked_out: HashSet<SessionId>,
    open_child_waits: HashSet<SessionId>,
    last_stops: HashMap<SessionId, String>,
    rows: Vec<SessionSummary>,
}

/// `tell` (internal): a sweep's Jobs + checkouts + durable sessions reading,
/// all fetched off `Agents`'s mailbox. `None` = Jobs or tasks checkout query
/// did not answer, so nothing is archived this round (a live job or checkout
/// could not be ruled out).
struct AutoArchiveRound(Option<SweepSnapshot>);

impl Message<AutoArchiveSweep> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: AutoArchiveSweep, ctx: &mut Context<Self, ()>) {
        if !self.cfg.auto_archive.enabled {
            return;
        }
        let me = ctx.actor_ref().clone();
        let store = self.store.clone();
        tokio::spawn(async move {
            let Some(jobs) = live_job_sessions().await else {
                let _ = me.tell(AutoArchiveRound(None)).await;
                return;
            };
            let Some(checked_out) = auto_archive::query_checked_out_sessions(JOBS_PROBE).await
            else {
                let _ = me.tell(AutoArchiveRound(None)).await;
                return;
            };
            // Durable sessions only: a private tree closes with its owner (51 §4).
            // Fetched off `Agents`'s mailbox so slow/large session lists never stall actor handling.
            let rows = match store.list_sessions().await {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!("auto-archive: list sessions: {e:#}");
                    return;
                }
            };
            let open_child_waits = match store.child_waits(crate::store::Scope::All).await {
                Ok(waits) => waits
                    .into_iter()
                    .filter_map(|w| w.target.parse::<SessionId>().ok())
                    .collect(),
                Err(e) => {
                    tracing::warn!("auto-archive: child_waits: {e:#}");
                    return;
                }
            };
            let child_ids: Vec<SessionId> = rows
                .iter()
                .filter(|r| auto_archive::is_subagent_row(r) && !r.archived)
                .map(|r| r.id)
                .collect();
            let last_stops = match store.last_stops(&child_ids).await {
                Ok(m) => m,
                Err(e) => {
                    tracing::warn!("auto-archive: last_stops: {e:#}");
                    return;
                }
            };
            let _ = me
                .tell(AutoArchiveRound(Some(SweepSnapshot {
                    jobs,
                    checked_out,
                    open_child_waits,
                    last_stops,
                    rows,
                })))
                .await;
        });
    }
}

/// Sessions holding a running job, a PTY or an armed reminder. No Jobs actor
/// runs none; one that does not answer in [`JOBS_PROBE`] yields `None`.
async fn live_job_sessions() -> Option<HashSet<SessionId>> {
    let Ok(Some(jobs)) = ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR) else {
        return Some(HashSet::new());
    };
    match tokio::time::timeout(JOBS_PROBE, jobs.ask(tools::jobs::LiveCounts)).await {
        Ok(Ok(rows)) => Some(
            rows.into_iter()
                .filter(|r| !(r.jobs.is_empty() && r.ptys.is_empty() && r.reminders.is_empty()))
                .map(|r| r.session)
                .collect(),
        ),
        _ => None,
    }
}

impl Message<AutoArchiveRound> for Agents {
    type Reply = ();

    async fn handle(
        &mut self,
        AutoArchiveRound(data): AutoArchiveRound,
        _: &mut Context<Self, ()>,
    ) {
        let Some(snap) = data else {
            tracing::debug!("auto-archive: jobs/checkouts did not answer; skipped this round");
            return;
        };
        self.auto_archive_with_snapshot(snap).await;
    }
}

impl Message<ArchiveFinishedSubagents> for Agents {
    type Reply = Result<ArchiveFinishedSubagentsResult, String>;

    async fn handle(
        &mut self,
        m: ArchiveFinishedSubagents,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if let Some(caller) = m.caller
            && caller != m.session
        {
            let store = self.store_for(caller);
            let caller_row = store.session(caller).await.ok().flatten();
            let is_root_theuth = caller_row
                .as_ref()
                .is_some_and(|r| r.parent.is_none() && r.desk.as_deref() == Some("theuth"));
            let is_owner_chat = match caller_row.as_ref() {
                Some(row) => self.is_owner_chat(row).await,
                None => false,
            };
            let is_descendant = store
                .descendants(caller)
                .await
                .unwrap_or_default()
                .iter()
                .any(|(_, r)| r.id == m.session);
            if !is_root_theuth && !is_owner_chat && !is_descendant {
                return Err(format!(
                    "cannot archive subagents of session:{}: only that session, an ancestor, an owner chat, or the root `theuth` desk may do so",
                    m.session
                ));
            }
        }
        let jobs = live_job_sessions()
            .await
            .ok_or_else(|| "jobs actor did not answer; refusing to archive subagents".to_owned())?;
        let checked_out = auto_archive::query_checked_out_sessions(JOBS_PROBE)
            .await
            .ok_or_else(|| {
                "tasks store did not answer; refusing to archive subagents".to_owned()
            })?;
        self.archive_finished_subagents_with(m.session, &jobs, &checked_out)
            .await
    }
}

impl Agents {
    /// Archive every root chat [`auto_archive::eligible`] picks and every
    /// finished subagent [`auto_archive::child_eligible`] picks now; `jobs` =
    /// the sessions holding a live job, PTY or reminder. Returns archived ids.
    #[cfg(test)]
    pub(super) async fn auto_archive_round(&mut self, jobs: &HashSet<SessionId>) -> Vec<SessionId> {
        let checked_out = auto_archive::query_checked_out_sessions(JOBS_PROBE)
            .await
            .unwrap_or_default();
        self.auto_archive_round_with(jobs, &checked_out).await
    }

    #[cfg(test)]
    pub(super) async fn auto_archive_round_with(
        &mut self,
        jobs: &HashSet<SessionId>,
        checked_out: &HashSet<SessionId>,
    ) -> Vec<SessionId> {
        if !self.cfg.auto_archive.enabled {
            return Vec::new();
        }
        let rows = match self.store.list_sessions().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("auto-archive: list sessions: {e:#}");
                return Vec::new();
            }
        };
        let open_child_waits = self
            .store
            .child_waits(crate::store::Scope::All)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|w| w.target.parse::<SessionId>().ok())
            .collect();
        let child_ids: Vec<SessionId> = rows
            .iter()
            .filter(|r| auto_archive::is_subagent_row(r) && !r.archived)
            .map(|r| r.id)
            .collect();
        let last_stops = self.store.last_stops(&child_ids).await.unwrap_or_default();
        self.auto_archive_with_snapshot(SweepSnapshot {
            jobs: jobs.clone(),
            checked_out: checked_out.clone(),
            open_child_waits,
            last_stops,
            rows,
        })
        .await
    }

    async fn running_actors_among(
        &self,
        ids: impl IntoIterator<Item = SessionId>,
    ) -> HashSet<SessionId> {
        let mut out = HashSet::new();
        for id in ids {
            if let Some(actor) = self.live(id).cloned()
                && actor.is_running().await
            {
                out.insert(id);
            }
        }
        out
    }

    fn is_child_finished(
        &self,
        row: &SessionSummary,
        last_stops: &HashMap<SessionId, String>,
        open_child_waits: &HashSet<SessionId>,
    ) -> bool {
        let id = row.id;
        if open_child_waits.contains(&id) {
            return false;
        }
        if self
            .child_delivery
            .get(&id)
            .is_some_and(|d| d.pending_final.is_some())
            || self
                .undelivered
                .values()
                .any(|v| v.iter().any(|u| u.child == id))
        {
            return false;
        }
        if let Some(obs) = &row.observed {
            return matches!(
                obs.state,
                ObservedState::Completed | ObservedState::Failed | ObservedState::Cancelled
            );
        }
        let stop = self
            .last_stop
            .get(&id)
            .map(|(s, _)| s.as_str())
            .or_else(|| last_stops.get(&id).map(String::as_str));
        if let Some(reason) = stop {
            return !matches!(reason, "suspended" | "interrupted");
        }
        if row.finished_at.is_some() || self.display_activity.stopped.contains(&id) {
            return true;
        }
        // Legacy backlog (pre-0033 rows without `finished_at`/`last_stop`):
        // cold rows with no live actor and no open `child_result` wait.
        self.live(id).is_none()
    }

    fn is_child_busy(
        &self,
        id: SessionId,
        jobs: &HashSet<SessionId>,
        checked_out: &HashSet<SessionId>,
        running_actors: &HashSet<SessionId>,
    ) -> bool {
        self.busy(id)
            || jobs.contains(&id)
            || checked_out.contains(&id)
            || running_actors.contains(&id)
            || self.parking.contains_key(&id)
            || self.usage_parks.contains_key(&id)
            || !self.ledger.is_idle(id)
            || self.activity.waits.keys().any(|(caller, _)| *caller == id)
            || self
                .display_activity
                .reminders
                .get(&id)
                .is_some_and(|m| !m.is_empty())
            || self
                .display_activity
                .jobs
                .get(&id)
                .is_some_and(|m| !m.is_empty())
            || self
                .display_activity
                .schedules
                .get(&id)
                .is_some_and(|v| !v.is_empty())
    }

    async fn auto_archive_with_snapshot(&mut self, snap: SweepSnapshot) -> Vec<SessionId> {
        let cfg = self.cfg.auto_archive;
        if !cfg.enabled {
            return Vec::new();
        }
        let SweepSnapshot {
            jobs,
            checked_out,
            open_child_waits,
            last_stops,
            rows,
        } = snap;
        let now = chrono::Utc::now();
        let unarchived_ids: Vec<SessionId> =
            rows.iter().filter(|r| !r.archived).map(|r| r.id).collect();
        let running_actors = self.running_actors_among(unarchived_ids).await;

        // 1. Inactive root chats (existing rule).
        let stale_roots: Vec<(SessionId, Duration, Option<String>)> =
            auto_archive::candidates(&rows, |id| {
                jobs.contains(&id)
                    || checked_out.contains(&id)
                    || running_actors.contains(&id)
                    || self.busy(id)
            })
            .into_iter()
            .filter_map(|c| {
                let age = auto_archive::eligible(&cfg, &c, now)?;
                let project = rows.iter().find(|r| r.id == c.root)?.project.clone();
                Some((c.root, age, project))
            })
            .collect();
        let mut done = Vec::new();
        let mut archived_roots = HashSet::new();
        for (session, age, project) in stale_roots {
            if let Err(e) = self.archive_session(session, true).await {
                tracing::warn!(session = %session, "auto-archive: {e}");
                continue;
            }
            tracing::info!(
                session = %session,
                age = %humantime::format_duration(Duration::from_secs(age.as_secs())),
                after = %auto_archive::format_after(cfg.after),
                "auto-archive: archived inactive chat"
            );
            // Open lists refetch on it (as after a move); the root's project is unchanged.
            self.rt
                .publish(AgentEvent::SessionMetadataChanged { session, project })
                .await;
            archived_roots.insert(session);
            done.push(session);
        }

        // 2. Finished subagent children (new rule, default 24h idle delay).
        if !cfg.subagents_after.is_zero() {
            let stale_children: Vec<(SessionId, SessionId, Duration, Option<String>)> =
                auto_archive::child_candidates(
                    &rows,
                    |r| self.is_child_finished(r, &last_stops, &open_child_waits),
                    |r| self.is_child_busy(r.id, &jobs, &checked_out, &running_actors),
                )
                .into_iter()
                .filter_map(|c| {
                    if c.root.is_some_and(|root| archived_roots.contains(&root)) {
                        return None;
                    }
                    let age = auto_archive::child_eligible(&cfg, &c, now)?;
                    let project = rows.iter().find(|r| r.id == c.session)?.project.clone();
                    Some((c.session, c.parent, age, project))
                })
                .collect();
            let mut touched_parents: HashSet<SessionId> = HashSet::new();
            for (session, parent, age, project) in stale_children {
                if let Err(e) = self.archive_session(session, true).await {
                    tracing::warn!(session = %session, "auto-archive subagent: {e}");
                    continue;
                }
                tracing::info!(
                    session = %session,
                    parent = %parent,
                    age = %humantime::format_duration(Duration::from_secs(age.as_secs())),
                    after = %auto_archive::format_subagents_after(cfg.subagents_after),
                    "auto-archive: archived finished subagent"
                );
                self.rt
                    .publish(AgentEvent::SessionMetadataChanged { session, project })
                    .await;
                touched_parents.insert(parent);
                done.push(session);
            }
            for parent in touched_parents {
                let project = rows
                    .iter()
                    .find(|r| r.id == parent)
                    .and_then(|r| r.project.clone());
                self.rt
                    .publish(AgentEvent::SessionMetadataChanged {
                        session: parent,
                        project,
                    })
                    .await;
            }
        }
        done
    }

    /// Bulk-archive every finished, idle subagent descendant of `parent`,
    /// leaving live/running/waiting/jobbed/checked-out subagents untouched.
    pub(crate) async fn archive_finished_subagents_with(
        &mut self,
        parent: SessionId,
        jobs: &HashSet<SessionId>,
        checked_out: &HashSet<SessionId>,
    ) -> Result<ArchiveFinishedSubagentsResult, String> {
        let store = self.store_for(parent).clone();
        let parent_row = store
            .session(parent)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("session:{parent} not found"))?;
        let descendants = store.descendants(parent).await.map_err(|e| e.to_string())?;
        let mut rows: Vec<SessionSummary> = Vec::with_capacity(1 + descendants.len());
        rows.push(parent_row.clone());
        for (_, r) in descendants {
            rows.push(r);
        }
        let open_child_waits: HashSet<SessionId> = store
            .child_waits(crate::store::Scope::All)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter_map(|w| w.target.parse::<SessionId>().ok())
            .collect();
        let child_ids: Vec<SessionId> = rows
            .iter()
            .skip(1)
            .filter(|r| auto_archive::is_subagent_row(r) && !r.archived)
            .map(|r| r.id)
            .collect();
        let last_stops = store
            .last_stops(&child_ids)
            .await
            .map_err(|e| e.to_string())?;
        let running_actors = self.running_actors_among(child_ids.iter().copied()).await;

        let candidates = auto_archive::child_candidates(
            &rows,
            |r| self.is_child_finished(r, &last_stops, &open_child_waits),
            |r| self.is_child_busy(r.id, jobs, checked_out, &running_actors),
        );

        let mut archived = Vec::new();
        let mut skipped_live = 0usize;
        for c in candidates {
            if c.session == parent || c.archived {
                continue;
            }
            if !auto_archive::child_eligible_bulk(&c) {
                skipped_live += 1;
                continue;
            }
            if let Err(e) = self.archive_session(c.session, true).await {
                tracing::warn!(session = %c.session, "archive_finished_subagents: {e}");
                skipped_live += 1;
                continue;
            }
            let project = rows
                .iter()
                .find(|r| r.id == c.session)
                .and_then(|r| r.project.clone());
            self.rt
                .publish(AgentEvent::SessionMetadataChanged {
                    session: c.session,
                    project,
                })
                .await;
            archived.push(c.session);
        }
        if !archived.is_empty() {
            self.rt
                .publish(AgentEvent::SessionMetadataChanged {
                    session: parent,
                    project: parent_row.project,
                })
                .await;
        }
        let count = archived.len();
        Ok(ArchiveFinishedSubagentsResult {
            archived,
            count,
            skipped_live,
        })
    }
}

impl Agents {
    /// `id` runs a turn, waits on an approval or a reply, or has a queued or
    /// running child spawn.
    pub(super) fn busy(&self, id: SessionId) -> bool {
        self.running.contains(&id)
            || self.approvals.contains_key(&id)
            || self.child_turns.contains_key(&id)
            || self.queued.contains_key(&id)
            || self.waits.values().any(|w| w.session == id)
    }
}

impl Message<SetAutoArchive> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetAutoArchive,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let after = auto_archive::check_after(Duration::from_secs(m.after_secs))?;
        let next = AutoArchiveConfig {
            enabled: m.enabled,
            after,
            subagents_after: self.cfg.auto_archive.subagents_after,
        };
        Arc::make_mut(&mut self.cfg).auto_archive = next;
        let path = self.rt.data_dir.join("config.yaml");
        for (key, value) in [
            ("enabled", m.enabled.to_string()),
            ("after", auto_archive::format_after(after)),
        ] {
            if let Err(e) =
                runtime::write_nested_config_value(&path, "agent", "auto_archive", key, &value)
            {
                tracing::warn!("config.yaml: {e}");
            }
        }
        // Applies at once: a shorter wait archives what is now past it.
        if next.enabled {
            let me = ctx.actor_ref().clone();
            tokio::spawn(async move {
                let _ = me.tell(AutoArchiveSweep).await;
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::Duration;

    use runtime::SessionId;

    use crate::auto_archive::AutoArchiveConfig;

    /// The sweep archives an old root through the Archive action's path (its
    /// child follows the root), and leaves desks, pinned, running, job-holding,
    /// recent and recently-active-child trees alone; off, it archives nothing.
    #[tokio::test]
    async fn sweep_archives_only_idle_plain_roots() {
        let (_scratch, mut a) = super::super::tests::agents_with(false).await;
        let ids: Vec<SessionId> = (0..8).map(|_| SessionId::new()).collect();
        let [
            old,
            old_child,
            desk,
            pinned,
            running,
            jobbed,
            recent,
            busy_tree,
        ] = ids[..]
        else {
            unreachable!()
        };
        let busy_child = SessionId::new();
        for (id, parent) in [
            (old, None),
            (old_child, Some(old)),
            (desk, None),
            (pinned, None),
            (running, None),
            (jobbed, None),
            (recent, None),
            (busy_tree, None),
            (busy_child, Some(busy_tree)),
        ] {
            a.store
                .create_session(id, "m", parent, None, None)
                .await
                .unwrap();
        }
        let month_ago = (chrono::Utc::now() - chrono::Duration::days(30)).to_rfc3339();
        for id in [old, old_child, desk, pinned, running, jobbed, busy_tree] {
            a.store
                .exec_for_test(&format!(
                    "UPDATE sessions SET updated_at = '{month_ago}' WHERE id = '{id}'"
                ))
                .await;
        }
        a.store.set_desk(desk, Some("writer")).await.unwrap();
        a.store.set_pinned(pinned, true).await.unwrap();
        a.running.insert(running);
        let jobs = HashSet::from([jobbed]);

        Arc::make_mut(&mut a.cfg).auto_archive = AutoArchiveConfig {
            enabled: false,
            ..AutoArchiveConfig::default()
        };
        assert!(
            a.auto_archive_round(&jobs).await.is_empty(),
            "off archives nothing"
        );

        Arc::make_mut(&mut a.cfg).auto_archive = AutoArchiveConfig::default();
        assert_eq!(a.auto_archive_round(&jobs).await, vec![old]);
        let archived: HashSet<SessionId> = a
            .store
            .list_sessions()
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.archived)
            .map(|s| s.id)
            .collect();
        assert_eq!(archived, HashSet::from([old, old_child]));
        // Already archived: the next sweep leaves it be.
        assert!(a.auto_archive_round(&jobs).await.is_empty());

        // A shorter wait catches the recent chat once it is past it.
        Arc::make_mut(&mut a.cfg).auto_archive.after = Duration::from_secs(3600);
        let two_hours_ago = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
        a.store
            .exec_for_test(&format!(
                "UPDATE sessions SET updated_at = '{two_hours_ago}' WHERE id = '{recent}'"
            ))
            .await;
        assert_eq!(a.auto_archive_round(&jobs).await, vec![recent]);
    }

    /// Auto-archive sweep archives finished, stopped, legacy-backlog, and
    /// completed-observed subagents past `subagents_after` (default 24h) while
    /// NEVER archiving recent, running, waiting (reply / wait_peer / open
    /// child_result), job/PTY/reminder-holding, task-checked-out, suspended,
    /// active-observed, or live-descendant children.
    #[tokio::test]
    async fn sweep_archives_finished_subagents_after_delay_and_preserves_live_and_waiting() {
        let (_scratch, mut a) = super::super::tests::agents_with(true).await;
        let desk = SessionId::new();
        a.store
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();
        a.store.set_desk(desk, Some("theuth")).await.unwrap();

        let mk_child = |parent: SessionId, name: &'static str| (SessionId::new(), parent, name);
        let (finished_old, _, _) = mk_child(desk, "finished-old");
        let (stopped_old, _, _) = mk_child(desk, "stopped-old");
        let (backlog_old, _, _) = mk_child(desk, "backlog-old");
        let (finished_recent, _, _) = mk_child(desk, "finished-recent");
        let (running_child, _, _) = mk_child(desk, "running-child");
        let (waiting_reply, _, _) = mk_child(desk, "waiting-reply");
        let (waiting_peer, _, _) = mk_child(desk, "waiting-peer");
        let (open_wait_child, _, _) = mk_child(desk, "open-wait-child");
        let (job_child, _, _) = mk_child(desk, "job-child");
        let (checked_out_child, _, _) = mk_child(desk, "checked-out-child");
        let (suspended_child, _, _) = mk_child(desk, "suspended-child");
        let (parent_with_live_gc, _, _) = mk_child(desk, "parent-with-live-gc");
        let (live_gc, _, _) = mk_child(parent_with_live_gc, "live-gc");
        let (obs_running, _, _) = mk_child(desk, "obs-running");
        let (obs_done, _, _) = mk_child(desk, "obs-done");

        for (id, parent, name) in [
            (finished_old, desk, "finished-old"),
            (stopped_old, desk, "stopped-old"),
            (backlog_old, desk, "backlog-old"),
            (finished_recent, desk, "finished-recent"),
            (running_child, desk, "running-child"),
            (waiting_reply, desk, "waiting-reply"),
            (waiting_peer, desk, "waiting-peer"),
            (open_wait_child, desk, "open-wait-child"),
            (job_child, desk, "job-child"),
            (checked_out_child, desk, "checked-out-child"),
            (suspended_child, desk, "suspended-child"),
            (parent_with_live_gc, desk, "parent-with-live-gc"),
            (live_gc, parent_with_live_gc, "live-gc"),
            (obs_running, desk, "obs-running"),
            (obs_done, desk, "obs-done"),
        ] {
            a.store
                .create_session(id, "m", Some(parent), Some(name), None)
                .await
                .unwrap();
        }

        let old_ts = (chrono::Utc::now() - chrono::Duration::hours(30)).to_rfc3339();
        let recent_ts = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();

        // Stamp finished_at + last_stop + updated_at for finished/stopped/etc.
        for id in [
            finished_old,
            running_child,
            waiting_reply,
            waiting_peer,
            open_wait_child,
            job_child,
            checked_out_child,
            parent_with_live_gc,
        ] {
            a.store
                .exec_for_test(&format!(
                    "UPDATE sessions SET updated_at = '{old_ts}', finished_at = '{old_ts}', last_stop = 'end_turn' WHERE id = '{id}'"
                ))
                .await;
        }
        // Stopped child
        a.store.mark_stopped_if_unset(stopped_old).await.unwrap();
        a.store
            .exec_for_test(&format!(
                "UPDATE sessions SET updated_at = '{old_ts}', finished_at = '{old_ts}' WHERE id = '{stopped_old}'"
            ))
            .await;
        // Legacy backlog child (no finished_at/last_stop, cold, no open wait)
        a.store
            .exec_for_test(&format!(
                "UPDATE sessions SET updated_at = '{old_ts}' WHERE id = '{backlog_old}'"
            ))
            .await;
        // Recently finished child (< 24h)
        a.store
            .exec_for_test(&format!(
                "UPDATE sessions SET updated_at = '{recent_ts}', finished_at = '{recent_ts}', last_stop = 'end_turn' WHERE id = '{finished_recent}'"
            ))
            .await;
        // Suspended child (usage-limit park, not finished)
        a.store
            .exec_for_test(&format!(
                "UPDATE sessions SET updated_at = '{old_ts}', finished_at = '{old_ts}', last_stop = 'suspended' WHERE id = '{suspended_child}'"
            ))
            .await;
        // Observed children
        a.store
            .exec_for_test(&format!(
                "UPDATE sessions SET kind = 'observed', observed_source = 'omp_task', observed_state = 'running', observed_cost_rule = 'unreported', updated_at = '{old_ts}' WHERE id = '{obs_running}'"
            ))
            .await;
        a.store
            .exec_for_test(&format!(
                "UPDATE sessions SET kind = 'observed', observed_source = 'omp_task', observed_state = 'completed', observed_cost_rule = 'unreported', updated_at = '{old_ts}', finished_at = '{old_ts}' WHERE id = '{obs_done}'"
            ))
            .await;

        // Live / waiting guards
        a.running.insert(running_child);
        a.running.insert(live_gc);
        a.mirror(waiting_reply).await;
        let (wait_tx, _wait_rx) = tokio::sync::oneshot::channel();
        a.waits.insert(
            uuid::Uuid::new_v4(),
            super::super::Wait {
                session: waiting_reply,
                to: format!("session:{desk}"),
                generation: a.communication.0.write().generation(waiting_reply).unwrap(),
                tx: wait_tx,
                since_ms: 0,
            },
        );
        a.activity.waits.insert(
            (waiting_peer, desk),
            crate::activity::PeerWait {
                caller: waiting_peer,
                call_id: "call-wait-peer".into(),
                child: desk,
                name: "theuth".into(),
                until: vec![crate::activity::PeerStateWord::Idle],
                deadline: None,
                since: std::time::Instant::now(),
            },
        );
        super::super::child_waits::child_spawned(&mut a, desk, open_wait_child, "call-open", None)
            .await;

        let jobs = HashSet::from([job_child]);
        let checked_out = HashSet::from([checked_out_child]);

        let archived = a.auto_archive_round_with(&jobs, &checked_out).await;
        let archived_set: HashSet<SessionId> = archived.into_iter().collect();
        assert_eq!(
            archived_set,
            HashSet::from([finished_old, stopped_old, backlog_old, obs_done]),
            "only finished/stopped/backlog/completed-observed children past 24h should archive"
        );

        // Verify desk itself and every live/waiting/recent/checked-out child stayed unarchived.
        let rows = a.store.list_sessions().await.unwrap();
        let is_archived = |id: SessionId| rows.iter().find(|r| r.id == id).unwrap().archived;
        assert!(!is_archived(desk), "desk must stay unarchived");
        for kept in [
            finished_recent,
            running_child,
            waiting_reply,
            waiting_peer,
            open_wait_child,
            job_child,
            checked_out_child,
            suspended_child,
            parent_with_live_gc,
            live_gc,
            obs_running,
        ] {
            assert!(!is_archived(kept), "session {kept} must NOT be archived");
        }
        for gone in [finished_old, stopped_old, backlog_old, obs_done] {
            assert!(is_archived(gone), "session {gone} MUST be archived");
        }

        // Next sweep is a no-op (already archived).
        assert!(
            a.auto_archive_round_with(&jobs, &checked_out)
                .await
                .is_empty()
        );
    }

    /// Archived children leave `list_agents`, `list_activity`, and default
    /// `discover_peers` (`include_archived: false`), stay searchable with
    /// `hit.archived == true`, stay visible when `discover_peers` passes
    /// `include_archived: true`, can be manually unarchived, and are
    /// automatically unarchived when messaged (via `Deliver` or `Agents::input`).
    #[tokio::test]
    async fn archived_subagents_exclusions_search_restore_and_unarchive_on_message() {
        let (_scratch, mut a) = super::super::tests::agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (child_arch, _) = a
            .session(None, Some((root, "worker-archived")), None, (None, None))
            .await
            .unwrap();
        let (child_live, _) = a
            .session(None, Some((root, "worker-live")), None, (None, None))
            .await
            .unwrap();
        a.store
            .set_title(child_arch, "Unique needle archived worker")
            .await
            .unwrap();
        a.store
            .set_title(child_live, "Active worker")
            .await
            .unwrap();

        // Archive only `child_arch`.
        a.archive_session(child_arch, true).await.unwrap();

        // Store reports child_arch archived while root and child_live stay unarchived.
        assert!(a.store.session(child_arch).await.unwrap().unwrap().archived);
        assert!(!a.store.session(root).await.unwrap().unwrap().archived);
        assert!(!a.store.session(child_live).await.unwrap().unwrap().archived);

        // `list_agents` (session's children list) excludes archived child.
        let kids = a.view().agents(root).await;
        assert!(kids.iter().any(|k| k.id == child_live));
        assert!(
            !kids.iter().any(|k| k.id == child_arch),
            "archived child must leave list_agents"
        );

        // `list_activity` excludes archived child.
        let activity = a.view().activity_rows().await;
        assert!(
            !activity.iter().any(|r| r.id == child_arch),
            "archived child must leave list_activity"
        );

        // Default `discover_peers` excludes archived child; `include_archived: true` includes it.
        let read = super::super::PeerRead::fetch(&a.store, &a.communication, root)
            .await
            .unwrap();
        let default_peers = a.directory_from(root, read, false).unwrap();
        assert!(
            default_peers
                .iter()
                .any(|p| p.address == format!("session:{child_live}"))
        );
        assert!(
            !default_peers
                .iter()
                .any(|p| p.address == format!("session:{child_arch}")),
            "archived child must leave default discover_peers"
        );
        let read2 = super::super::PeerRead::fetch(&a.store, &a.communication, root)
            .await
            .unwrap();
        let all_peers = a.directory_from(root, read2, true).unwrap();
        assert!(
            all_peers
                .iter()
                .any(|p| p.address == format!("session:{child_arch}")),
            "include_archived=true discover_peers must still find archived child"
        );

        // Search still finds archived child and marks `archived: true`.
        let index = crate::search::Index::build(&a.store).await.unwrap();
        let hits = index.search("Unique needle archived", 10);
        let hit = hits
            .iter()
            .find(|h| h.session == child_arch)
            .expect("search must still find archived child");
        assert!(hit.archived, "search hit must carry archived=true");

        // Manual unarchive restores child to `list_agents` and default `discover_peers`.
        a.archive_session(child_arch, false).await.unwrap();
        assert!(!a.store.session(child_arch).await.unwrap().unwrap().archived);
        assert!(
            a.view()
                .agents(root)
                .await
                .iter()
                .any(|k| k.id == child_arch)
        );

        // Re-archive, then send a peer message (`Deliver`) -> automatically unarchives it!
        a.archive_session(child_arch, true).await.unwrap();
        assert!(a.store.session(child_arch).await.unwrap().unwrap().archived);
        let delivered = a
            .deliver(
                super::super::Deliver {
                    from: root,
                    to: format!("session:{child_arch}"),
                    text: "wake back up".into(),
                    await_reply: false,
                    reply_to: None,
                    request_id: None,
                    admitted: tokio_util::sync::CancellationToken::new(),
                },
                None,
            )
            .await
            .expect("peer message to archived child must succeed");
        assert_eq!(
            delivered.receipt.state,
            crate::communication::PeerMessageState::Accepted
        );
        assert!(
            !a.store.session(child_arch).await.unwrap().unwrap().archived,
            "messaging an archived child via send_message must unarchive it"
        );
        assert!(
            a.view()
                .agents(root)
                .await
                .iter()
                .any(|k| k.id == child_arch),
            "unarchived child returns to list_agents"
        );

        // Re-archive, then send owner input (`Agents::input`) -> automatically unarchives it too!
        a.archive_session(child_arch, true).await.unwrap();
        assert!(a.store.session(child_arch).await.unwrap().unwrap().archived);
        let _ = a
            .input(
                child_arch,
                None,
                "follow-up from owner".into(),
                Vec::new(),
                None,
                super::super::InputOrigin::Owner,
                crate::Delivery::Steer,
                None,
            )
            .await;
        assert!(
            !a.store.session(child_arch).await.unwrap().unwrap().archived,
            "owner message to archived child must unarchive it"
        );
    }

    /// Bulk action via owner-only `archive_finished_subagents` RPC and agent
    /// runtime `ArchiveFinishedSubagentsTool` archives finished children
    /// (including recently finished ones) while preserving live/running/waiting
    /// children, and refuses guest RPC callers.
    #[test]
    fn bulk_archive_finished_subagents_rpc_and_tool_archive_finished_and_skip_live() {
        use crate::rpc_sessions::AgentSessionsApiServer as _;
        use kameo::actor::Spawn as _;
        use tools::Tool as _;

        crate::with_test_registry(async {
            let (_scratch, mut a) = super::super::tests::agents_with(true).await;
            let rt = a.rt.clone();
            let store = a.store.clone();
            // A live jobs actor of this test's own: the process-global name
            // otherwise points at an earlier test's (dead) one, and the bulk
            // archive refuses when jobs do not answer.
            let _reg = tools::registry::start(&rt).await.unwrap();
            let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
            store.set_desk(desk, Some("theuth")).await.unwrap();

            let done1 = SessionId::new();
            let done2 = SessionId::new();
            let done_gc = SessionId::new();
            let live_child = SessionId::new();
            let parent_of_live = SessionId::new();
            let live_gc = SessionId::new();
            for (id, parent, name) in [
                (done1, desk, "done-1"),
                (done2, desk, "done-2"),
                (done_gc, done2, "done-gc"),
                (live_child, desk, "live-1"),
                (parent_of_live, desk, "parent-of-live"),
                (live_gc, parent_of_live, "live-gc"),
            ] {
                store
                    .create_session(id, "m", Some(parent), Some(name), None)
                    .await
                    .unwrap();
            }
            let recent_ts = chrono::Utc::now().to_rfc3339();
            for id in [done1, done2, done_gc, live_child, parent_of_live] {
                store
                    .exec_for_test(&format!(
                        "UPDATE sessions SET finished_at = '{recent_ts}', last_stop = 'end_turn' WHERE id = '{id}'"
                    ))
                    .await;
            }
            a.running.insert(live_child);
            a.running.insert(live_gc);

            let agents = super::super::Agents::spawn(a);
            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(crate::AGENT_ACTOR);
            agents.register(crate::AGENT_ACTOR).unwrap();

            let server = rpc_core::Server::new(rt);
            // Guest caller is rejected.
            let (guest_peer, _guest_guard) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
            let mut guest_ext = jsonrpsee::Extensions::new();
            guest_ext.insert(guest_peer);
            let guest_err = server
                .archive_finished_subagents(&guest_ext, desk)
                .await
                .expect_err("guest must be refused on owner-only archive_finished_subagents RPC");
            assert!(
                guest_err.message().contains("owner only"),
                "unexpected guest error: {guest_err:?}"
            );

            // Owner RPC archives finished children + finished grandchild, skips live ones.
            let (owner_peer, _owner_guard) = rpc_core::RpcPeer::open();
            let mut owner_ext = jsonrpsee::Extensions::new();
            owner_ext.insert(owner_peer);
            let res = server
                .archive_finished_subagents(&owner_ext, desk)
                .await
                .unwrap();
            assert_eq!(res.count, 3);
            assert_eq!(res.skipped_live, 3);
            let archived_set: HashSet<SessionId> = res.archived.into_iter().collect();
            assert_eq!(archived_set, HashSet::from([done1, done2, done_gc]));
            for id in [done1, done2, done_gc] {
                assert!(store.session(id).await.unwrap().unwrap().archived);
            }
            for id in [desk, live_child, parent_of_live, live_gc] {
                assert!(!store.session(id).await.unwrap().unwrap().archived);
            }

            // Agent runtime tool archives newly finished children under the caller's session.
            let done3 = SessionId::new();
            store
                .create_session(done3, "m", Some(desk), Some("done-3"), None)
                .await
                .unwrap();
            store
                .exec_for_test(&format!(
                    "UPDATE sessions SET finished_at = '{recent_ts}', last_stop = 'end_turn' WHERE id = '{done3}'"
                ))
                .await;
            let tool = crate::peers::ArchiveFinishedSubagentsTool;
            let cx = tools::ToolCx {
                session: desk,
                call_id: "call-bulk-archive".into(),
                quiet: false,
                resources: tools::SessionResources::durable_arc(&std::env::temp_dir()),
                cancel: tokio_util::sync::CancellationToken::new(),
                promote_after: None,
            };
            let out = tool
                .call(
                    crate::peers::ArchiveFinishedSubagentsArgs { session: None },
                    cx,
                )
                .await
                .unwrap();
            assert!(!out.is_error, "tool output error: {}", out.content);
            assert!(out.content.contains("Archived 1 finished subagent"));
            assert!(store.session(done3).await.unwrap().unwrap().archived);
            assert!(!store.session(live_child).await.unwrap().unwrap().archived);
        });
    }
}
