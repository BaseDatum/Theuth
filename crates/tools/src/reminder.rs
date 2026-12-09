//! Reminders (14 as-built 2026-09-23): `remind_me_in` / `cancel_reminder`.
//!
//! A reminder is a process-less job in the [`Jobs`] actor: an admitted
//! operation (`Kind::Reminder`) from creation until it fires or is cancelled,
//! so a pending one blocks the todo nudge exactly like a running job (47
//! §3.2). When the timer fires the guard settles with [`Settle::Reminder`]
//! (the model's only `<reminder>` path); a cancel retires it bare. The
//! [`ReminderEvent`]s on the bus are observation for the agent's store
//! (insert on set, delete on cancel; a fired one goes with its settlement),
//! and [`RearmReminder`] restores stored rows after a restart.

use std::time::Duration;

use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use kameo::reply::DelegatedReply;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::task::AbortHandle;

use crate::activity::{Activity, Kind, OperationId};
use crate::jobs::{Jobs, admit_job};
use crate::{Risk, Tool, ToolCx, ToolOutput};

/// Pending reminders per session.
pub const MAX_PENDING: usize = 8;
/// Shortest delay `remind_me_in` accepts.
pub const MIN_SECS: u64 = 5;
/// Longest `message`.
pub const MAX_MESSAGE_CHARS: usize = 2000;

/// Bus events, observation only (the model is woken through the guard).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type")]
pub enum ReminderEvent {
    /// A reminder was armed by the model (not re-armed from the store).
    #[serde(rename = "ReminderSet")]
    Set {
        /// Owning session.
        session: SessionId,
        /// `r<n>`.
        id: String,
        /// What comes back.
        message: String,
        /// Unix seconds.
        set_at: i64,
        /// Unix seconds.
        fires_at: i64,
        /// Requested delay.
        seconds: u64,
    },
    /// Retired without delivery (`cancel_reminder` or the session closed).
    #[serde(rename = "ReminderCancelled")]
    Cancelled {
        /// Owning session.
        session: SessionId,
        /// `r<n>`.
        id: String,
    },
    /// Delivered: the row left `pending` and its guard settled
    /// `Settle::Reminder`. The desktop clears its sidebar glyph on this.
    #[serde(rename = "ReminderFired")]
    Fired {
        /// Owning session.
        session: SessionId,
        /// `r<n>`.
        id: String,
    },
}

impl wire::WireEvent for ReminderEvent {
    const TOPIC: &'static str = "tools.reminders";
    const VERSION: u32 = 1;
}

/// `remind_me_in`'s reply: the tool's `structured` dict.
#[derive(Clone, Debug, Serialize, kameo::Reply)]
pub struct ReminderView {
    /// `r<n>`.
    pub id: String,
    /// RFC 3339, local offset.
    pub fires_at: String,
    /// Requested delay.
    pub seconds: u64,
}

/// A pending reminder, including the details needed after reconnecting.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PendingReminderView {
    /// Session-local reminder id.
    pub id: String,
    /// Message delivered when the timer fires.
    pub message: String,
    /// Creation time, Unix seconds.
    pub set_at: i64,
    /// Delivery time, Unix seconds.
    pub fires_at: i64,
}

/// `ask`: pending reminders of one session, in creation order.
pub struct ListReminders(pub SessionId);

impl Message<ListReminders> for Jobs {
    type Reply = Vec<PendingReminderView>;

    async fn handle(
        &mut self,
        m: ListReminders,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.reminders.get(&m.0).map_or_else(Vec::new, |sr| {
            sr.pending
                .iter()
                .map(|r| PendingReminderView {
                    id: r.id.clone(),
                    message: r.message.clone(),
                    set_at: r.set_at,
                    fires_at: r.fires_at,
                })
                .collect()
        })
    }
}

/// `ask` → `Result<ReminderView, String>`: arm a timer for `session`.
/// Err names the cap and the pending ids when [`MAX_PENDING`] are pending.
pub struct SetReminder {
    /// Owning session.
    pub session: SessionId,
    /// What comes back as `<reminder>`.
    pub message: String,
    /// Delay; range-checked by the tool, not here.
    pub seconds: u64,
    /// [`crate::activity::current`] at the caller, as [`crate::jobs::Start`].
    pub activity: Option<Activity>,
}

/// `ask` → `Result<(), String>`: retire a pending reminder, no delivery.
#[derive(Clone, Debug)]
pub struct CancelReminder {
    /// Owning session.
    pub session: SessionId,
    /// `r<n>`.
    pub id: String,
}

/// `tell`: restore a stored row after a restart. Fires immediately with
/// `late="true"` when `fires_at` has passed; publishes no `ReminderSet`.
#[derive(Clone, Debug)]
pub struct RearmReminder {
    /// Owning session.
    pub session: SessionId,
    /// The stored `r<n>`; later ids of the session start above it.
    pub id: String,
    /// What comes back.
    pub message: String,
    /// Unix seconds.
    pub set_at: i64,
    /// Unix seconds.
    pub fires_at: i64,
    /// Requested delay.
    pub seconds: u64,
}

/// `tell`: the session moved to another engine (139 Revision 2 D4) — its
/// timers stop here, its rows stay: the new owner arms them from its copy.
/// Nothing is published (a `ReminderCancelled` would delete the rows).
#[derive(Clone, Copy, Debug)]
pub struct CancelReminders {
    /// The session that left.
    pub session: SessionId,
}

/// Second hop after admission (as `Launch`): spawn the timer under the actor.
struct Arm {
    session: SessionId,
    id: String,
    message: String,
    set_at: i64,
    fires_at: i64,
    seconds: u64,
    activity: Activity,
    /// Set by the model now (publish `ReminderSet`), not restored.
    fresh: bool,
}

/// `tell` from the timer task.
struct Fired {
    session: SessionId,
    id: String,
}

pub(crate) struct Reminder {
    pub(crate) id: String,
    op: OperationId,
    pub(crate) message: String,
    set_at: i64,
    pub(crate) fires_at: i64,
    seconds: u64,
    /// Re-armed past due: fires at once, `late="true"`.
    late: bool,
    /// Held while engine-wide `pause_all` is engaged (timer aborted, row + activity kept).
    paused_held: bool,
    task: Option<AbortHandle>,
}

#[derive(Default)]
pub(crate) struct SessionReminders {
    next: u32,
    pub(crate) pending: Vec<Reminder>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// RFC 3339 in the local offset.
pub fn local_rfc3339(unix: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(unix, 0).map_or_else(String::new, |t| {
        t.with_timezone(&chrono::Local).to_rfc3339()
    })
}

impl Jobs {
    /// Admit off the mailbox, then [`Arm`] under the actor.
    fn admit_and_arm(
        &self,
        me: ActorRef<Jobs>,
        parent: Option<Activity>,
        arm: impl FnOnce(Activity) -> Arm + Send + 'static,
        reply: impl FnOnce(Result<ReminderView, String>) + Send + 'static,
        session: SessionId,
        id: String,
    ) {
        let sink = self.activity.clone();
        tokio::spawn(async move {
            let activity = match admit_job(parent, sink.as_ref(), session, Kind::Reminder(id)).await
            {
                Ok(a) => a,
                Err(why) => return reply(Err(why.to_string())),
            };
            reply(match me.ask(arm(activity)).await {
                Ok(v) => Ok(v),
                Err(e) => Err(e.to_string()),
            });
        });
    }

    /// Retire every pending reminder of a closing session (no delivery);
    /// the store rows go with the `ReminderCancelled` events.
    pub(crate) async fn close_reminders(&mut self, session: SessionId) {
        for id in self.drop_reminders(session) {
            self.rt
                .publish(ReminderEvent::Cancelled { session, id })
                .await;
        }
    }

    /// Abort the timers and guards of `session`'s pending reminders; their ids.
    fn drop_reminders(&mut self, session: SessionId) -> Vec<String> {
        let Some(sr) = self.reminders.remove(&session) else {
            return Vec::new();
        };
        sr.pending
            .into_iter()
            .map(|r| {
                if let Some(task) = r.task {
                    task.abort();
                }
                self.live.remove(&r.op);
                r.id
            })
            .collect()
    }

    /// Hold every pending reminder across all sessions while `pause_all` is ON:
    /// abort timer tasks without cancelling rows or settling activity guards.
    pub(crate) fn pause_all_reminders(&mut self) {
        for sr in self.reminders.values_mut() {
            for r in &mut sr.pending {
                if let Some(task) = r.task.take() {
                    task.abort();
                }
                r.paused_held = true;
            }
        }
    }

    /// Re-arm every reminder held by `pause_all`: due reminders fire once
    /// immediately (`late="true"`), future ones wait for their remaining delay.
    pub(crate) fn resume_all_reminders(&mut self, me: ActorRef<Jobs>) {
        let now_s = now();
        for (&session, sr) in &mut self.reminders {
            for r in &mut sr.pending {
                if !r.paused_held {
                    continue;
                }
                r.paused_held = false;
                r.late = r.fires_at <= now_s;
                let delay = Duration::from_secs(u64::try_from(r.fires_at - now_s).unwrap_or(0));
                let me = me.clone();
                let id = r.id.clone();
                r.task = Some(
                    tokio::spawn(async move {
                        if !delay.is_zero() {
                            tokio::time::sleep(delay).await;
                        }
                        let _ = me.tell(Fired { session, id }).await;
                    })
                    .abort_handle(),
                );
            }
        }
    }
}

impl Message<SetReminder> for Jobs {
    type Reply = DelegatedReply<Result<ReminderView, String>>;

    async fn handle(
        &mut self,
        m: SetReminder,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let sr = self.reminders.entry(m.session).or_default();
        // ponytail: checked before admission; two concurrent sets can both
        // pass. Re-check in `Arm` if that ever matters.
        if sr.pending.len() >= MAX_PENDING {
            let ids: Vec<&str> = sr.pending.iter().map(|r| r.id.as_str()).collect();
            tx.send(Err(format!(
                "{MAX_PENDING} reminders already pending ({}); cancel one first",
                ids.join(", ")
            )));
            return reply;
        }
        sr.next += 1;
        let id = format!("r{}", sr.next);
        let set_at = now();
        let (session, seconds, message) = (m.session, m.seconds, m.message);
        let arm = {
            let id = id.clone();
            move |activity| Arm {
                session,
                id,
                message,
                set_at,
                fires_at: set_at + seconds as i64,
                seconds,
                activity,
                fresh: true,
            }
        };
        self.admit_and_arm(
            ctx.actor_ref().clone(),
            m.activity,
            arm,
            move |r| tx.send(r),
            session,
            id,
        );
        reply
    }
}

impl Message<RearmReminder> for Jobs {
    type Reply = ();

    async fn handle(&mut self, m: RearmReminder, ctx: &mut Context<Self, Self::Reply>) {
        let sr = self.reminders.entry(m.session).or_default();
        if let Some(n) = m.id.strip_prefix('r').and_then(|n| n.parse().ok()) {
            sr.next = sr.next.max(n);
        }
        let (session, id) = (m.session, m.id.clone());
        let arm = move |activity| Arm {
            session,
            id: m.id,
            message: m.message,
            set_at: m.set_at,
            fires_at: m.fires_at,
            seconds: m.seconds,
            activity,
            fresh: false,
        };
        self.admit_and_arm(
            ctx.actor_ref().clone(),
            None,
            arm,
            |r| {
                if let Err(e) = r {
                    tracing::warn!("reminder not re-armed: {e}");
                }
            },
            session,
            id,
        );
    }
}

impl Message<Arm> for Jobs {
    type Reply = ReminderView;

    async fn handle(&mut self, m: Arm, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let late = m.fires_at <= now();
        let delay = Duration::from_secs(u64::try_from(m.fires_at - now()).unwrap_or(0));
        self.track(&m.activity);
        let op = m.activity.id();
        let paused_held = self.rt.is_paused_all();
        let task = if paused_held {
            None
        } else {
            let me = ctx.actor_ref().clone();
            let (session, id, activity) = (m.session, m.id.clone(), m.activity);
            Some(
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    let _ = me.tell(Fired { session, id }).await;
                    // The task's clone outlives the tell: the actor's settles it.
                    drop(activity);
                })
                .abort_handle(),
            )
        };
        self.reminders
            .entry(m.session)
            .or_default()
            .pending
            .push(Reminder {
                id: m.id.clone(),
                op,
                message: m.message.clone(),
                set_at: m.set_at,
                fires_at: m.fires_at,
                seconds: m.seconds,
                late,
                paused_held,
                task,
            });
        if m.fresh {
            self.rt
                .publish(ReminderEvent::Set {
                    session: m.session,
                    id: m.id.clone(),
                    message: m.message,
                    set_at: m.set_at,
                    fires_at: m.fires_at,
                    seconds: m.seconds,
                })
                .await;
        }
        ReminderView {
            id: m.id,
            fires_at: local_rfc3339(m.fires_at),
            seconds: m.seconds,
        }
    }
}

impl Message<Fired> for Jobs {
    type Reply = ();

    async fn handle(&mut self, m: Fired, _: &mut Context<Self, Self::Reply>) {
        let Some(sr) = self.reminders.get_mut(&m.session) else {
            return;
        };
        let Some(i) = sr.pending.iter().position(|r| r.id == m.id) else {
            return;
        };
        if self.rt.is_paused_all() {
            // Race: timer elapsed just as `pause_all` engaged; hold until resume.
            sr.pending[i].paused_held = true;
            sr.pending[i].task = None;
            return;
        }
        let r = sr.pending.remove(i);
        // The actor's clone carries the payload; whichever clone drops last
        // settles `Settle::Reminder` (47 §4.1).
        if let Some(activity) = self.live.remove(&r.op) {
            activity.set_reminder(r.id.clone(), r.message, r.set_at, r.seconds, r.late);
        }
        self.rt
            .publish(ReminderEvent::Fired {
                session: m.session,
                id: r.id,
            })
            .await;
    }
}

impl Message<CancelReminder> for Jobs {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: CancelReminder,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let sr = self
            .reminders
            .get_mut(&m.session)
            .ok_or_else(|| format!("no such reminder {}", m.id))?;
        let i = sr
            .pending
            .iter()
            .position(|r| r.id == m.id)
            .ok_or_else(|| format!("no such reminder {}", m.id))?;
        let r = sr.pending.remove(i);
        if let Some(task) = r.task {
            task.abort();
        }
        // Both clones go (the task's with the abort): bare `Finished`.
        self.live.remove(&r.op);
        self.rt
            .publish(ReminderEvent::Cancelled {
                session: m.session,
                id: r.id,
            })
            .await;
        Ok(())
    }
}

impl Message<CancelReminders> for Jobs {
    type Reply = ();

    async fn handle(&mut self, m: CancelReminders, _: &mut Context<Self, Self::Reply>) {
        let n = self.drop_reminders(m.session).len();
        if n > 0 {
            tracing::info!(session = %m.session, "139: {n} reminder timer(s) stopped; the session moved");
        }
    }
}

/// Arguments for [`RemindMeInTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RemindMeInArgs {
    /// Delay in seconds, 5 to 86400.
    pub seconds: u64,
    /// What to tell yourself when it fires (≤ 2000 chars).
    pub message: String,
}

/// `remind_me_in`: arm a timer; the message returns as `<reminder>`.
pub struct RemindMeInTool {
    /// The actor holding the timers.
    pub jobs: ActorRef<Jobs>,
    /// [`crate::ToolsConfig::reminder_max_secs`].
    pub max_secs: u64,
}

#[async_trait::async_trait]
impl Tool for RemindMeInTool {
    const NAME: &'static str = "remind_me_in";
    const RISK: Risk = Risk::ReadOnly;
    const DIRECT: bool = true;
    const RETURNS: &'static str = "dict";
    type Args = RemindMeInArgs;

    fn description(&self) -> String {
        "Set a timer instead of sleeping: returns at once; when it fires, `message` comes back to you as a `<reminder>` input and starts (or joins) a turn. Use it whenever you are waiting for a process, a deploy, a person or a job — end your turn after setting it. Limits: 5 s to 24 h, 8 pending per session.".into()
    }

    async fn call(&self, args: RemindMeInArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if !(MIN_SECS..=self.max_secs).contains(&args.seconds) {
            return Ok(ToolOutput::err(format!(
                "seconds must be between {MIN_SECS} and {}",
                self.max_secs
            )));
        }
        if args.message.chars().count() > MAX_MESSAGE_CHARS {
            return Ok(ToolOutput::err(format!(
                "message longer than {MAX_MESSAGE_CHARS} chars"
            )));
        }
        let view = match self
            .jobs
            .ask(SetReminder {
                session: cx.session,
                message: args.message,
                seconds: args.seconds,
                activity: crate::activity::current(),
            })
            .await
        {
            Ok(v) => v,
            Err(kameo::error::SendError::HandlerError(e)) => return Ok(ToolOutput::err(e)),
            Err(e) => anyhow::bail!("jobs actor: {e}"),
        };
        let mut out = ToolOutput::ok(format!(
            "{} set: fires at {} (in {} s); end your turn, the message comes back as <reminder id=\"{}\">",
            view.id, view.fires_at, view.seconds, view.id
        ));
        out.structured = Some(serde_json::json!({
            "id": view.id,
            "fires_at": view.fires_at,
            "seconds": view.seconds,
        }));
        Ok(out)
    }
}

/// Arguments for [`CancelReminderTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CancelReminderArgs {
    /// Reminder id from `remind_me_in`, e.g. `r3`.
    pub id: String,
}

/// `cancel_reminder`: retire a pending reminder; nothing is delivered.
pub struct CancelReminderTool(pub ActorRef<Jobs>);

#[async_trait::async_trait]
impl Tool for CancelReminderTool {
    const NAME: &'static str = "cancel_reminder";
    const RISK: Risk = Risk::ReadOnly;
    type Args = CancelReminderArgs;

    fn description(&self) -> String {
        "Cancel a pending reminder by id; no <reminder> will follow for it.".into()
    }

    async fn call(&self, args: CancelReminderArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(
            match self
                .0
                .ask(CancelReminder {
                    session: cx.session,
                    id: args.id.clone(),
                })
                .await
            {
                Ok(()) => ToolOutput::ok(format!("cancelled {}", args.id)),
                Err(kameo::error::SendError::HandlerError(e)) => ToolOutput::err(e),
                Err(e) => anyhow::bail!("jobs actor: {e}"),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::test_sink::{Seen, drained, spawn};
    use crate::jobs::InstallActivity;
    use crate::jobs::tests::fixture;

    async fn set(
        fx: &crate::jobs::tests::Fx,
        seconds: u64,
        msg: &str,
    ) -> Result<ReminderView, String> {
        fx.jobs
            .ask(SetReminder {
                session: fx.session,
                message: msg.into(),
                seconds,
                activity: None,
            })
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(e) => e,
                e => e.to_string(),
            })
    }

    #[tokio::test]
    async fn list_reminders_is_session_scoped_and_pending_only() {
        let fx = fixture(Duration::ZERO, Duration::from_secs(30)).await;
        let first = set(&fx, 60, "check the build").await.unwrap();
        let second = set(&fx, 60, "check the tests").await.unwrap();
        let rows = fx.jobs.ask(ListReminders(fx.session)).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, first.id);
        assert_eq!(rows[0].message, "check the build");
        assert_eq!(rows[0].fires_at - rows[0].set_at, 60);
        assert!(
            fx.jobs
                .ask(ListReminders(SessionId::new()))
                .await
                .unwrap()
                .is_empty()
        );
        fx.jobs
            .ask(CancelReminder {
                session: fx.session,
                id: first.id,
            })
            .await
            .unwrap();
        let rows = fx.jobs.ask(ListReminders(fx.session)).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, second.id);
        fx.jobs
            .ask(Fired {
                session: fx.session,
                id: second.id,
            })
            .await
            .unwrap();
        assert!(
            fx.jobs
                .ask(ListReminders(fx.session))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn set_admits_an_op_and_fires_settle_reminder() {
        let fx = fixture(Duration::ZERO, Duration::from_secs(30)).await;
        let (ledger, sink, seen) = spawn(None);
        fx.jobs.ask(InstallActivity(sink)).await.unwrap();
        let v = set(&fx, 1, "build should be done").await.unwrap();
        assert_eq!((v.id.as_str(), v.seconds), ("r1", 1));
        assert!(v.fires_at.contains('T'));
        let op = match drained(&ledger, &seen).await.as_slice() {
            [Seen::Admitted(op)] => {
                assert_eq!(op.kind, Kind::Reminder("r1".into()));
                assert_eq!(op.owner, fx.session);
                op.id
            }
            other => panic!("{other:?}"),
        };
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            drained(&ledger, &seen).await.last(),
            Some(&Seen::Reminder(
                op,
                "r1".into(),
                "build should be done".into(),
                false
            ))
        );
    }

    #[tokio::test]
    async fn cancel_retires_without_delivery() {
        let fx = fixture(Duration::ZERO, Duration::from_secs(30)).await;
        let (ledger, sink, seen) = spawn(None);
        fx.jobs.ask(InstallActivity(sink)).await.unwrap();
        let v = set(&fx, 1, "x").await.unwrap();
        fx.jobs
            .ask(CancelReminder {
                session: fx.session,
                id: v.id.clone(),
            })
            .await
            .unwrap();
        let err = fx
            .jobs
            .ask(CancelReminder {
                session: fx.session,
                id: v.id,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no such reminder r1"), "{err}");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let seen = drained(&ledger, &seen).await;
        assert!(
            matches!(seen.as_slice(), [Seen::Admitted(op), Seen::Finished(f)] if op.id == *f),
            "{seen:?}"
        );
    }

    /// Wire tags as the bus publishes them, in order.
    fn tags(fx: &crate::jobs::tests::Fx) -> Vec<(String, String)> {
        crate::jobs::lock(&fx.reminder_events)
            .iter()
            .map(|e| {
                let v = serde_json::to_value(e).unwrap();
                (
                    v["type"].as_str().unwrap().into(),
                    v["id"].as_str().unwrap().into(),
                )
            })
            .collect()
    }

    /// LIVE-GLYPHS A1: a fired reminder publishes `ReminderFired` with its id;
    /// a cancelled one publishes `ReminderCancelled` and never `ReminderFired`.
    #[tokio::test]
    async fn fired_and_cancelled_publish_their_events() {
        let fx = fixture(Duration::ZERO, Duration::from_secs(30)).await;
        set(&fx, 1, "fires").await.unwrap();
        set(&fx, 600, "cancelled").await.unwrap();
        fx.jobs
            .ask(CancelReminder {
                session: fx.session,
                id: "r2".into(),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let r1 = serde_json::to_value(ReminderEvent::Fired {
            session: fx.session,
            id: "r1".into(),
        })
        .unwrap();
        assert_eq!(
            r1,
            serde_json::json!({"type": "ReminderFired", "session": fx.session, "id": "r1"})
        );
        assert_eq!(
            tags(&fx),
            [
                ("ReminderSet".to_owned(), "r1".to_owned()),
                ("ReminderSet".to_owned(), "r2".to_owned()),
                ("ReminderCancelled".to_owned(), "r2".to_owned()),
                ("ReminderFired".to_owned(), "r1".to_owned()),
            ]
        );
        // Fired rows leave `pending`: nothing left to cancel.
        let err = fx
            .jobs
            .ask(CancelReminder {
                session: fx.session,
                id: "r1".into(),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no such reminder r1"), "{err}");
    }

    /// 139 R2 D4: the session moved — its timers stop, nothing fires, and no
    /// `ReminderCancelled` goes out (the rows stay for the new owner).
    #[tokio::test]
    async fn cancel_reminders_stops_the_timers_and_keeps_the_rows() {
        let fx = fixture(Duration::ZERO, Duration::from_secs(30)).await;
        let (ledger, sink, seen) = spawn(None);
        fx.jobs.ask(InstallActivity(sink)).await.unwrap();
        set(&fx, 1, "moved").await.unwrap();
        set(&fx, 1, "moved too").await.unwrap();
        fx.jobs
            .tell(CancelReminders {
                session: fx.session,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            tags(&fx),
            [
                ("ReminderSet".to_owned(), "r1".to_owned()),
                ("ReminderSet".to_owned(), "r2".to_owned()),
            ],
            "no ReminderCancelled, no ReminderFired"
        );
        let seen = drained(&ledger, &seen).await;
        assert!(
            !seen.iter().any(|s| matches!(s, Seen::Reminder(..))),
            "{seen:?}"
        );
        // The ids are free again on this engine only through a rearm.
        let err = fx
            .jobs
            .ask(CancelReminder {
                session: fx.session,
                id: "r1".into(),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no such reminder r1"), "{err}");
    }

    /// LIVE-GLYPHS A3: the snapshot lists pending reminder ids per session
    /// and omits sessions with nothing live.
    #[tokio::test]
    async fn live_counts_lists_pending_reminders_only() {
        let fx = fixture(Duration::ZERO, Duration::from_secs(30)).await;
        set(&fx, 600, "x").await.unwrap();
        set(&fx, 600, "y").await.unwrap();
        let other = SessionId::new();
        let v = fx
            .jobs
            .ask(SetReminder {
                session: other,
                message: "z".into(),
                seconds: 600,
                activity: None,
            })
            .await
            .unwrap();
        fx.jobs
            .ask(CancelReminder {
                session: other,
                id: v.id,
            })
            .await
            .unwrap();
        let rows = fx.jobs.ask(crate::jobs::LiveCounts).await.unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].session, fx.session);
        assert_eq!(rows[0].reminders, ["r1", "r2"]);
        assert!(rows[0].jobs.is_empty() && rows[0].ptys.is_empty());
    }

    #[tokio::test]
    async fn per_session_cap_names_limit_and_ids() {
        let fx = fixture(Duration::ZERO, Duration::from_secs(30)).await;
        for _ in 0..MAX_PENDING {
            set(&fx, 600, "x").await.unwrap();
        }
        let err = set(&fx, 600, "one too many").await.unwrap_err();
        assert!(err.contains("8 reminders already pending"), "{err}");
        assert!(err.contains("r1, r2") && err.contains("r8"), "{err}");
        // Another session is unaffected.
        let other = SessionId::new();
        let v = fx
            .jobs
            .ask(SetReminder {
                session: other,
                message: "y".into(),
                seconds: 600,
                activity: None,
            })
            .await
            .unwrap();
        assert_eq!(v.id, "r1");
    }

    #[tokio::test]
    async fn rearm_overdue_fires_late_and_bumps_ids() {
        let fx = fixture(Duration::ZERO, Duration::from_secs(30)).await;
        let (ledger, sink, seen) = spawn(None);
        fx.jobs.ask(InstallActivity(sink)).await.unwrap();
        fx.jobs
            .tell(RearmReminder {
                session: fx.session,
                id: "r4".into(),
                message: "from before".into(),
                set_at: now() - 100,
                fires_at: now() - 40,
                seconds: 60,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let seen = drained(&ledger, &seen).await;
        assert!(
            matches!(seen.as_slice(), [Seen::Admitted(_), Seen::Reminder(_, id, msg, true)] if id == "r4" && msg == "from before"),
            "{seen:?}"
        );
        assert_eq!(set(&fx, 600, "next").await.unwrap().id, "r5");
    }

    /// Item 3 (reminder half): a reminder due while `pause_all` is ON does not
    /// fire while paused, and fires exactly once after resume.
    #[tokio::test]
    async fn pause_all_reminder_fires_once_after_resume() {
        let fx = fixture(Duration::ZERO, Duration::from_secs(30)).await;
        let (ledger, sink, seen) = spawn(None);
        fx.jobs.ask(InstallActivity(sink)).await.unwrap();

        // Set a 1-second reminder, then immediately engage pause_all.
        let v = set(&fx, 1, "check build").await.unwrap();
        assert_eq!(v.id, "r1");
        fx.jobs
            .ask(crate::PauseAllJobs { paused: true })
            .await
            .unwrap();

        // Wait well past its 1s due time while paused: must NOT fire.
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let while_paused = drained(&ledger, &seen).await;
        assert!(
            !while_paused.iter().any(|s| matches!(s, Seen::Reminder(..))),
            "reminder fired while paused: {while_paused:?}"
        );

        // Resume: the overdue reminder must fire exactly once.
        fx.jobs
            .ask(crate::PauseAllJobs { paused: false })
            .await
            .unwrap();
        // Calling resume again idempotently must NOT cause a second fire.
        fx.jobs
            .ask(crate::PauseAllJobs { paused: false })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(400)).await;
        let after_resume = drained(&ledger, &seen).await;
        let fired: Vec<_> = after_resume
            .iter()
            .filter(|s| matches!(s, Seen::Reminder(_, id, msg, _) if id == "r1" && msg == "check build"))
            .collect();
        assert_eq!(
            fired.len(),
            1,
            "expected reminder r1 to fire exactly once after resume, got: {after_resume:?}"
        );
    }
}
