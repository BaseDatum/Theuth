//! Design doc 109 §4: `ResumeTurn`, `resume_scan` and `OpenTurn`. The scan
//! (§4.6 step 10) runs after the reaper and the wait rebuild; `auto` hands
//! every open turn to its actor, most recently active first, through one
//! `Semaphore(durability.resume_parallel)` the turns acquire themselves (the
//! supervisor never blocks on it); `ask` leaves the open set for the user
//! (W5's Attention item); `off` runs nothing. `OpenTurn` answers the
//! schedule plugin (§4.6 step 12).

use std::sync::Arc;

use kameo::message::{Context, Message};
use runtime::{SessionId, TurnId};
use tokio::sync::Semaphore;

use super::{Agents, LiveActor, transfer};
use crate::durability::{ResumeCause, ResumeMode};
use crate::loop_::Resume;
use crate::store::Scope;
use crate::store::durability::OpenTurnRow;

/// `tell`: resume `turn` of `session` from its journal (§4.1). The actor is
/// created as `Agents::session` does for a lazy load and handed
/// `Turn::resume(store.resume_plan(session, turn))`. From the boot scan
/// (`auto`), the user's Resume (`ask`, W5) or — 139 §6.2 step 9 — the
/// taker right after `set_owner`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeTurn {
    /// Session.
    pub session: SessionId,
    /// The open turn.
    pub turn: TurnId,
    /// 139 §6.3: `None` = the boot rule from the journal (`ResumePlan::cause`
    /// — the scan and the `resume_turn` RPC); `Some(Transfer | Takeover)`
    /// from `Take::run`.
    pub cause: Option<ResumeCause>,
    /// 139 §6.3: the previous owner for `transfer` / `takeover`.
    pub from: Option<String>,
}

impl Message<ResumeTurn> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ResumeTurn, _: &mut Context<Self, Self::Reply>) {
        self.resume_turn(m.session, m.turn, None, m.cause, m.from)
            .await;
    }
}

/// `tell` from `Take::run` (139 §6.3, D5): a system takeover of `session`
/// from `from` left its open turn `ResumePending`. The next `ResumeTurn`
/// with no explicit cause (the Attention item's `resume_turn` press) is a
/// `Takeover{from}` — the journal alone would call it a `crash`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeoverPending {
    /// Session.
    pub session: SessionId,
    /// The engine it was taken from.
    pub from: String,
}

impl Message<TakeoverPending> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: TakeoverPending, _: &mut Context<Self, Self::Reply>) {
        self.pending_takeovers.insert(m.session, m.from);
    }
}

/// `ask` → `Option<TurnId>`: the session's open turn, if any (§4.6 step 12:
/// the schedule plugin keeps a run open while its session is being resumed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenTurn(pub SessionId);

impl Message<OpenTurn> for Agents {
    type Reply = Option<TurnId>;

    async fn handle(&mut self, m: OpenTurn, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        // 139 §5.1 item 4: one session, any owner; the RPC decides routing.
        match self.store.open_turn(m.0).await {
            Ok(open) => open.map(|(t, _)| t),
            Err(e) => {
                tracing::error!("109: open_turn: {e:#}");
                None
            }
        }
    }
}

/// Internal `tell` fired when a parked usage-limit turn's `resume_at` clock deadline arrives.
pub(crate) struct UsageResumeDue {
    pub(crate) session: SessionId,
    pub(crate) turn: TurnId,
}

impl Message<UsageResumeDue> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: UsageResumeDue, ctx: &mut Context<Self, Self::Reply>) {
        self.self_ref = Some(ctx.actor_ref().clone());
        let Some(&(scheduled_turn, resume_at, _)) = self.usage_parks.get(&m.session) else {
            return;
        };
        if scheduled_turn != m.turn {
            return;
        }
        self.usage_parks.remove(&m.session);
        // Kill switch wins: a paused-all engine never resumes a parked turn.
        if self.rt.is_paused_all() {
            tracing::info!(
                session = %m.session,
                turn = %m.turn,
                "usage_limit: pause_all is active; parked turn will not resume"
            );
            return;
        }
        let target_ms = u64::try_from(resume_at.timestamp_millis()).unwrap_or(0);
        if self.clock.now_ms() < target_ms {
            self.schedule_usage_resume(m.session, m.turn, resume_at, ctx.actor_ref().clone());
            return;
        }
        // Verify the turn is still open and still parked on `usage_limit`.
        let store = self.store_for(m.session);
        let Ok(Some((open_turn, _))) = store.open_turn(m.session).await else {
            return;
        };
        if open_turn != m.turn {
            return;
        }
        let Ok(plan) = store.resume_plan(m.session, m.turn).await else {
            return;
        };
        if plan.last == crate::durability::LastStep::Finished
            || plan.cause != ResumeCause::UsageLimit
        {
            return;
        }
        self.resume_turn(m.session, m.turn, None, Some(ResumeCause::UsageLimit), None)
            .await;
    }
}

/// Test/internal `tell` to run `resume_scan` inside the actor's mailbox with `ctx.actor_ref()`.
#[cfg(test)]
pub(crate) struct RunResumeScan;

#[cfg(test)]
impl Message<RunResumeScan> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: RunResumeScan, ctx: &mut Context<Self, Self::Reply>) {
        self.self_ref = Some(ctx.actor_ref().clone());
        let open = self.open_here().await;
        self.resume_scan(&open).await;
    }
}

impl Agents {
    /// Abort and remove any pending usage-limit auto-resume timer for `session`.
    pub(crate) fn disarm_usage_park(&mut self, session: SessionId) -> bool {
        if let Some((_, _, handle)) = self.usage_parks.remove(&session) {
            handle.abort();
            true
        } else {
            false
        }
    }

    /// Arm a clock-driven wake that resumes `(session, turn)` once `self.clock.now_ms() >= resume_at`.
    pub(crate) fn schedule_usage_resume(
        &mut self,
        session: SessionId,
        turn: TurnId,
        resume_at: chrono::DateTime<chrono::Utc>,
        me: kameo::actor::ActorRef<Self>,
    ) {
        self.disarm_usage_park(session);
        if self.rt.is_paused_all() {
            tracing::info!(
                %session,
                %turn,
                "usage_limit: pause_all is active; not scheduling resume timer"
            );
            return;
        }
        let deadline_ms = u64::try_from(resume_at.timestamp_millis()).unwrap_or(0);
        let clock = self.clock.clone();
        let handle = tokio::spawn(async move {
            clock.sleep_until(deadline_ms).await;
            let _ = me.tell(UsageResumeDue { session, turn }).await;
        })
        .abort_handle();
        self.usage_parks.insert(session, (turn, resume_at, handle));
    }

    /// If `session` has an open usage-limit-parked turn in the journal, close it
    /// as `cancelled` so neither timers nor future restarts resume a stopped turn.
    pub(crate) async fn cancel_parked_usage_turn(&mut self, session: SessionId) -> bool {
        self.disarm_usage_park(session);
        let store = self.store_for(session);
        let Ok(Some((turn, _))) = store.open_turn(session).await else {
            return false;
        };
        let Ok(plan) = store.resume_plan(session, turn).await else {
            return false;
        };
        if plan.last == crate::durability::LastStep::Finished
            || plan.cause != ResumeCause::UsageLimit
        {
            return false;
        }
        if let Err(e) = store.finish_turn(session, turn, "cancelled").await {
            tracing::warn!(%session, %turn, "usage_limit: cancel finish_turn: {e:#}");
            return false;
        }
        self.rt
            .publish(crate::AgentEvent::TurnFinished {
                session,
                turn,
                context: 0,
                stop_reason: "cancelled".into(),
                usage: crate::Usage::default(),
            })
            .await;
        true
    }
    /// 146 D5: the one `open_turns(Scope::Here)` the boot pass shares.
    pub(super) async fn open_here(&self) -> Vec<OpenTurnRow> {
        self.store
            .open_turns(Scope::Here)
            .await
            .unwrap_or_else(|e| {
                tracing::error!("109: open_turns: {e:#}");
                Vec::new()
            })
    }

    /// §4.6 step 10: every open turn, most recently active first, to its
    /// actor; `resume_parallel` run at a time, the rest wait on the shared
    /// slot inside their turn task. Honours `durability.resume`. `open` is
    /// the boot pass's one `open_turns(Scope::Here)` (146 D5).
    pub(super) async fn resume_scan(&mut self, open: &[OpenTurnRow]) {
        if open.is_empty() {
            return;
        }
        let open_owner: Vec<OpenTurnRow>;
        let open = if self.rt.is_paused_all() {
            open_owner = open
                .iter()
                .copied()
                .filter(|(session, _, _)| self.rt.is_owner_driven(*session))
                .collect();
            if open_owner.is_empty() {
                tracing::info!(
                    open = open.len(),
                    "pause_all: engine started paused; non-owner open turns stay suspended"
                );
                return;
            }
            tracing::info!(
                owner_open = open_owner.len(),
                total_open = open.len(),
                "pause_all: engine started paused; resuming persisted owner-driven open turns"
            );
            &open_owner[..]
        } else {
            open
        };
        let mode = self.cfg.durability.resume;
        tracing::info!(
            "109: {} open turn(s); durability.resume = {mode:?}",
            open.len()
        );
        match mode {
            ResumeMode::Off => {}
            // The open set is the Attention item's source (§8.3, W5); the
            // user's Resume sends `ResumeTurn`.
            ResumeMode::Ask => {}
            ResumeMode::Auto => {
                let slots = Arc::new(Semaphore::new(self.cfg.durability.resume_parallel.max(1)));
                for (session, turn, _) in open.iter().copied() {
                    if let Ok(plan) = self.store.resume_plan(session, turn).await
                        && plan.cause == ResumeCause::UsageLimit
                    {
                        if self.rt.is_paused_all() {
                            tracing::info!(
                                %session,
                                %turn,
                                "usage_limit: pause_all is active; parked turn stays closed to auto-resume"
                            );
                            continue;
                        }
                        if let Some(resume_at) = plan.resume_at {
                            let target_ms =
                                u64::try_from(resume_at.timestamp_millis()).unwrap_or(0);
                            if self.clock.now_ms() < target_ms {
                                if let Some(me) = self.self_ref.clone() {
                                    self.schedule_usage_resume(session, turn, resume_at, me);
                                }
                                continue;
                            }
                        }
                    }
                    self.resume_turn(session, turn, Some(slots.clone()), None, None)
                        .await;
                }
            }
        }
    }

    /// One `ResumeTurn`: the plan from the journal, the actor as a lazy load
    /// creates it, the hand-off. A session already running (an input beat
    /// the scan) resumes lazily inside that turn (`Turn::settle_open_turns`).
    /// 139: `cause` overrides the plan's boot rule; `from` names the previous
    /// owner. I1's second line of defence: a session not `here` is never
    /// resumed (the message also arrives from the RPC and `Take::run`). For
    /// a transfer / takeover the taken turn's approvals and peer waits
    /// re-arm here first (§7.3), then §7's jobs / child-waits pass.
    ///
    /// A boxed future, not an `async fn`: an `async fn` body (and everything it awaits) is compiled
    /// again in every crate that polls it; through this box other crates share one compiled copy.
    pub(super) fn resume_turn(
        &mut self,
        session: SessionId,
        turn: TurnId,
        slots: Option<Arc<Semaphore>>,
        cause: Option<ResumeCause>,
        from: Option<String>,
    ) -> futures::future::BoxFuture<'_, ()> {
        Box::pin(async move {
            let plan = match self.store.resume_plan(session, turn).await {
                Ok(plan) => plan,
                Err(e) => {
                    return tracing::warn!(session = %session, %turn, "109: resume_plan: {e:#}");
                }
            };
            if plan.last == crate::durability::LastStep::Finished {
                return;
            }
            let is_usage_limit =
                cause == Some(ResumeCause::UsageLimit) || plan.cause == ResumeCause::UsageLimit;
            if self.rt.is_paused_all() && (is_usage_limit || !self.rt.is_owner_driven(session)) {
                return tracing::info!(
                    session = %session,
                    %turn,
                    "pause_all: engine is paused; turn stays suspended"
                );
            }
            // 179 D8: a paused agent's turns resume on its un-pause
            // (`ResumeTree` lifts the hold first), never from the scan, the
            // Resume button or the RPC.
            if let Some(desk) = self.paused_root(session).await {
                return tracing::info!(session = %session, %turn, %desk, "179: agent is paused; turn stays suspended");
            }
            let row = match self.store.session(session).await {
                Ok(Some(row)) if row.here => row,
                Ok(Some(row)) => {
                    return tracing::warn!(
                        session = %session, %turn, owner = %row.owner,
                        "139 I1: session owned elsewhere; not resumed here"
                    );
                }
                Ok(None) => return tracing::warn!(session = %session, %turn, "109: no session row"),
                Err(e) => return tracing::warn!(session = %session, %turn, "109: session: {e:#}"),
            };
            // 146 D9: an ACP child's open turn is owed work; it comes back through
            // the respawn (the boot pass routes these itself; this is the Resume
            // button under `resume: ask`, a takeover, or the `resume_turn` RPC).
            if row.agent.is_some() {
                #[cfg(not(target_os = "ios"))]
                {
                    if self.live(session).is_some() {
                        return tracing::info!(session = %session, %turn, "146: ACP child already live; its harness continues");
                    }
                    match self
                        .relaunch_acp_child(session, super::acp_resume::Continue::Prompt)
                        .await
                    {
                        Ok(_) => {
                            tracing::info!(session = %session, %turn, "146: ACP child respawned for its open turn")
                        }
                        Err(e) => {
                            tracing::warn!(session = %session, %turn, "146: ACP respawn: {e}")
                        }
                    }
                }
                #[cfg(target_os = "ios")]
                tracing::warn!(session = %session, %turn, "ACP children are unsupported on iOS; cannot resume");
                return;
            }
            // 139 §6.3: a pending system takeover resumed by the user's press.
            let (cause, from) = match (cause, self.pending_takeovers.remove(&session)) {
                (Some(c), _) => (c, from),
                (None, Some(taken_from)) => (ResumeCause::Takeover, Some(taken_from)),
                (None, None) => (plan.cause, from),
            };
            if matches!(cause, ResumeCause::Transfer | ResumeCause::Takeover) {
                self.rebuild_waits_for(session).await;
            }
            // 139 §7 (W2 dispatcher, W3 bodies): the taken session's jobs and
            // child waits settle on the new owner before its actor exists.
            let lost_jobs = transfer::on_resume_here(self, session, cause, from.as_deref()).await;
            let actor = match self.session(Some(session), None, None, (None, None)).await {
                Ok((_, LiveActor::Native(actor))) => actor,
                #[cfg(not(target_os = "ios"))]
                Ok((_, LiveActor::Acp(_))) => return,
                Err(e) => {
                    return tracing::warn!(session = %session, %turn, "109: session: {e:#}");
                }
            };
            match actor
                .ask(Resume {
                    plan,
                    slots,
                    cause,
                    from,
                    lost_jobs,
                })
                .await
            {
                Ok(true) => tracing::info!(session = %session, %turn, "109: resuming turn"),
                Ok(false) => {
                    tracing::info!(session = %session, %turn, "109: turn in flight; resumed lazily")
                }
                Err(e) => tracing::warn!(session = %session, %turn, "109: resume refused: {e}"),
            }
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::durability::{ResumeKind, StepKind};
    use crate::store::Store;
    use crate::supervisor::tests::agents_on;

    /// 139 §11 W1's two-store shape: engine `a` writes a session with an
    /// open turn and closes the file; engine `b` opens the same file (a
    /// replica holding `a`'s rows) and gets an `Agents` over it. Returns
    /// the dir's guard, `b`, `a`'s session and its open turn.
    pub(crate) async fn b_holding_a_turn(
        communication: bool,
    ) -> (crate::TestDir, Agents, SessionId, TurnId) {
        let scratch = crate::test_dir("139");
        let dir = scratch.path().to_path_buf();
        let a = Store::open(
            &dir.join("sessions.sqlite"),
            Some(mesh::EngineId("a".into())),
        )
        .await
        .unwrap();
        let (foreign, turn) = (SessionId::new(), TurnId::new());
        a.create_session(foreign, "m", None, None, None)
            .await
            .unwrap();
        a.step(
            foreign,
            turn,
            StepKind::InputAccepted,
            None,
            &serde_json::json!({}),
        )
        .await
        .unwrap();
        a.close().await;
        let b = agents_on(dir, Some("b"), communication).await;
        (scratch, b, foreign, turn)
    }

    /// `b`'s own open turn in the shared file.
    pub(crate) async fn own_turn(b: &Agents) -> (SessionId, TurnId) {
        let (mine, turn) = (SessionId::new(), TurnId::new());
        b.store
            .create_session(mine, "m", None, None, None)
            .await
            .unwrap();
        b.store
            .step(
                mine,
                turn,
                StepKind::InputAccepted,
                None,
                &serde_json::json!({}),
            )
            .await
            .unwrap();
        (mine, turn)
    }

    /// I1: under `auto`, `b`'s scan resumes its own open turn and never
    /// `a`'s; a `ResumeTurn` aimed at `a`'s turn (the RPC, a stale take)
    /// spawns nothing either — the row is not `here`.
    #[tokio::test]
    async fn scan_and_resume_turn_skip_a_foreign_owners_turn() {
        let (_dir, mut b, foreign, foreign_turn) = b_holding_a_turn(false).await;
        let (mine, _) = own_turn(&b).await;
        std::sync::Arc::make_mut(&mut b.cfg).durability.resume = ResumeMode::Auto;

        let open = b.open_here().await;
        b.resume_scan(&open).await;
        assert!(b.sessions.contains_key(&mine), "own turn resumed");
        assert!(!b.sessions.contains_key(&foreign), "a's turn untouched");

        b.resume_turn(
            foreign,
            foreign_turn,
            None,
            Some(ResumeCause::Takeover),
            Some("a".into()),
        )
        .await;
        assert!(
            !b.sessions.contains_key(&foreign),
            "ensure!(row.here) holds"
        );
        let plan = b.store.resume_plan(foreign, foreign_turn).await.unwrap();
        assert_eq!(plan.kind, ResumeKind::Interrupted, "journal untouched");
    }
}
