//! Engine-wide master kill switch (`pause_all`) coordination inside [`Agents`].
//!
//! ## Contract (round 5): pause holds AUTOMATION, not owner-driven trees
//! - **Fresh ON (`false -> true`)**: persists paused state (local `<data_dir>/pause_all.json`
//!   and replicated `mesh_meta["pause_all"]`), clears any pre-existing owner-driven tree
//!   marks (deleting `pause_all_owner_trees.json`), flips the runtime gate immediately,
//!   cancels every currently running turn (root chats + agent desks, including pre-existing
//!   owner trees), stops every subagent (native and local external ACP harness) with
//!   descendants, drops queued spawns, SIGSTOPs agent-started jobs/PTYs and holds reminders
//!   via [`tools::PauseAllJobs`], and broadcasts [`AgentEvent::PauseAllChanged`] engine-wide.
//! - **Idempotent ON (`true -> true`)**: preserves any owner-driven trees started while
//!   paused — never cancels their running turns, subagents, waits, or jobs.
//! - **While paused**:
//!   - **RUNS**: any session tree driven by structured owner-origin ingress (`InputOrigin::Owner`
//!     from owner UI/RPC/voice) and all descendants spawned from it (native and ACP), including
//!     within-tree child results/peer messages, job/cell results, owner actions (`Regenerate`,
//!     `EditTurn`, `Compact`, `RestartTurn`, `CompactNow`, `HarvestNow`, `ResumeChild`,
//!     `EndlessFold`), jobs/PTYs started by owner-tree sessions, and side calls waited on by
//!     the owner's turn (approval Explain, `knowledge_peek`/`Escalate`, compaction/auto-compaction,
//!     vision fallback, endless fold). Owner-driven tree membership persists across paused
//!     restarts in `<data_dir>/pause_all_owner_trees.json` so interrupted owner-tree turns
//!     resume on a paused boot instead of being cancelled.
//!   - **HELD / REFUSED**: all automation and cross-tree agent traffic outside an owner-driven
//!     tree — desk/task-board wakes (even into a desk the owner typed into directly), cross-tree
//!     peer messages/tells (including held tree -> owner tree), reminders (always held),
//!     schedules/loops (manual "Run now" gated behind `schedule.pause_all_allow_manual_fire`,
//!     default `false`), webhook routines, autoresearch, Deck runtimes, meeting assistants,
//!     jobs/PTYs of held trees (SIGSTOP), and background side calls (auto-title, advisor,
//!     limit pollers, dreaming, codemap, cell nudge).
//! - **OFF (`true -> false`)**: clears owner-driven tree marks (deleting
//!   `pause_all_owner_trees.json`), flips the gate off, replicates, SIGCONTs the exact
//!   stopped process groups and re-arms held reminders via [`tools::PauseAllJobs`], closes
//!   skipped non-owner paused-boot open turns without touching owner-tree turns, resumes
//!   deferred trees un-paused during global pause (honouring `durability.resume`), delivers
//!   any legacy queued owner inputs (`pause_all_queued.json`), replays held wakes (coalescing
//!   only identical items by kind + session + id + text + files, while keeping items for
//!   still-per-agent-paused desks durable in `pause_all_held.json` until `ResumeTree`), and
//!   broadcasts [`AgentEvent::PauseAllChanged`].
//!
//! ## Crash-window delivery semantics
//! Every persisted file (`pause_all_queued.json`, `pause_all_held.json`,
//! `pause_all_resume_trees.json`) follows deliver-then-remove-then-persist
//! (atomic temp-file write + `sync_all` + `rename` + parent-dir `fsync`):
//! - Held `Peer` exchanges are deduped via `enqueued` and `readmit_exchange`.
//! - Deferred tree open-turn resumes (`pause_all_resume_trees.json`) are
//!   excluded from normal boot `resume_scan`/`respawn_acp_children` so an
//!   unpaused boot resumes them once rather than twice, and honour `durability.resume`.
//! - Legacy owner native/ACP queued inputs, held `Routed` wakes, and held `Quiet`
//!   deliveries are **at-least-once** across a crash inside the narrow window
//!   between sending the `tell` and persisting the item's removal from disk
//!   (on an unpaused reboot after such a crash, `resume_scan`/`respawn_acp_children`
//!   may resume an already-opened turn while the leftover file still carries the
//!   un-persisted entry).

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[cfg(test)]
use genai::chat::ChatMessage;
use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use runtime::{InputId, PauseAll, SessionId};
use serde::{Deserialize, Serialize};
use tools::{JOBS_ACTOR, Jobs, PauseAllJobs};

use super::{Agents, Held, LiveActor};
use crate::communication::PeerAddress;
use crate::continuation::InputOrigin;
#[cfg(test)]
use crate::loop_::RecordPausedUser;
use crate::loop_::{PeerInput, StartPausedTurn};
use crate::{AgentEvent, ChannelOrigin, Delivery, PauseAllGet, PauseAllSet, PeerRecord};

const PAUSE_ALL_QUEUED_FILE: &str = "pause_all_queued.json";
const PAUSE_ALL_HELD_FILE: &str = "pause_all_held.json";
const PAUSE_ALL_RESUME_TREES_FILE: &str = "pause_all_resume_trees.json";

/// Load desk trees that were un-paused (`ResumeTree`) while `pause_all` was ON.
pub(super) fn load_resume_trees(data_dir: &Path) -> Vec<SessionId> {
    let path = data_dir.join(PAUSE_ALL_RESUME_TREES_FILE);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    match serde_json::from_str::<Vec<SessionId>>(&raw) {
        Ok(list) => list,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                "pause_all: ignoring corrupt resume-trees file: {e}"
            );
            Vec::new()
        }
    }
}

/// Persisted representation of held automatic / peer wakes across a paused restart.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum PersistedHeld {
    Routed {
        session: SessionId,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        scope: Option<uuid::Uuid>,
        defer: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<crate::InputOrigin>,
    },
    Quiet {
        session: SessionId,
        text: String,
        files: Vec<PathBuf>,
        from: String,
        raw_text: String,
    },
    Peer {
        session: SessionId,
        record: Box<PeerRecord>,
        request_scope: Option<uuid::Uuid>,
        isolated: bool,
        reply_expected: bool,
    },
    /// A durably parked child result whose delivery to `session` (`target`) was
    /// deferred while `pause_all` was active; the `peer_exchanges` row remains
    /// `parked = 1` until global resume (and per-agent un-pause) calls
    /// `deliver_parked_to(child, session)` once.
    ParkedChild {
        session: SessionId,
        child: SessionId,
    },
}

/// F3: structured coalesce key for held wakes so `Routed` and `Quiet` items never collapse
/// into each other, and `Routed` items carrying distinct `id` or `files` never lose their
/// attachments or `InputId` delivery outcome.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum HeldCoalesceKey {
    Routed {
        session: SessionId,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
    },
    Quiet {
        session: SessionId,
        text: String,
        files: Vec<PathBuf>,
        from: String,
    },
}

impl PersistedHeld {
    fn session(&self) -> SessionId {
        match self {
            Self::Routed { session, .. }
            | Self::Quiet { session, .. }
            | Self::Peer { session, .. }
            | Self::ParkedChild { session, .. } => *session,
        }
    }

    fn from_live(session: SessionId, item: &Held) -> Self {
        match item {
            Held::Routed {
                id,
                text,
                files,
                channel,
                scope,
                defer,
                origin,
                ..
            } => Self::Routed {
                session,
                id: *id,
                text: text.clone(),
                files: files.clone(),
                channel: channel.clone(),
                scope: *scope,
                defer: *defer,
                origin: *origin,
            },
            Held::Quiet {
                text,
                files,
                from,
                raw_text,
            } => Self::Quiet {
                session,
                text: text.clone(),
                files: files.clone(),
                from: from.clone(),
                raw_text: raw_text.clone(),
            },
            Held::Peer(p) => Self::Peer {
                session,
                record: Box::new(p.record.clone()),
                request_scope: p.request_scope,
                isolated: p.isolated,
                reply_expected: p.reply_expected,
            },
        }
    }
}

/// Load held wakes persisted while `pause_all` was active.
pub(super) fn load_held(data_dir: &Path) -> Vec<PersistedHeld> {
    let path = data_dir.join(PAUSE_ALL_HELD_FILE);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    match serde_json::from_str::<Vec<PersistedHeld>>(&raw) {
        Ok(list) => list,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                "pause_all: ignoring corrupt held wakes file: {e}"
            );
            Vec::new()
        }
    }
}

/// One owner message recorded while `pause_all` is active.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct PauseAllOwnerInput {
    pub(super) id: Option<InputId>,
    pub(super) text: String,
    pub(super) files: Vec<PathBuf>,
    pub(super) channel: Option<ChannelOrigin>,
    pub(super) already_persisted: bool,
}

/// Load queued owner inputs persisted while `pause_all` was active.
pub(super) fn load_queued(data_dir: &Path) -> HashMap<SessionId, Vec<PauseAllOwnerInput>> {
    let path = data_dir.join(PAUSE_ALL_QUEUED_FILE);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    match serde_json::from_str::<HashMap<SessionId, Vec<PauseAllOwnerInput>>>(&raw) {
        Ok(map) => map,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                "pause_all: ignoring corrupt queued inputs file: {e}"
            );
            HashMap::new()
        }
    }
}

fn fsync_parent(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(super) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension(format!("json.tmp.{}", uuid::Uuid::new_v4()));
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(json.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    fsync_parent(path)?;
    Ok(())
}

impl Message<PauseAllGet> for Agents {
    type Reply = PauseAll;

    async fn handle(&mut self, _: PauseAllGet, _: &mut Context<Self, Self::Reply>) -> PauseAll {
        self.rt.pause_all_state()
    }
}

impl Message<PauseAllSet> for Agents {
    type Reply = Result<PauseAll, String>;

    async fn handle(
        &mut self,
        m: PauseAllSet,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<PauseAll, String> {
        let current = self.rt.pause_all_state();
        let target = if m.paused {
            if current.paused && self.pause_all_applied.paused {
                return Ok(current);
            }
            if current.paused {
                current
            } else {
                PauseAll::active(runtime::pause_all::now_ms(), mesh::self_name())
            }
        } else {
            if !current.paused && !self.pause_all_applied.paused {
                return Ok(PauseAll::inactive());
            }
            PauseAll::inactive()
        };
        self.apply_pause_all(target, true).await
    }
}

impl Agents {
    /// Apply a `pause_all` change replicated from another engine in the mesh.
    pub(super) async fn on_mesh_pause_all(&mut self) {
        let state = self.rt.pause_all_state();
        if state != self.pause_all_applied
            && let Err(e) = self.apply_pause_all(state, false).await
        {
            tracing::warn!("pause_all: failed to apply replicated state: {e}");
        }
    }

    /// Core idempotent state transition for `pause_all` (local RPC or replicated).
    pub(crate) async fn apply_pause_all(
        &mut self,
        state: PauseAll,
        replicate: bool,
    ) -> Result<PauseAll, String> {
        let state = state.normalized();
        let gate_before = self.rt.pause_all_state();
        let applied_was_paused = self.pause_all_applied.paused;
        let owner_sessions_before = self.rt.pause_all_gate().owner_driven_sessions();
        // A fresh pause-ON (`false -> true`) stops everything running at that moment,
        // including pre-existing owner trees. An idempotent `pause_all_set(true)` while
        // ALREADY paused (`true -> true`) must NEVER cancel owner trees started during
        // the pause.
        let fresh_engage = state.paused && !gate_before.paused && !applied_was_paused;
        let should_engage = state.paused && !applied_was_paused;
        let should_release = !state.paused && (applied_was_paused || gate_before.paused);
        let metadata_changed = state != self.pause_all_applied || state != gate_before;

        self.rt
            .pause_all_gate()
            .set(state.clone())
            .map_err(|e| format!("pause_all persist: {e}"))?;
        self.pause_all_applied = state.clone();

        // Engage or release locally FIRST so the kill switch takes effect at once on
        // this engine without waiting on mesh replication or network flushes.
        if should_engage {
            self.pause_all_engage(fresh_engage).await;
            self.rt
                .publish(AgentEvent::pause_all_changed(state.clone()))
                .await;
        } else if should_release {
            self.pause_all_release(&owner_sessions_before).await;
            self.rt
                .publish(AgentEvent::pause_all_changed(state.clone()))
                .await;
        } else if metadata_changed {
            self.rt
                .publish(AgentEvent::pause_all_changed(state.clone()))
                .await;
        }

        #[cfg(not(target_os = "ios"))]
        if replicate && let Ok(Some(m)) = ActorRef::<mesh::Mesh>::lookup(mesh::MESH_ACTOR) {
            let state_rep = state.clone();
            tokio::spawn(async move {
                if let Err(e) = m.ask(mesh::SetPauseAll(state_rep)).await {
                    tracing::warn!("pause_all: mesh replicate failed (applied locally): {e}");
                }
            });
        }
        #[cfg(target_os = "ios")]
        let _ = replicate;

        Ok(state)
    }

    /// Execute the ON side effects on this engine:
    /// - When `clear_owner_trees` is `true` (fresh `false -> true` transition), clears
    ///   all owner-driven marks first so pre-existing owner trees stop along with
    ///   everything else.
    /// - When `clear_owner_trees` is `false` (idempotent ON while already paused),
    ///   owner-driven trees started during the pause are preserved across every step.
    /// - Drop queued child spawns (non-owner)
    /// - Cancel every running turn (non-owner root chats + desks)
    /// - Stop every subagent (native and local external ACP harness) with descendants (non-owner)
    /// - Cancel observed children whose harness supports cancel (non-owner)
    /// - Expire active waits and clear bound request turns (non-owner)
    /// - SIGSTOP agent-started jobs/PTYs (skipping owner-driven sessions) and hold reminders via `Jobs`
    async fn pause_all_engage(&mut self, clear_owner_trees: bool) {
        if clear_owner_trees {
            // Fresh pause-ON: stop everything currently running (including pre-existing
            // owner trees); only NEW owner-origin inputs after pause-on mark a tree.
            self.rt.pause_all_gate().clear_owner_driven();
        }

        // 1. Drop every non-owner queued child spawn before it can start.
        let queued_ids: Vec<SessionId> = self
            .queued
            .keys()
            .copied()
            .filter(|&id| !self.rt.is_owner_driven(id))
            .collect();
        for id in queued_ids {
            self.ledger.bump(id);
            self.drop_queued(id).await;
        }

        // 1b. Kill switch wins over usage-limit parked turns: abort scheduled
        // timers and close parked turns as cancelled so they never resume.
        let parked_ids: Vec<SessionId> = self
            .usage_parks
            .keys()
            .copied()
            .filter(|&id| !self.rt.is_owner_driven(id))
            .collect();
        for id in parked_ids {
            self.cancel_parked_usage_turn(id).await;
        }
        // Also close any persisted usage-limit parked turns without an active in-memory timer.
        for (session, _, _) in self.open_here().await {
            if !self.rt.is_owner_driven(session) {
                self.cancel_parked_usage_turn(session).await;
            }
        }

        // 2. Collect all non-owner live sessions (roots, desks, native + ACP subagents).
        let live: Vec<(SessionId, bool, LiveActor)> = self
            .sessions
            .iter()
            .filter(|&(&id, _)| !self.rt.is_owner_driven(id))
            .map(|(&id, entry)| {
                let is_subagent = entry.parent.is_some() || self.remote_parent.contains_key(&id);
                (id, is_subagent, entry.actor.clone())
            })
            .collect();

        let mut all_ids: Vec<SessionId> = Vec::with_capacity(live.len());
        let mut subagent_ids: Vec<SessionId> = Vec::new();

        for (id, is_subagent, actor) in live {
            all_ids.push(id);
            self.ledger.bump(id);
            if is_subagent {
                subagent_ids.push(id);
                let active = self.running.contains(&id)
                    || self.child_turns.contains_key(&id)
                    || actor.is_running().await;
                if active {
                    self.stopped_by_parent.insert(id);
                }
                #[cfg(not(target_os = "ios"))]
                if let LiveActor::Acp(a) = &actor {
                    let remote = a.ask(crate::acp_child::IsRemote).await.unwrap_or(false);
                    if !remote {
                        let _ = a.tell(crate::acp_child::ClearQueue).await;
                        let _ = a.tell(crate::acp_child::Shutdown).await;
                        continue;
                    }
                }
                actor.tell_cancel_drain(None).await;
            } else {
                // Root chat or agent desk: interrupt any running turn immediately
                // (same cancel path as the `cancel` RPC) and drain queued steers.
                actor.tell_cancel_drain(None).await;
            }
        }

        // 3. Cancel observed (watch-only) children whose harness supports cancel.
        let mut observed_to_cancel = Vec::new();
        for &id in &all_ids {
            if let Ok(tree) = self.store_for(id).descendants(id).await {
                for (_, row) in tree {
                    if row.observed.as_ref().is_some_and(|o| o.can_cancel)
                        && self.live(row.id).is_none()
                        && !self.rt.is_owner_driven(row.id)
                    {
                        observed_to_cancel.push(row);
                    }
                }
            }
        }
        let mut seen_obs = HashSet::new();
        for row in observed_to_cancel {
            if seen_obs.insert(row.id) {
                self.cancel_observed(row).await;
            }
        }

        // 4. Expire waits & clear child waits / bound turns for stopped sessions only.
        if !all_ids.is_empty() {
            let all_set: HashSet<SessionId> = all_ids.iter().copied().collect();
            let expired = self.expire_waits("cancelled", |w| all_set.contains(&w.session));
            self.bound.retain(|(s, _), _| !all_set.contains(s));
            self.emit_activity_changed_many(expired).await;
        }
        if !subagent_ids.is_empty() {
            super::child_waits::child_gone(self, &subagent_ids, "was stopped (pause_all)", &[])
                .await;
            self.clear_peer_waits_for(&subagent_ids).await;
        }

        // 5. SIGSTOP agent-started background jobs/PTYs (never owner terminals or owner-tree
        // sessions) and hold reminders.
        if let Ok(Some(jobs)) = ActorRef::<Jobs>::lookup(JOBS_ACTOR)
            && let Err(e) = jobs.ask(PauseAllJobs { paused: true }).await
        {
            tracing::warn!("pause_all: Jobs PauseAllJobs(true): {e}");
        }
    }

    /// Execute the OFF side effects on this engine:
    /// - SIGCONT the exact stopped process groups and re-arm held reminders
    /// - Close skipped non-owner paused-boot open turns (preserving `owner_sessions_before`)
    /// - Deliver deferred tree resumes, legacy queued owner inputs, and held automatic/peer wakes
    async fn pause_all_release(&mut self, owner_sessions_before: &HashSet<SessionId>) {
        // 1. SIGCONT stopped agent jobs/PTYs and re-arm held reminders (due ones fire once).
        if let Ok(Some(jobs)) = ActorRef::<Jobs>::lookup(JOBS_ACTOR)
            && let Err(e) = jobs.ask(PauseAllJobs { paused: false }).await
        {
            tracing::warn!("pause_all: Jobs PauseAllJobs(false): {e}");
        }

        // 1b. If this engine booted while paused, close the non-owner open turns skipped at boot
        // (native and ACP) without replaying/re-prompting them, and deliver spared child results once.
        if std::mem::take(&mut self.pause_all_boot_pending) {
            self.pause_all_cleanup_paused_boot(owner_sessions_before)
                .await;
        }

        // 2 & 3. Deliver deferred tree resumes, legacy queued owner inputs, and held
        // automatic/peer wakes first, removing each item from disk only AFTER delivery.
        self.deliver_pause_all_leftovers().await;
    }

    /// Whether leftover `pause_all_queued.json`, `pause_all_held.json`, or
    /// `pause_all_resume_trees.json` files exist on disk.
    pub(super) fn pause_all_leftover_files_exist(&self) -> bool {
        self.rt.data_dir.join(PAUSE_ALL_QUEUED_FILE).exists()
            || self.rt.data_dir.join(PAUSE_ALL_HELD_FILE).exists()
            || self.rt.data_dir.join(PAUSE_ALL_RESUME_TREES_FILE).exists()
    }

    /// Record a tree un-paused (`ResumeTree` or late `TreeStopped`) during global
    /// `pause_all` so its suspended open turns resume once on global release.
    pub(super) fn record_pause_all_resume_tree(&mut self, desk: SessionId) {
        if !self.pause_all_resume_trees.contains(&desk) {
            self.pause_all_resume_trees.push(desk);
            self.persist_pause_all_resume_trees();
        }
    }

    /// Remove `desk` from the deferred global-release resume list (e.g., if re-paused
    /// or released/deleted before global release).
    pub(super) fn remove_pause_all_resume_tree(&mut self, desk: SessionId) {
        let before = self.pause_all_resume_trees.len();
        self.pause_all_resume_trees.retain(|&d| d != desk);
        if self.pause_all_resume_trees.len() != before {
            self.persist_pause_all_resume_trees();
        }
    }

    /// Whether `session` belongs to a desk tree queued in `pause_all_resume_trees`.
    pub(super) async fn is_in_pause_all_resume_trees(&self, session: SessionId) -> bool {
        if self.pause_all_resume_trees.is_empty() {
            return false;
        }
        if self.pause_all_resume_trees.contains(&session) {
            return true;
        }
        self.store
            .root_of(session)
            .await
            .ok()
            .is_some_and(|root| self.pause_all_resume_trees.contains(&root))
    }

    fn persist_pause_all_resume_trees(&self) {
        let path = self.rt.data_dir.join(PAUSE_ALL_RESUME_TREES_FILE);
        if self.pause_all_resume_trees.is_empty() {
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    let _ = fsync_parent(&path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        "pause_all: remove resume-trees file: {e}"
                    );
                }
            }
            return;
        }
        if let Err(e) = write_json_atomic(&path, &self.pause_all_resume_trees) {
            tracing::warn!(
                path = %path.display(),
                "pause_all: persist resume-trees: {e}"
            );
        }
    }

    /// Deliver deferred tree open-turn resumes, queued owner inputs, and held
    /// automatic/peer wakes, persisting removals only AFTER each item is delivered so a
    /// crash mid-release never drops undelivered work.
    ///
    /// Delivery is at-least-once for owner native/ACP inputs, `Routed` wakes, and `Quiet`
    /// notices if the process crashes in the window between `tell` and persisting the
    /// removal; `Peer` exchanges dedup via `enqueued` + `readmit_exchange`, and deferred
    /// tree resumes are excluded from normal boot `resume_scan`/`respawn_acp_children`.
    ///
    /// Called both by [`Self::pause_all_release`] and on an unpaused boot with leftover files.
    pub(super) async fn deliver_pause_all_leftovers(&mut self) {
        #[cfg(test)]
        if self.pause_all_abort_before_deliver {
            return;
        }
        self.deliver_pause_all_resume_trees().await;
        self.deliver_pause_all_queued().await;
        #[cfg(test)]
        if self.pause_all_abort_after_first_queued {
            return;
        }
        self.deliver_pause_all_held().await;
    }

    async fn deliver_pause_all_resume_trees(&mut self) {
        let mode = self.cfg.durability.resume;
        while let Some(&desk) = self.pause_all_resume_trees.first() {
            if self.rt.is_paused_all() {
                return;
            }
            if !self.paused.contains_key(&desk) {
                match mode {
                    crate::durability::ResumeMode::Auto => {
                        let tree = self.tree_of(desk).await;
                        let mut unpaused = Vec::with_capacity(tree.len());
                        for session in tree {
                            if self.paused_root(session).await.is_none() {
                                unpaused.push(session);
                            }
                        }
                        let resumed = self.resume_open_turns(&unpaused).await;
                        if !resumed.is_empty() {
                            tracing::info!(
                                %desk,
                                turns = ?resumed,
                                "pause_all: resumed suspended open turns for tree un-paused during global pause"
                            );
                        }
                    }
                    crate::durability::ResumeMode::Ask => {
                        // F5: leave open turns open in the store so Attention surfaces them
                        // for explicit owner `ResumeTurn`, matching `resume_scan`.
                        tracing::info!(
                            %desk,
                            "pause_all: durability.resume = Ask; leaving deferred tree open turns surfaced for manual resume"
                        );
                    }
                    crate::durability::ResumeMode::Off => {
                        // F5: honour `durability.resume: off` by skipping auto-resume.
                        tracing::info!(
                            %desk,
                            "pause_all: durability.resume = Off; skipping deferred tree open-turn resume"
                        );
                    }
                }
            }
            self.pause_all_resume_trees.remove(0);
            self.persist_pause_all_resume_trees();
        }
        if self.pause_all_resume_trees.is_empty()
            && self.rt.data_dir.join(PAUSE_ALL_RESUME_TREES_FILE).exists()
        {
            self.persist_pause_all_resume_trees();
        }
    }

    async fn deliver_pause_all_queued(&mut self) {
        let sids: Vec<SessionId> = self.pause_all_queued.keys().copied().collect();
        for sid in sids {
            let Some(entries) = self.pause_all_queued.get(&sid).cloned() else {
                continue;
            };
            if !entries.is_empty() {
                let combined_text = entries
                    .iter()
                    .map(|e| e.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let last_id = entries.iter().rev().find_map(|e| e.id);
                let last_channel = entries.iter().rev().find_map(|e| e.channel.clone());
                let all_persisted = entries.iter().all(|e| e.already_persisted);
                let files: Vec<PathBuf> = entries.into_iter().flat_map(|e| e.files).collect();

                if all_persisted {
                    match self.session(Some(sid), None, None, (None, None)).await {
                        Ok((_, LiveActor::Native(native))) => {
                            let ticket = self.ledger.admit(sid, InputOrigin::External, last_id);
                            if let Err(e) = native
                                .tell(StartPausedTurn {
                                    id: last_id,
                                    text: combined_text,
                                    channel: last_channel,
                                    ticket: Some(ticket),
                                })
                                .await
                            {
                                self.ledger.release(sid, ticket);
                                tracing::warn!(session = %sid, "pause_all: resume queued turn: {e}");
                            }
                        }
                        #[cfg(not(target_os = "ios"))]
                        Ok((_, _other)) => {
                            let ticket = self.ledger.admit(sid, InputOrigin::External, last_id);
                            let _ = self
                                .route(
                                    sid,
                                    last_id,
                                    combined_text,
                                    files,
                                    last_channel,
                                    ticket,
                                    None,
                                    false,
                                    false,
                                    Some(crate::InputOrigin::User),
                                )
                                .await;
                        }
                        Err(e) => {
                            tracing::warn!(session = %sid, "pause_all: load session for queued owner input: {e:#}");
                        }
                    }
                } else {
                    let _ = self
                        .input(
                            sid,
                            last_id,
                            combined_text,
                            files,
                            last_channel,
                            InputOrigin::External,
                            Delivery::Steer,
                            Some(crate::InputOrigin::User),
                        )
                        .await;
                }
            }
            // Deliver first, then remove this session's delivered entries and rewrite/delete the file.
            self.pause_all_queued.remove(&sid);
            self.persist_pause_all_queued();
            #[cfg(test)]
            if self.pause_all_abort_after_first_queued {
                return;
            }
        }
        // Clean up any empty leftover file.
        if self.pause_all_queued.is_empty() && self.rt.data_dir.join(PAUSE_ALL_QUEUED_FILE).exists()
        {
            self.persist_pause_all_queued();
        }
    }

    /// Deliver one persisted held item; returns `true` if delivered (or dropped as duplicate),
    /// or `false` if the target session is still individually per-agent-paused and the item
    /// must remain durably stored in `pause_all_held.json` until that agent resumes (F4).
    async fn deliver_persisted_held_item(
        &mut self,
        item: PersistedHeld,
        seen_keys: &mut HashSet<HeldCoalesceKey>,
        seen_peers: &mut HashSet<uuid::Uuid>,
    ) -> bool {
        match item {
            PersistedHeld::Routed {
                session,
                id,
                text,
                files,
                channel,
                scope,
                defer,
                origin,
            } => {
                // F4: keep Routed items for a still-per-agent-paused desk in the durable file
                // instead of moving them to an in-memory-only hold and deleting them from disk.
                if self.paused_root(session).await.is_some() {
                    return false;
                }
                let key = HeldCoalesceKey::Routed {
                    session,
                    id,
                    text: text.clone(),
                    files: files.clone(),
                };
                if seen_keys.insert(key) {
                    let ticket = self.ledger.admit(session, InputOrigin::Automatic, id);
                    let ok = match scope {
                        Some(sc) => self.network_input_queued(sc, ticket).await,
                        None => true,
                    };
                    if !ok {
                        self.ledger.release(session, ticket);
                    } else {
                        self.replay(
                            session,
                            vec![Held::Routed {
                                id,
                                text,
                                files,
                                channel,
                                ticket,
                                scope,
                                defer,
                                origin,
                            }],
                        )
                        .await;
                    }
                }
                true
            }
            PersistedHeld::Quiet {
                session,
                text,
                files,
                from,
                raw_text,
            } => {
                // F4: keep Quiet items for a still-per-agent-paused desk in the durable file
                // instead of moving them to an in-memory-only hold and deleting them from disk.
                if self.paused_root(session).await.is_some() {
                    return false;
                }
                let key = HeldCoalesceKey::Quiet {
                    session,
                    text: text.clone(),
                    files: files.clone(),
                    from: from.clone(),
                };
                if seen_keys.insert(key) {
                    self.replay(
                        session,
                        vec![Held::Quiet {
                            text,
                            files,
                            from,
                            raw_text,
                        }],
                    )
                    .await;
                }
                true
            }
            PersistedHeld::Peer {
                session,
                record,
                request_scope,
                isolated,
                reply_expected,
            } => {
                let receipt_id = record.receipt.id;
                if seen_peers.insert(receipt_id) && !self.enqueued.contains(&receipt_id) {
                    let sender = PeerAddress::local(&record.from);
                    let generation = match sender {
                        Some(from) => {
                            self.mirror(from).await;
                            self.mirror(session).await;
                            self.communication.0.write().route(from, session)
                        }
                        None => {
                            self.mirror(session).await;
                            let contact = self.network.is_contact(&record.from);
                            self.remote_generation(session, contact)
                        }
                    };
                    match generation {
                        Ok(generation) => {
                            match self
                                .store_for(session)
                                .readmit_exchange(receipt_id, generation.revision() as i64)
                                .await
                            {
                                Ok(true) => {
                                    let ticket =
                                        self.ledger.admit_chained(session, None, sender, 0);
                                    let ok = match request_scope {
                                        Some(sc) => self.network_input_queued(sc, ticket).await,
                                        None => true,
                                    };
                                    if !ok {
                                        self.ledger.release(session, ticket);
                                    } else {
                                        self.enqueued.insert(receipt_id);
                                        self.replay(
                                            session,
                                            vec![Held::Peer(Box::new(PeerInput {
                                                record: *record,
                                                generation,
                                                ticket,
                                                request_scope,
                                                isolated,
                                                reply_expected,
                                            }))],
                                        )
                                        .await;
                                    }
                                }
                                Ok(false) => {}
                                Err(e) => {
                                    tracing::warn!(
                                        session = %session,
                                        %receipt_id,
                                        "pause_all: readmit held peer exchange failed: {e:#}"
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                session = %session,
                                %receipt_id,
                                "pause_all: held peer message route unavailable on resume: {e}"
                            );
                        }
                    }
                }
                true
            }
            PersistedHeld::ParkedChild { session, child } => {
                // F4: if the target desk is still individually per-agent-paused,
                // keep the parked row and durable entry until `ResumeTree`.
                if self.paused_root(session).await.is_some() || self.rt.is_paused_all() {
                    return false;
                }
                self.deliver_parked_to(child, session).await;
                !self.rt.is_paused_all()
            }
        }
    }

    /// F4: when a per-agent-paused desk resumes (`ResumeTree`), deliver any `Routed`/`Quiet`
    /// items that were kept durably in `pause_all_held.json` while that desk was still paused.
    pub(super) async fn deliver_pause_all_held_for_tree(&mut self, tree: &[SessionId]) -> u32 {
        if self.pause_all_held_persisted.is_empty() || tree.is_empty() {
            return 0;
        }
        let tree_set: HashSet<SessionId> = tree.iter().copied().collect();
        let mut seen_keys: HashSet<HeldCoalesceKey> = HashSet::new();
        let mut seen_peers: HashSet<uuid::Uuid> = HashSet::new();
        let mut delivered = 0u32;
        let mut idx = 0usize;
        while idx < self.pause_all_held_persisted.len() {
            if self.rt.is_paused_all() {
                return delivered;
            }
            let session = self.pause_all_held_persisted[idx].session();
            if !tree_set.contains(&session) {
                idx += 1;
                continue;
            }
            let item = self.pause_all_held_persisted[idx].clone();
            if self
                .deliver_persisted_held_item(item, &mut seen_keys, &mut seen_peers)
                .await
            {
                self.pause_all_held_persisted.remove(idx);
                self.persist_pause_all_held();
                delivered += 1;
            } else {
                idx += 1;
            }
        }
        delivered
    }

    async fn deliver_pause_all_held(&mut self) {
        let mut seen_keys: HashSet<HeldCoalesceKey> = HashSet::new();
        let mut seen_peers: HashSet<uuid::Uuid> = HashSet::new();

        let mut idx = 0usize;
        while idx < self.pause_all_held_persisted.len() {
            if self.rt.is_paused_all() {
                return;
            }
            let item = self.pause_all_held_persisted[idx].clone();
            if self
                .deliver_persisted_held_item(item, &mut seen_keys, &mut seen_peers)
                .await
            {
                // Deliver first, then remove this delivered item and rewrite/delete the file.
                self.pause_all_held_persisted.remove(idx);
                self.persist_pause_all_held();
            } else {
                // Target desk is still per-agent-paused: retain durably in `pause_all_held.json`.
                idx += 1;
            }
        }

        while !self.pause_all_held.is_empty() {
            if self.rt.is_paused_all() {
                return;
            }
            // Take from memory without touching disk yet; persist only AFTER delivery.
            let (sid, item) = self.pause_all_held.remove(0);
            // F4: if the target desk is still individually per-agent-paused, keep `Routed`
            // and `Quiet` items in `pause_all_held_persisted` (on disk) until `ResumeTree`
            // so a crash before `ResumeTree` never drops them.
            if matches!(item, Held::Routed { .. } | Held::Quiet { .. })
                && self.paused_root(sid).await.is_some()
            {
                let persisted = PersistedHeld::from_live(sid, &item);
                if let Held::Routed { ticket, .. } = item {
                    self.ledger.release(sid, ticket);
                    self.network_input_dropped(ticket).await;
                }
                self.pause_all_held_persisted.push(persisted);
                self.persist_pause_all_held();
                continue;
            }
            let should_deliver = match &item {
                Held::Routed {
                    id, text, files, ..
                } => seen_keys.insert(HeldCoalesceKey::Routed {
                    session: sid,
                    id: *id,
                    text: text.clone(),
                    files: files.clone(),
                }),
                Held::Quiet {
                    text, files, from, ..
                } => seen_keys.insert(HeldCoalesceKey::Quiet {
                    session: sid,
                    text: text.clone(),
                    files: files.clone(),
                    from: from.clone(),
                }),
                Held::Peer(p) => seen_peers.insert(p.record.receipt.id),
            };
            if should_deliver {
                self.replay(sid, vec![item]).await;
            } else {
                // Release the coalesced duplicate's ledger ticket and network scope work.
                match item {
                    Held::Routed { ticket, .. } => {
                        self.ledger.release(sid, ticket);
                        self.network_input_dropped(ticket).await;
                    }
                    Held::Peer(p) => {
                        self.ledger.release(sid, p.ticket);
                        self.network_input_dropped(p.ticket).await;
                    }
                    Held::Quiet { .. } => {}
                }
            }
            self.persist_pause_all_held();
        }

        // Clean up any empty leftover file.
        if self.pause_all_held_persisted.is_empty()
            && self.pause_all_held.is_empty()
            && self.rt.data_dir.join(PAUSE_ALL_HELD_FILE).exists()
        {
            self.persist_pause_all_held();
        }
    }

    /// Clean up leftovers from a paused boot on the first resume:
    /// - Close unpaused NON-owner open turns (both native and ACP) as `"cancelled"` without
    ///   replaying or re-prompting them so neither this resume nor a later unpaused restart
    ///   replays interrupted automation turns;
    /// - Skip owner-driven sessions (`owner_sessions_before`, which resumed on paused boot
    ///   or started while paused) so their active/open turns are never cancelled;
    /// - Deliver spared child results once.
    async fn pause_all_cleanup_paused_boot(&mut self, owner_sessions_before: &HashSet<SessionId>) {
        let open = self.open_here().await;
        for (session, turn, _) in &open {
            if owner_sessions_before.contains(session)
                || self.rt.is_owner_driven(*session)
                || self.paused_root(*session).await.is_some()
                || self.is_in_pause_all_resume_trees(*session).await
            {
                continue;
            }
            let store = self.store_for(*session);
            let is_acp = store
                .session(*session)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.agent.is_some());
            if is_acp {
                if let Err(e) = store.acp_turn_close(*session, "cancelled").await {
                    tracing::warn!(
                        session = %session,
                        %turn,
                        "pause_all: failed to close skipped boot ACP turn: {e:#}"
                    );
                }
                self.last_stop
                    .insert(*session, ("cancelled".into(), chrono::Utc::now()));
            } else if let Err(e) = store.finish_turn(*session, *turn, "cancelled").await {
                tracing::warn!(
                    session = %session,
                    %turn,
                    "pause_all: failed to close skipped boot turn: {e:#}"
                );
            }
        }

        let remaining_open = self.open_here().await;
        self.deliver_spared_results(&remaining_open).await;
    }

    /// Hold an automatic/peer wake while `pause_all` is ON and persist it to disk
    /// so a restart while paused never drops it.
    pub(super) fn hold_while_paused(&mut self, sid: SessionId, item: Held) {
        self.pause_all_held.push((sid, item));
        self.persist_pause_all_held();
    }

    /// Defer delivering durably parked child results for `child` to `target`
    /// while `pause_all` is ON, keeping the `peer_exchanges` row `parked = 1`
    /// and persisting the target so resume (including across restart) delivers once.
    pub(super) fn hold_parked_while_paused(&mut self, child: SessionId, target: SessionId) {
        if self.pause_all_held_persisted.iter().any(|h| {
            matches!(
                h,
                PersistedHeld::ParkedChild { session, child: c }
                    if *session == target && *c == child
            )
        }) {
            return;
        }
        self.pause_all_held_persisted
            .retain(|h| !matches!(h, PersistedHeld::ParkedChild { child: c, .. } if *c == child));
        self.pause_all_held_persisted
            .push(PersistedHeld::ParkedChild {
                session: target,
                child,
            });
        self.persist_pause_all_held();
    }

    fn persist_pause_all_held(&self) {
        let path = self.rt.data_dir.join(PAUSE_ALL_HELD_FILE);
        if self.pause_all_held_persisted.is_empty() && self.pause_all_held.is_empty() {
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    let _ = fsync_parent(&path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(path = %path.display(), "pause_all: remove held file: {e}");
                }
            }
            return;
        }
        let mut all =
            Vec::with_capacity(self.pause_all_held_persisted.len() + self.pause_all_held.len());
        all.extend(self.pause_all_held_persisted.iter().cloned());
        all.extend(
            self.pause_all_held
                .iter()
                .map(|(sid, item)| PersistedHeld::from_live(*sid, item)),
        );
        if let Err(e) = write_json_atomic(&path, &all) {
            tracing::warn!(path = %path.display(), "pause_all: persist held wakes: {e}");
        }
    }

    /// Legacy round-4 owner-input queueing helper (kept under `#[cfg(test)]` to verify
    /// restart/resume recovery of `pause_all_queued.json` queued under the old rule).
    #[cfg(test)]
    pub(super) async fn queue_owner_input_while_paused(
        &mut self,
        sid: SessionId,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        defer: bool,
    ) -> Result<(), String> {
        super::check_files(&files).await?;
        let store = self.store_for(sid);
        let row = match store.session(sid).await {
            Ok(Some(row)) => row,
            Ok(None) => {
                store
                    .create_session(sid, &self.default_model, None, None, None)
                    .await
                    .map_err(|e| format!("store: {e:#}"))?;
                store
                    .session(sid)
                    .await
                    .map_err(|e| format!("store: {e:#}"))?
                    .ok_or_else(|| format!("session {sid} disappeared after create"))?
            }
            Err(e) => return Err(format!("store: {e:#}")),
        };
        let is_acp = row.agent.is_some();
        let already_persisted = if is_acp {
            false
        } else {
            let msg = if files.is_empty() {
                ChatMessage::user(text.clone())
            } else {
                let mut parts = vec![genai::chat::ContentPart::from_text(text.clone())];
                for path in &files {
                    if let Ok(bytes) = tokio::fs::read(path).await {
                        let mime = mime_for_path(path);
                        let b64 = base64::Engine::encode(
                            &base64::engine::general_purpose::STANDARD,
                            &bytes,
                        );
                        parts.push(genai::chat::ContentPart::from_binary_base64(
                            mime,
                            b64,
                            path.file_name().map(|n| n.to_string_lossy().into_owned()),
                        ));
                    }
                }
                ChatMessage::user(genai::chat::MessageContent::from_parts(parts))
            };
            let seq = store
                .append(sid, &msg)
                .await
                .map_err(|e| format!("store: {e:#}"))?;
            if let Some(LiveActor::Native(actor)) = self.live(sid) {
                let _ = actor.tell(RecordPausedUser { seq, msg }).await;
            }
            true
        };
        let queued_id = id.unwrap_or_default();
        self.pause_all_queued
            .entry(sid)
            .or_default()
            .push(PauseAllOwnerInput {
                id: Some(queued_id),
                text: text.clone(),
                files: if already_persisted { Vec::new() } else { files },
                channel: channel.clone(),
                already_persisted,
            });
        self.persist_pause_all_queued();
        self.rt
            .publish(AgentEvent::InputQueued {
                session: sid,
                id: queued_id,
                text,
                defer,
                channel,
            })
            .await;
        Ok(())
    }

    fn persist_pause_all_queued(&self) {
        let path = self.rt.data_dir.join(PAUSE_ALL_QUEUED_FILE);
        if self.pause_all_queued.is_empty() {
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    let _ = fsync_parent(&path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(path = %path.display(), "pause_all: remove queued file: {e}");
                }
            }
            return;
        }
        if let Err(e) = write_json_atomic(&path, &self.pause_all_queued) {
            tracing::warn!(path = %path.display(), "pause_all: persist queued inputs: {e}");
        }
    }

    /// Pending owner messages queued while `pause_all` is active (for `list_queued`).
    pub(super) fn pause_all_queued_views(&self, session: SessionId) -> Vec<crate::QueuedInput> {
        self.pause_all_queued
            .get(&session)
            .map(|list| {
                list.iter()
                    .map(|e| crate::QueuedInput {
                        id: e.id.unwrap_or_default(),
                        text: e.text.clone(),
                        channel: e.channel.clone(),
                        files: e.files.clone(),
                        held: false,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
fn mime_for_path(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}
