//! Approval requests/resolutions, settle/notice and the turn lifecycle messages.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;


/// Internal trigger: run automatic single-approval explanation after reading settings
/// (and optional group-burst debounce when `explain_mode == Group`).
struct AutoExplainApproval {
    req: ApprovalRequested,
    settings: tools::ApprovalUxSettings,
    check_group_debounce: bool,
}

/// Approvals (design doc 19 §2.1): an unanswered request shows the session
/// as `AgentState::Approval`. Also triggers plain-language explanation (design doc 239 §A).
impl Message<ApprovalRequested> for Agents {
    type Reply = ();

    async fn handle(&mut self, ev: ApprovalRequested, ctx: &mut Context<Self, Self::Reply>) {
        let session = ev.session;
        self.approvals.insert(
            session,
            (
                ev.id,
                ev.tool.clone(),
                Utc::now().timestamp_millis().max(0) as u64,
            ),
        );
        self.pending_approval_reqs.insert(ev.id, ev.clone());
        self.network_approval(session, true).await;
        self.check_peer_waits(session).await; // 155 §5.3: `blocked`
        self.emit_activity_changed(session).await;

        // Read live approval_ux settings off the mailbox so ApprovalRequested never blocks.
        let me = ctx.actor_ref().clone();
        let rt = self.rt.clone();
        let tracker = self.explain_tracker.clone();
        tokio::spawn(async move {
            let settings = crate::approval_explain::current_settings().await;
            if settings.explain_mode == tools::ApprovalExplainMode::Off {
                return;
            }
            let groupable = crate::approval_explain::is_groupable_approval(&ev, &settings)
                && settings.explain_mode == tools::ApprovalExplainMode::Group;
            if groupable {
                if settings.skip_obvious && tools::is_obvious_approval(&ev.tool, &ev.args, ev.risk)
                {
                    let out_session = ev.root_session.unwrap_or(ev.session);
                    rt.publish(crate::approval_explain::single_event(
                        ev.id,
                        out_session,
                        tools::ApprovalExplainState::Obvious,
                        None,
                        None,
                        None,
                        None,
                    ))
                    .await;
                    return;
                }
                // Short debounce: if a burst of >= min_group_size calls of the same tool & risk
                // arrives, the UI requests one group explanation instead of N individual ones.
                let wait = Duration::from_millis(settings.collect_window_ms.min(250));
                if !wait.is_zero() {
                    tokio::time::sleep(wait).await;
                }
                if tracker.lock().await.is_resolved(ev.id) {
                    return;
                }
            }
            let _ = me
                .tell(AutoExplainApproval {
                    req: ev,
                    settings,
                    check_group_debounce: groupable,
                })
                .await;
        });
    }
}

impl Message<AutoExplainApproval> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: AutoExplainApproval, _: &mut Context<Self, Self::Reply>) {
        if !self.pending_approval_reqs.contains_key(&m.req.id) {
            return;
        }
        if m.check_group_debounce {
            let bucket_root = m.req.root_session.unwrap_or(m.req.session);
            let same_bucket = self
                .pending_approval_reqs
                .values()
                .filter(|r| {
                    r.root_session.unwrap_or(r.session) == bucket_root
                        && r.tool == m.req.tool
                        && r.risk == m.req.risk
                        && crate::approval_explain::is_groupable_approval(r, &m.settings)
                })
                .count();
            if same_bucket >= m.settings.min_group_size as usize {
                return;
            }
        }
        self.spawn_single_explain(m.req, m.settings, false).await;
    }
}

impl Message<ApprovalResolved> for Agents {
    type Reply = ();

    async fn handle(&mut self, ev: ApprovalResolved, _: &mut Context<Self, Self::Reply>) {
        let removed = self.pending_approval_reqs.remove(&ev.id);
        let was_inflight = self.explain_tracker.lock().await.on_resolved(ev.id);
        if was_inflight && let Some(req) = removed {
            let out_session = req.root_session.unwrap_or(req.session);
            self.rt
                .publish(crate::approval_explain::single_event(
                    ev.id,
                    out_session,
                    tools::ApprovalExplainState::Cancelled,
                    None,
                    None,
                    None,
                    None,
                ))
                .await;
        }
        let sessions: Vec<SessionId> = self
            .approvals
            .iter()
            .filter(|(_, (id, ..))| *id == ev.id)
            .map(|(s, _)| *s)
            .collect();
        self.approvals.retain(|_, (id, ..)| *id != ev.id);
        for s in sessions {
            self.network_approval(s, false).await;
            self.check_peer_waits(s).await; // 155 §5.3: `blocked` ended
            self.emit_activity_changed(s).await;
        }
    }
}

impl Message<crate::ExplainApprovals> for Agents {
    type Reply = bool;

    async fn handle(
        &mut self,
        m: crate::ExplainApprovals,
        _: &mut Context<Self, Self::Reply>,
    ) -> bool {
        let req = m.0;
        if req.approval_ids.is_empty() {
            return false;
        }
        // Populate any missing ids from the Approval actor (covers reconnects or races).
        if req
            .approval_ids
            .iter()
            .any(|id| !self.pending_approval_reqs.contains_key(id))
            && let Ok(Some(approval)) = ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR)
            && let Ok(pending) = approval.ask(tools::PendingApprovals).await
        {
            for p in pending {
                self.pending_approval_reqs.entry(p.id).or_insert(p);
            }
        }
        let matched: Vec<ApprovalRequested> = req
            .approval_ids
            .iter()
            .filter_map(|id| self.pending_approval_reqs.get(id).cloned())
            .collect();
        if matched.is_empty() {
            return false;
        }

        let settings = crate::approval_explain::current_settings().await;
        if !req.force && settings.explain_mode == tools::ApprovalExplainMode::Off {
            return false;
        }

        match req.mode {
            crate::ExplainRequestMode::Each => {
                for item in matched {
                    self.spawn_single_explain(item, settings.clone(), req.force)
                        .await;
                }
                true
            }
            crate::ExplainRequestMode::Group => {
                let first = &matched[0];
                let group_id = req
                    .group_id
                    .unwrap_or_else(|| format!("group:{}:{}", first.session, first.id.0));
                let ctx = self
                    .explain_context(first.session, first.root_session)
                    .await;
                let target = self.explain_target(first.session, first.root_session).await;
                let rt = self.rt.clone();
                let tracker = self.explain_tracker.clone();
                let force = req.force;
                tokio::spawn(async move {
                    crate::approval_explain::execute_group_explain(
                        group_id,
                        matched,
                        ctx,
                        settings,
                        force,
                        tracker,
                        move |system, user, budget, max_tokens, cancel| async move {
                            let actor = target?;
                            match actor
                                .ask(crate::approval_explain::ExplainSideCall {
                                    system,
                                    user,
                                    budget,
                                    max_tokens,
                                    cancel,
                                })
                                .await
                            {
                                Ok(reply) => Ok(reply.text),
                                Err(e) => Err(e.to_string()),
                            }
                        },
                        move |ev| {
                            let rt = rt.clone();
                            async move {
                                rt.publish(ev).await;
                            }
                        },
                    )
                    .await;
                });
                true
            }
        }
    }
}

impl Message<ActivityRegistered> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: ActivityRegistered, ctx: &mut Context<Self, Self::Reply>) {
        self.self_ref = Some(ctx.actor_ref().clone());
        self.ledger.certify();
        self.rearm_reminders_for(None).await;
        self.rebuild_peer_waits().await; // 155 §5.4
        // 146 D5: one `open_turns(Here)` for the whole pass.
        let open = self.open_here().await;
        // 179 D8: paused agents' trees were held at construction (from the
        // agent files), before the reminders above re-armed.
        // 109 §4.6 step 10, in this order: no `ResumeTurn` before the reaper.
        let (reaped, reaped_sessions) =
            crate::durability::jobs::reap_jobs_in_boot(&self.store, &open).await;
        if reaped != crate::durability::jobs::ReapReport::default() {
            tracing::info!("109: reaper: {reaped:?}");
        }
        self.rebuild_waits(&open).await;
        // 146 D9: one list, one pass — an ACP child's open turn (it owed a
        // prompt when the engine died) is the respawn's, a native one the
        // resume's.
        #[cfg(not(target_os = "ios"))]
        let (acp_open, native) = self.split_acp_turns(&open).await;
        #[cfg(target_os = "ios")]
        let (acp_open, native) = (Vec::new(), open.clone());
        let (_acp_open, native) = self.unpaused_turns(acp_open, native).await;
        if self.rt.is_paused_all() {
            let owner_native: Vec<_> = native
                .iter()
                .copied()
                .filter(|(session, _, _)| self.rt.is_owner_driven(*session))
                .collect();
            let owner_acp: Vec<_> = _acp_open
                .into_iter()
                .filter(|row| self.rt.is_owner_driven(row.1))
                .collect();
            tracing::info!(
                native_open = native.len(),
                owner_native = owner_native.len(),
                owner_acp = owner_acp.len(),
                "pause_all: engine booted paused; resuming persisted owner-driven open turns and deferring non-owner boot cleanup until resume"
            );
            if !owner_native.is_empty() {
                self.resume_scan(&owner_native).await;
            }
            #[cfg(not(target_os = "ios"))]
            if !owner_acp.is_empty() {
                let resuming = match self.cfg.durability.resume {
                    crate::durability::ResumeMode::Auto => owner_native.len() as u32,
                    _ => 0,
                };
                self.respawn_acp_children(resuming, owner_acp).await;
            }
            self.pause_all_boot_pending = true;
            self.mark_observed_lost().await;
            // Deliver spared child results belonging to persisted owner-driven trees only.
            self.deliver_spared_results(&open).await;
            return;
        }
        // Trees recorded in `pause_all_resume_trees` (un-paused while global pause_all was ON,
        // left over across a crash mid-release) are resumed once by `deliver_pause_all_leftovers`
        // below; exclude them from the normal boot `resume_scan`/`respawn_acp_children` pass so
        // an unpaused boot never resumes them a second time.
        let (_acp_open, native) = if self.pause_all_resume_trees.is_empty() {
            (_acp_open, native)
        } else {
            let mut keep_acp = Vec::with_capacity(_acp_open.len());
            for row in _acp_open {
                if !self.is_in_pause_all_resume_trees(row.1).await {
                    keep_acp.push(row);
                }
            }
            let mut keep_native = Vec::with_capacity(native.len());
            for row in native {
                if !self.is_in_pause_all_resume_trees(row.0).await {
                    keep_native.push(row);
                }
            }
            (keep_acp, keep_native)
        };
        self.resume_scan(&native).await;
        #[cfg(not(target_os = "ios"))]
        {
            let resuming = match self.cfg.durability.resume {
                crate::durability::ResumeMode::Auto => native.len() as u32,
                _ => 0,
            };
            self.respawn_acp_children(resuming, _acp_open).await; // 109 W4 §7.3, 146 D1–D4, D9
        }
        // 141 §7.8: watch-only children of a harness that did not come back.
        self.mark_observed_lost().await;
        // 109 §7.2: the spared child results, after the open turns are queued.
        self.deliver_spared_results(&open).await;
        // Deliver any leftover queued owner inputs / held wakes / deferred tree resumes persisted
        // before a crash mid-release (gate saved unpaused before delivery finished), then remove
        // the files.
        if !self.pause_all_queued.is_empty()
            || !self.pause_all_held_persisted.is_empty()
            || !self.pause_all_held.is_empty()
            || !self.pause_all_resume_trees.is_empty()
            || self.pause_all_leftover_files_exist()
        {
            self.deliver_pause_all_leftovers().await;
        }
        // Quiet children: reconcile idle children whose suppressed final was
        // lost across restart, leaving an open `child_result` wait.
        self.reconcile_suppressed_child_waits(&open, &reaped_sessions)
            .await;
    }
}

/// Activity admission (47 §4.1): the entry is recorded, then the reply.
/// Awaits only the store for an owner no actor registered (never a tools
/// actor, so no deadlock with the registry's barrier).
impl Message<Admit> for Agents {
    type Reply = Admission;

    async fn handle(&mut self, Admit(op): Admit, _: &mut Context<Self, Self::Reply>) -> Admission {
        self.place(op.owner).await;
        self.ledger.admit_op(&op);
        // Bind the work to the owner's active request scope before it runs (50 §6.3).
        self.network_operation_admitted(&op).await;
        if self.display_activity.admit_op(&op) {
            self.emit_activity_changed(op.owner).await;
        }
        Admission::Admitted
    }
}

impl Message<Settle> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: Settle, _: &mut Context<Self, Self::Reply>) {
        self.handle_settle(m).await;
    }
}

impl Message<Notice> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: Notice, _: &mut Context<Self, Self::Reply>) {
        self.notice(m).await;
    }
}

impl Message<TurnEntered> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: TurnEntered, _: &mut Context<Self, Self::Reply>) {
        // Do not clear `pending_final` here: ACP continuation turns
        // (`HARNESS_CONTINUED`) emit `TurnEntered(Some)` then return early
        // without delivering. While a turn is running `ledger.is_idle` is
        // false, so settle/backstop cannot fire; `pending_final` is cleared
        // only when a new-task input is consumed (`InputConsumed`) or when a
        // turn delivers/re-suppresses in `hand_off`.
        self.ledger.entered(m);
    }
}

impl Message<InputConsumed> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: InputConsumed, _: &mut Context<Self, Self::Reply>) {
        if let Some(d) = self.child_delivery.get_mut(&m.session) {
            d.on_input_consumed(m.id);
        }
        self.ledger.consumed(m);
        // A scope's input opened / joined this turn: the turn is the scope's (50 §6.3).
        self.network_input_consumed(&m).await;
    }
}

impl Message<InputDropped> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: InputDropped, _: &mut Context<Self, Self::Reply>) {
        if let Some(d) = self.child_delivery.get_mut(&m.session) {
            d.clear_new_task_ticket(m.ticket.id);
        }
        self.ledger.release(m.session, m.ticket);
        self.network_input_dropped(m.ticket).await;
        self.idle_check(m.session).await;
        self.recheck_suppressed_for(m.session).await;
    }
}

impl Message<TurnReturned> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: TurnReturned, _: &mut Context<Self, Self::Reply>) {
        let session = m.session;
        self.ledger.returned(m);
        self.idle_check(session).await;
        self.recheck_suppressed_for(session).await;
    }
}

impl Message<SessionUnknown> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: SessionUnknown, _: &mut Context<Self, Self::Reply>) {
        tracing::warn!(session = %m.session, "session activity unknown: {}", m.failure);
        let session = m.session;
        let message = format!(
            "work under this session cannot be proven stopped: {}",
            m.failure
        );
        self.ledger.session_unknown(m);
        self.error(session, message).await;
    }
}

/// The one decision (47 §4.3), entirely synchronous: supervisor-owned
/// evidence (approvals, peer waiters, event-projected running descendants)
/// plus the ledger, then the commit inside `Ledger::decide`. Never queries
/// an actor or the store.
impl Message<DecideYield> for Agents {
    type Reply = YieldDecision;

    async fn handle(
        &mut self,
        m: DecideYield,
        _: &mut Context<Self, Self::Reply>,
    ) -> YieldDecision {
        let blocked = self.ledger.subtree(m.session).into_iter().any(|d| {
            self.approvals.contains_key(&d)
                || self.waits.values().any(|w| w.session == d)
                || (d != m.session && self.running.contains(&d))
        });
        self.ledger.decide(&m, blocked)
    }
}

impl Message<GetTodos> for Agents {
    type Reply = Result<crate::todo::TodoSnapshot, String>;

    async fn handle(&mut self, m: GetTodos, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.store_for(m.session)
            .todos(m.session)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}
