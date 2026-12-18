//! Jobs, reminders, cell jobs and suppressed-idle flushing.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;

/// `tell` from `sessionsync::owner::Take::take` once `set_owner` landed:
/// the session's reminders now fire here (139 Revision 2 D4). The old
/// owner's timers go with its demote (`tools::CancelReminders`).
pub struct RearmReminders {
    /// The taken session.
    pub session: SessionId,
}

impl Message<RearmReminders> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: RearmReminders, _: &mut Context<Self, Self::Reply>) {
        self.rearm_reminders_for(Some(m.session)).await;
    }
}

/// `tell` from the shipper for a received `Msg::Harness` (139 Revision 2):
/// the body goes through `inject` like a local one — and on to the next
/// owner if the session moved again meanwhile. The sender's request scope
/// is its ledger's, not ours: delivered unscoped.
#[derive(Debug, serde::Deserialize)]
pub struct HarnessDeliver {
    /// The session.
    pub session: SessionId,
    /// The `from` label (`job j3`, `reminder r1`, `session:<child>`).
    pub kind: String,
    /// The bare body.
    pub text: String,
    /// The body as the model reads it.
    pub wrapped: String,
    /// 171 §9.3 (W-m): `false` = quiet — parked until the session's next turn opens
    /// for any reason, which it joins in arrival order; it never starts one itself.
    /// A running turn takes it at its next round either way.
    #[serde(default = "wake_default")]
    pub wake: bool,
}

impl Message<HarnessDeliver> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: HarnessDeliver, _: &mut Context<Self, Self::Reply>) {
        let (kind, wake) = match m.kind.strip_prefix(QUIET_KIND) {
            Some(kind) => (kind, false),
            None => (m.kind.as_str(), m.wake),
        };
        self.inject_as(m.session, kind, m.text, m.wrapped, Vec::new(), None, wake)
            .await;
    }
}

/// Store mirror of the jobs actor's reminder state (14 as-built): rows are
/// inserted when set and deleted when cancelled; a fired one is deleted by
/// its `Settle::Reminder`.
impl Message<ReminderEvent> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ReminderEvent, _: &mut Context<Self, Self::Reply>) {
        self.handle_reminder_event(m).await;
    }
}

/// L1 (171 §12.1 inv. 3): the reserved `start` name prefix of a user-cell kernel job.
pub const CELL_JOB_PREFIX: &str = "cell:";

/// Edge-only job/PTY transition forwarded from [`CellJobWatch`] to [`Agents`], keeping the
/// supervisor off the high-frequency `JobEvent::Output`/`Screen` stream.
enum JobActivityEdge {
    Started {
        session: SessionId,
        id: String,
        label: String,
        on_pty: bool,
    },
    Finished {
        session: SessionId,
        id: String,
    },
}

impl Message<JobActivityEdge> for Agents {
    type Reply = ();

    async fn handle(&mut self, ev: JobActivityEdge, _: &mut Context<Self, Self::Reply>) {
        match ev {
            JobActivityEdge::Started {
                session,
                id,
                label,
                on_pty,
            } => {
                self.display_activity
                    .job_started(session, id, &label, on_pty);
                self.emit_activity_changed(session).await;
            }
            JobActivityEdge::Finished { session, id } => {
                self.display_activity.job_finished(session, &id);
                self.emit_activity_changed(session).await;
            }
        }
    }
}

impl Message<crate::SetSessionSchedules> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: crate::SetSessionSchedules, _: &mut Context<Self, Self::Reply>) {
        self.display_activity.set_schedules(m.session, m.schedules);
        self.emit_activity_changed(m.session).await;
    }
}

impl Message<JobEvent> for CellJobWatch {
    type Reply = ();

    async fn handle(&mut self, ev: JobEvent, _: &mut Context<Self, Self::Reply>) {
        self.cell_jobs.observe(&ev);
        let edge = match &ev {
            JobEvent::Started {
                session,
                id,
                command,
                name,
                pty,
                ..
            } if !name
                .as_deref()
                .is_some_and(|n| n.starts_with(CELL_JOB_PREFIX)) =>
            {
                let label = name
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(command)
                    .to_owned();
                Some(JobActivityEdge::Started {
                    session: *session,
                    id: id.0.clone(),
                    label,
                    on_pty: *pty,
                })
            }
            JobEvent::Finished { session, id, .. } if !self.cell_jobs.is_cell(*session, id) => {
                Some(JobActivityEdge::Finished {
                    session: *session,
                    id: id.0.clone(),
                })
            }
            _ => None,
        };
        if let Some(edge) = edge
            && let Some(agents) = self.agents.upgrade()
        {
            let _ = agents.tell(edge).await;
        }
    }
}

impl Message<FlushSuppressedIdle> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: FlushSuppressedIdle, _: &mut Context<Self, Self::Reply>) {
        self.flush_suppressed_idle_at(tokio::time::Instant::now())
            .await;
    }
}

/// The `<job_result>` wrapper (14 §1.2): `command` cut to 120 chars and
/// attribute-escaped; `exit` is the code, `timeout` or `killed`; `secs` the
/// job's wall time; `at` the local delivery clock (74 §4). PTY jobs
/// (22 §2.2) carry ` pty="true"` and `text` is the final screen. A promoted
/// tool call (145 §0.4) names `tool="…"` instead of `command=`.
pub(crate) fn job_result(
    id: &JobId,
    command: &str,
    exit: &JobExit,
    secs: u64,
    text: &str,
    kind: JobKind,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    let cmd: String = command.chars().take(120).collect();
    let exit = match exit {
        JobExit::Exited(code) => code.to_string(),
        JobExit::Timeout => "timeout".into(),
        JobExit::Killed => "killed".into(),
        JobExit::Lost => "lost".into(),
    };
    let (what, pty) = match kind {
        JobKind::Shell => ("command", ""),
        JobKind::Pty => ("command", " pty=\"true\""),
        JobKind::Promoted => ("tool", ""),
    };
    format!(
        "<job_result id=\"{id}\" {what}=\"{}\" exit=\"{exit}\" secs=\"{secs}\"{pty} at=\"{}\">\n{text}\n</job_result>",
        attr(&cmd),
        clock::hhmm(now)
    )
}

/// The `<job_idle>` wrapper (61 §2.2): `command` cut and escaped as
/// [`job_result`]; `name` and `user_typed` only when present; `why` (155
/// §6.5) only when non-empty; `at` the local clock (74 §4); `text` is the
/// screen with its `cursor:` line.
#[allow(clippy::too_many_arguments)]
pub(crate) fn job_idle(
    id: &JobId,
    command: &str,
    name: Option<&str>,
    quiet: u64,
    secs: u64,
    nudge: u32,
    user_typed: Option<u64>,
    why: &str,
    text: &str,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    let cmd: String = command.chars().take(120).collect();
    let name = name.map_or_else(String::new, |n| format!(" name=\"{}\"", attr(n)));
    let typed = user_typed.map_or_else(String::new, |t| format!(" user_typed=\"{t}\""));
    let why = if why.is_empty() {
        String::new()
    } else {
        format!(" why=\"{}\"", attr(why))
    };
    format!(
        "<job_idle id=\"{id}\" command=\"{}\"{name} quiet=\"{quiet}\" secs=\"{secs}\" nudge=\"{nudge}\"{why}{typed} at=\"{}\">\n{text}\n</job_idle>",
        attr(&cmd),
        clock::hhmm(now)
    )
}

/// The `<reminder>` wrapper (14 as-built 2026-09-23): `after` is the
/// requested delay in seconds, `set_at` RFC 3339 local, `late` true when it
/// was re-armed past due after a restart, `at` the local clock when it fired
/// (74 §4); `text` is the model's message.
pub(crate) fn reminder(
    id: &str,
    after: u64,
    set_at: &str,
    late: bool,
    text: &str,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    format!(
        "<reminder id=\"{}\" after=\"{after}\" set_at=\"{}\" late=\"{late}\" at=\"{}\">\n{text}\n</reminder>",
        attr(id),
        attr(set_at),
        clock::hhmm(now)
    )
}
