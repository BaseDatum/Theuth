//! 01a25c7c-8688: Wake-aware Anthropic 1-hour prompt-cache keep-warm scheduler.
//!
//! Periodically scans locally owned, idle sessions on the 1-hour Anthropic tail
//! cache tier and sends [`crate::loop_::KeepWarmNow`] at 50 and 100 minutes
//! after the last real request started — ONLY when a wake is pending:
//! - continuation ledger (`Ledger::child_pending_activity`: live children,
//!   pending inputs, running non-PTY ops) or in-memory peer waits;
//! - durable `waits` (`child_result`, `peer_state`, `peer_reply`, `job`,
//!   `pty_wait`) and running `shell` rows in `jobs`;
//! - `ListReminders` with a reminder due within the next hour;
//! - `wakes` table or a blocked task waiting on a live blocker (via
//!   [`TaskWakeProbe`], registered by `crates/tasks`).

use std::sync::Arc;
use std::time::Duration;

use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use runtime::SessionId;
use tokio_util::sync::CancellationToken;

use super::{Agents, LiveActor};
use crate::loop_::{
    KEEP_WARM_TTL_SECS, KeepWarmNow, KeepWarmOutcome, effective_tail_cache_tier,
    keep_warm_ping_due, tail_cache_1h_eligible,
};

/// How often the background sweeper checks for due 1-hour keep-warm pings.
pub(crate) const KEEP_WARM_SWEEP_EVERY: Duration = Duration::from_secs(60);

/// 01a25c7c-8688: hook registered by `crates/tasks` so [`Agents`] can check
/// `wakes` and tasks waiting on a live blocker without a crate dependency cycle.
#[async_trait::async_trait]
pub trait TaskWakeProbe: Send + Sync {
    /// `true` when `session` (or its `desk` agent) has a pending wake row in
    /// `wakes` or a blocked task waiting on a live blocker task.
    async fn has_pending_wake(&self, session: SessionId, desk: Option<&str>) -> bool;
}

/// `tell`: register the `tasks` crate's [`TaskWakeProbe`] on [`Agents`].
pub struct RegisterTaskWakeProbe(pub Arc<dyn TaskWakeProbe>);

impl Message<RegisterTaskWakeProbe> for Agents {
    type Reply = ();

    async fn handle(
        &mut self,
        RegisterTaskWakeProbe(probe): RegisterTaskWakeProbe,
        _: &mut Context<Self, Self::Reply>,
    ) {
        self.task_wake_probe = Some(probe);
    }
}

/// `ask` → `Vec<(SessionId, KeepWarmOutcome)>`: run one keep-warm sweep now,
/// dispatching [`KeepWarmNow`] to every eligible idle 1h Anthropic session that
/// has a pending wake and has reached its 50- or 100-minute ping window.
pub struct KeepWarmSweep;

impl Agents {
    /// Whether `session` (optionally serving `desk`) currently has any pending
    /// wake that justifies keeping its 1-hour Anthropic cache warm.
    pub(crate) async fn has_pending_wake(
        &self,
        session: SessionId,
        desk: Option<&str>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        // 1. Continuation ledger: live child turns, queued inputs, running non-PTY ops.
        if self.ledger.child_pending_activity(session).is_some() {
            return true;
        }
        // 2. In-memory live peer reply waits (`send_message{await_reply}`).
        if self.waits.values().any(|w| w.session == session) {
            return true;
        }
        // 3. Durable `waits` table + running `shell` rows in `jobs`.
        if self
            .store
            .has_pending_durable_wake(session, now)
            .await
            .unwrap_or(false)
        {
            return true;
        }
        // 4. `ListReminders`: any pending reminder due within the next hour.
        if let Ok(Some(jobs)) = ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
            && let Ok(reminders) = jobs.ask(tools::reminder::ListReminders(session)).await
        {
            let horizon = now.timestamp().saturating_add(KEEP_WARM_TTL_SECS);
            if reminders.iter().any(|r| r.fires_at <= horizon) {
                return true;
            }
        }
        // 5. `wakes` table + tasks waiting on a live blocker (registered by `tasks`).
        if let Some(probe) = self.task_wake_probe.as_ref()
            && probe.has_pending_wake(session, desk).await
        {
            return true;
        }
        false
    }
}

impl Message<KeepWarmSweep> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<(SessionId, KeepWarmOutcome)>>;

    async fn handle(
        &mut self,
        _: KeepWarmSweep,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        if self.rt.is_paused_all() {
            tx.send(Vec::new());
            return reply;
        }
        let cfg = self.endless.config();
        let now = self.clock.now_utc();
        let candidates = match self.store.keep_warm_candidates().await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("keep_warm_candidates: {e:#}");
                tx.send(Vec::new());
                return reply;
            }
        };

        let mut targets: Vec<(SessionId, ActorRef<crate::loop_::Session>)> = Vec::new();
        for (sid, model_id, desk, parent, kind, tail_state) in candidates {
            if self.busy(sid) {
                continue;
            }
            let depth = if parent.is_none() {
                0
            } else {
                self.store.depth(sid).await.unwrap_or(1)
            };
            let eligible = tail_cache_1h_eligible(depth, kind);
            let tier = effective_tail_cache_tier(cfg.tail_cache_ttl, eligible, tail_state.promoted);
            if !keep_warm_ping_due(tier, tail_state, now) {
                continue;
            }
            let Ok(resolved) = self.catalog.resolve(&model_id, &*self.configured) else {
                continue;
            };
            if !crate::backend::keep_warm_enabled_for_model(
                cfg.keep_warm_pings,
                &resolved,
                &self.auth,
            ) {
                continue;
            }
            if !self.has_pending_wake(sid, desk.as_deref(), now).await {
                continue;
            }
            match self.actor(sid).await {
                Ok(LiveActor::Native(actor)) => targets.push((sid, actor)),
                #[cfg(not(target_os = "ios"))]
                Ok(LiveActor::Acp(_)) => {}
                Err(e) => {
                    tracing::debug!(session = %sid, "keep_warm: actor unavailable: {e}");
                }
            }
        }

        if targets.is_empty() {
            tx.send(Vec::new());
            return reply;
        }

        // Dispatch pings off the `Agents` mailbox so network I/O never stalls supervision.
        tokio::spawn(async move {
            let mut outcomes = Vec::with_capacity(targets.len());
            for (sid, actor) in targets {
                let outcome = match actor.ask(KeepWarmNow { force_due: false }).await {
                    Ok(o) => o,
                    Err(e) => KeepWarmOutcome::Failed(e.to_string()),
                };
                outcomes.push((sid, outcome));
            }
            tx.send(outcomes);
        });
        reply
    }
}

/// Spawn the periodic background keep-warm sweeper (stopped cleanly on `shutdown`).
pub(crate) fn spawn_keep_warm_sweeper(
    agents: ActorRef<Agents>,
    shutdown: CancellationToken,
    every: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(every) => {}
            }
            if agents.ask(KeepWarmSweep).await.is_err() {
                return;
            }
        }
    })
}
