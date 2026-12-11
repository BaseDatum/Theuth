impl Agents {
    /// Collect `start` and its ancestors up the parent chain (capped at 64 hops).
    fn display_ancestor_chain(&self, start: SessionId) -> Vec<SessionId> {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut cur = start;
        for _ in 0..64 {
            if !seen.insert(cur) {
                break;
            }
            chain.push(cur);
            let next = self
                .sessions
                .get(&cur)
                .and_then(|l| l.parent.as_ref().map(|(p, _)| *p))
                .or_else(|| {
                    self.display_activity
                        .known_parents
                        .get(&cur)
                        .map(|(p, _)| *p)
                })
                .or_else(|| {
                    self.display_activity
                        .observed_active
                        .get(&cur)
                        .map(|(p, _, _)| *p)
                });
            match next {
                Some(p) => cur = p,
                None => break,
            }
        }
        chain
    }

    /// Recompute display activity (`running` | `waiting` | `idle` and `waiting_on`) for `start`
    /// and its ancestors, publishing [`AgentEvent::SessionActivityChanged`] for each session whose
    /// display state changed. Display-only: never modifies wake or quiet-children state.
    pub(crate) async fn emit_activity_changed(&mut self, start: SessionId) {
        self.emit_activity_changed_many([start]).await;
    }

    /// Batch form of [`Self::emit_activity_changed`] for multiple sessions (deduplicates ancestors).
    pub(crate) async fn emit_activity_changed_many(
        &mut self,
        starts: impl IntoIterator<Item = SessionId>,
    ) {
        let mut start_set: HashSet<SessionId> = HashSet::new();
        let mut ordered: Vec<SessionId> = Vec::new();
        let mut seen: HashSet<SessionId> = HashSet::new();
        for s in starts {
            start_set.insert(s);
            for id in self.display_ancestor_chain(s) {
                if seen.insert(id) {
                    ordered.push(id);
                }
            }
        }
        if ordered.is_empty() {
            return;
        }
        let empty_details = HashMap::new();
        let empty_rows = HashMap::new();
        let empty_names = HashMap::new();
        let mut computed = self.view().compute_display_activity(
            &ordered,
            &empty_details,
            &empty_rows,
            &empty_names,
        );
        for sid in ordered {
            let (activity, waiting_on) = computed
                .remove(&sid)
                .unwrap_or((crate::SessionActivityState::Idle, Vec::new()));
            let next = (activity, waiting_on);
            if let Some(prev) = self.display_activity.last_emitted.get(&sid)
                && *prev == next
            {
                continue;
            }
            let first_time = !self.display_activity.last_emitted.contains_key(&sid);
            self.display_activity
                .last_emitted
                .insert(sid, next.clone());
            // Avoid emitting idle->idle noise for an untouched ancestor on first observation.
            if first_time
                && !start_set.contains(&sid)
                && next.0 == crate::SessionActivityState::Idle
                && next.1.is_empty()
            {
                continue;
            }
            self.rt
                .publish(AgentEvent::SessionActivityChanged {
                    session: sid,
                    activity: next.0,
                    waiting_on: next.1,
                })
                .await;
        }
    }

    async fn handle_reminder_event(&mut self, m: ReminderEvent) {
        let cancelled_session = match &m {
            ReminderEvent::Cancelled { session, .. } => Some(*session),
            _ => None,
        };
        let display_session = match &m {
            ReminderEvent::Set {
                session,
                id,
                message,
                fires_at,
                ..
            } => {
                self.display_activity
                    .set_reminder(*session, id.clone(), message, *fires_at);
                Some(*session)
            }
            ReminderEvent::Cancelled { session, id } | ReminderEvent::Fired { session, id } => {
                self.display_activity.remove_reminder(*session, id);
                Some(*session)
            }
        };
        let r = match m {
            ReminderEvent::Set {
                session,
                id,
                message,
                set_at,
                fires_at,
                seconds,
            } => {
                self.store_for(session)
                    .insert_reminder(&store::ReminderRow {
                        id,
                        session,
                        message,
                        set_at,
                        fires_at,
                        seconds,
                    })
                    .await
            }
            ReminderEvent::Cancelled { session, id } => {
                self.store_for(session).delete_reminder(session, &id).await
            }
            // The fired row is already deleted with its `Settle::Reminder`.
            ReminderEvent::Fired { .. } => Ok(()),
        };
        if let Err(e) = r {
            tracing::warn!("reminder row not written: {e:#}");
        }
        if let Some(session) = cancelled_session {
            self.recheck_suppressed_for(session).await;
        }
        if let Some(session) = display_session {
            self.emit_activity_changed(session).await;
        }
    }
}

impl Agents {
    /// A quiet PTY job or watched terminal wakes its session (61 §1.8): the
    /// same wrap-cap-inject path as a result. Agent PTY jobs check that the
    /// owning `Operation` is still admitted; owner/watched terminal notices
    /// carry no blocking `Activity` operation guard and deliver directly to
    /// the attached session.
    async fn notice(&mut self, m: Notice) {
        match m {
            Notice::JobIdle {
                op,
                event:
                    JobEvent::Idle {
                        session,
                        id,
                        command,
                        name,
                        quiet_secs,
                        secs,
                        nudge,
                        user_typed_secs,
                        output,
                        why,
                    },
            } => {
                if self.ledger.op_owner(op).is_none() {
                    tracing::info!(%op, "idle notice for a settled job dropped");
                    return;
                }
                // L1 (171 inv. 3): a user-cell kernel waiting on its user is no `<job_idle>`.
                if name
                    .as_deref()
                    .is_some_and(|n| n.starts_with(CELL_JOB_PREFIX))
                    || self.cell_jobs.is_cell(session, &id)
                {
                    return;
                }
                let text = spill::cap(
                    session,
                    &format!("job-{id}-idle"),
                    &output,
                    self.cfg.max_tool_output_chars,
                    &self.rt.data_dir.join("spill"),
                );
                let wrapped = job_idle(
                    &id,
                    &command,
                    name.as_deref(),
                    quiet_secs,
                    secs,
                    nudge,
                    user_typed_secs,
                    &why,
                    &text,
                    chrono::Local::now(),
                );
                let scope = self.network_operation_scope(op);
                self.inject(session, &format!("job {id}"), text, wrapped, scope)
                    .await;
            }
            Notice::TerminalIdle {
                session,
                event:
                    JobEvent::Idle {
                        id,
                        command,
                        name,
                        quiet_secs,
                        secs,
                        nudge,
                        user_typed_secs,
                        output,
                        why,
                        ..
                    },
            } => {
                if self.closing.contains(&session)
                    || (!self.sessions.contains_key(&session)
                        && !matches!(self.store.session(session).await, Ok(Some(_))))
                {
                    tracing::info!(%session, %id, "terminal idle wake for unknown or deleted session dropped");
                    return;
                }
                if name
                    .as_deref()
                    .is_some_and(|n| n.starts_with(CELL_JOB_PREFIX))
                    || self.cell_jobs.is_cell(session, &id)
                {
                    return;
                }
                let output = tools::secrets::redact(&self.redact(&output)).into_owned();
                let command = tools::secrets::redact(&self.redact(&command)).into_owned();
                let name = name.map(|n| tools::secrets::redact(&self.redact(&n)).into_owned());
                let text = spill::cap(
                    session,
                    &format!("job-{id}-idle"),
                    &output,
                    self.cfg.max_tool_output_chars,
                    &self.rt.data_dir.join("spill"),
                );
                let wrapped = job_idle(
                    &id,
                    &command,
                    name.as_deref(),
                    quiet_secs,
                    secs,
                    nudge,
                    user_typed_secs,
                    &why,
                    &text,
                    chrono::Local::now(),
                );
                self.inject(session, &format!("job {id}"), text, wrapped, None)
                    .await;
            }
            Notice::TerminalResult {
                session,
                event:
                    JobEvent::Finished {
                        id,
                        command,
                        exit,
                        secs,
                        output,
                        inline: false,
                        kind,
                        ..
                    },
            } => {
                if self.closing.contains(&session)
                    || (!self.sessions.contains_key(&session)
                        && !matches!(self.store.session(session).await, Ok(Some(_))))
                {
                    tracing::info!(%session, %id, "terminal result wake for unknown or deleted session dropped");
                    return;
                }
                let output = tools::secrets::redact(&self.redact(&output)).into_owned();
                let command = tools::secrets::redact(&self.redact(&command)).into_owned();
                let text = spill::cap(
                    session,
                    &format!("job-{id}"),
                    &output,
                    self.cfg.max_tool_output_chars,
                    &self.rt.data_dir.join("spill"),
                );
                let wrapped = job_result(
                    &id,
                    &command,
                    &exit,
                    secs,
                    &text,
                    kind,
                    chrono::Local::now(),
                );
                self.inject(session, &format!("job {id}"), text, wrapped, None)
                    .await;
            }
            _ => {}
        }
    }
}

