impl Agents {
    /// Restore stored reminders after a restart (14 as-built 2026-09-23) —
    /// every row when `session` is `None` — or arm one taken session's
    /// ([`RearmReminders`], 139 Revision 2): rows of sessions that no longer
    /// exist go; rows of sessions owned elsewhere stay unarmed, they fire on
    /// the owner (139 Q3); the rest are re-armed by the jobs actor, which
    /// fires overdue ones at once as `late`. A `tell`: the actor admits them
    /// off its mailbox by asking back into us.
    pub(crate) async fn rearm_reminders_for(&mut self, session: Option<SessionId>) {
        let rows = match self.store.reminders().await {
            Ok(rows) => rows,
            Err(e) => return tracing::error!("stored reminders unreadable: {e:#}"),
        };
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|r| session.is_none_or(|s| s == r.session))
            .collect();
        if rows.is_empty() {
            return;
        }
        let Ok(Some(jobs)) = ActorRef::<Jobs>::lookup(JOBS_ACTOR) else {
            return tracing::error!("jobs actor not running: stored reminders not re-armed");
        };
        for r in rows {
            match self.store.session(r.session).await {
                Ok(Some(row)) if row.here => {}
                Ok(Some(_)) => continue,
                _ => {
                    let _ = self.store.delete_reminder(r.session, &r.id).await;
                    continue;
                }
            }
            // 179 D6: a paused agent's reminders wait for its un-pause
            // (`ResumeTree` re-arms them); the row stays.
            if self.paused_root(r.session).await.is_some() {
                continue;
            }
            self.display_activity.set_reminder(
                r.session,
                r.id.clone(),
                &r.message,
                r.fires_at,
            );
            let rearmed_session = r.session;
            let _ = jobs
                .tell(RearmReminder {
                    session: r.session,
                    id: r.id,
                    message: r.message,
                    set_at: r.set_at,
                    fires_at: r.fires_at,
                    seconds: r.seconds,
                })
                .await;
            self.emit_activity_changed(rearmed_session).await;
        }
    }
}

impl Agents {
    /// Settlement (47 §4.1). A finished job's result (14 §3) becomes a
    /// `<job_result>` harness input here — the *only* model-delivery path; the
    /// public `JobEvent::Finished` stays for UIs. The owner's input ticket is
    /// admitted inside `inject` before the operation is retired, so execution
    /// turns into a pending delivery with no gap; an idle session starts a new
    /// turn, a running one queues it, and a session with no live actor is
    /// resumed by `route`. `Unknown` keeps the entry and surfaces the failure;
    /// only a later `Finished` for the same id (the owner reconciling) clears it.
    async fn settle(&mut self, m: Settle) {
        match m {
            Settle::Finished { op } => self.ledger.retire_op(op),
            Settle::FinishedWithResult { op, result } => {
                // L1 (171 inv. 3): a user-cell kernel ending is the cells actor's
                // `<cell_result>`, never a `<job_result>`.
                let cell = matches!(&result, JobEvent::Finished { session, id, .. }
                    if self.cell_jobs.finished(*session, id));
                if !cell
                    && let JobEvent::Finished {
                        session,
                        id,
                        command,
                        exit,
                        secs,
                        output,
                        inline: false,
                        kind,
                        files,
                        structured,
                        ..
                    } = result
                {
                    let combined = match structured {
                        Some(val) => {
                            let json = val.to_string();
                            if output.trim().is_empty() {
                                json
                            } else if output.contains(&json) {
                                output
                            } else {
                                format!("{output}\n{json}")
                            }
                        }
                        None => output,
                    };
                    // Same cap and dir as tool results in the loop (07 §6).
                    let text = spill::cap(
                        session,
                        &format!("job-{id}"),
                        &combined,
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
                    // A job an exported task's turn started reports to that
                    // task's scope, never to a private turn (50 §6.3).
                    let scope = self.network_operation_scope(op);
                    self.inject_with_files(
                        session,
                        &format!("job {id}"),
                        text,
                        wrapped,
                        files,
                        scope,
                    )
                    .await;
                }
                // An inline result was the `shell` tool's own reply (14 §3);
                // injecting it too would hand the model the same output twice.
                self.ledger.retire_op(op);
            }
            Settle::Reminder {
                op,
                id,
                message,
                set_at,
                seconds,
                late,
            } => {
                // The owner is the ledger's, as `notice`: a reminder for a
                // retired op (its session closed) is owed to nobody.
                if let Some(session) = self.ledger.op_owner(op) {
                    self.display_activity.remove_reminder(session, &id);
                    let wrapped = reminder(
                        &id,
                        seconds,
                        &tools::reminder::local_rfc3339(set_at),
                        late,
                        &message,
                        chrono::Local::now(),
                    );
                    let scope = self.network_operation_scope(op);
                    self.inject(session, &format!("reminder {id}"), message, wrapped, scope)
                        .await;
                    if let Err(e) = self.store_for(session).delete_reminder(session, &id).await {
                        tracing::warn!(session = %session, "reminder {id} row not deleted: {e:#}");
                    }
                } else {
                    tracing::info!(%op, "reminder {id} for a retired op dropped");
                }
                self.ledger.retire_op(op);
            }
            Settle::Unknown { op, owner, failure } => {
                tracing::warn!(%op, %owner, "activity outcome unknown: {failure}");
                self.place(owner).await;
                self.ledger.unknown_op(op, owner, failure.clone());
                self.error(owner, format!("background work outcome unknown: {failure}"))
                    .await;
            }
        }
    }
}

impl Agents {
    async fn handle_settle(&mut self, m: Settle) {
        let (op, owner, unknown) = match &m {
            Settle::Finished { op }
            | Settle::FinishedWithResult { op, .. }
            | Settle::Reminder { op, .. } => (*op, None, None),
            Settle::Unknown { op, owner, failure } => (*op, Some(*owner), Some(failure.clone())),
        };
        let owner = owner.or_else(|| self.ledger.op_owner(op));
        self.settle(m).await;
        self.network_operation_settled(op, unknown.as_deref()).await;
        let display_owner = self.display_activity.retire_op(op).or(owner);
        if let Some(s) = owner {
            self.idle_check(s).await;
            self.recheck_suppressed_for(s).await;
        }
        if let Some(s) = display_owner {
            self.emit_activity_changed(s).await;
        }
    }
}

