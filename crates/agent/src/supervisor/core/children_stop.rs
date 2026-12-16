impl Agents {
    /// Whether `root` has `PeerScope::Owner` (in memory or persisted in its store).
    async fn is_owner_root_scope(&self, root: SessionId) -> bool {
        if self
            .communication
            .0
            .read()
            .state(Some(root))
            .is_ok_and(|st| st.scope == PeerScope::Owner)
        {
            return true;
        }
        self.store_for(root)
            .root_scope(root)
            .await
            .ok()
            .flatten()
            .is_some_and(|(scope, _)| scope == PeerScope::Owner)
    }

    /// Whether `row` is an owner chat (`parent == None`, `desk == None`, `PeerScope::Owner`).
    async fn is_owner_chat(&self, row: &SessionSummary) -> bool {
        row.parent.is_none() && row.desk.is_none() && self.is_owner_root_scope(row.id).await
    }

    /// Resolve `to` for [`StopChild`]:
    /// - Every caller may stop its own direct children (existing rule).
    /// - The ROOT `theuth` desk (`parent == None`, `desk == Some("theuth")`) may stop any
    ///   descendant in its tree (by name or `session:<uuid>`) and out-of-tree durable subagents
    ///   on this engine by `session:<uuid>` (such as orphaned subagents whose parent stream or
    ///   root ended), but is refused for owner chats (`parent == None`, `desk == None`,
    ///   `PeerScope::Owner`) and other root desks (`parent == None`, `desk.is_some()`).
    /// - An owner chat (`parent == None`, `desk == None`, `PeerScope::Owner`) may stop any
    ///   descendant in its own tree (by name or `session:<uuid>`).
    /// - Every other caller (non-root desks such as `ops`, desk streams, subagents, non-owner
    ///   chats) keeps the direct-parent rule and gets the exact same error as before.
    async fn resolve_stop_target(
        &self,
        caller: SessionId,
        to: &str,
    ) -> Result<(SessionId, String), String> {
        if let Ok(direct) = self.resolve_child(caller, to).await {
            return Ok(direct);
        }
        let not_child = || format!("{to} is not one of your children");
        let store = self.store_for(caller);
        let caller_row = store.session(caller).await.ok().flatten();
        let is_root_theuth = caller_row
            .as_ref()
            .is_some_and(|r| r.parent.is_none() && r.desk.as_deref() == Some("theuth"));
        let is_owner_chat = match caller_row.as_ref() {
            Some(row) => self.is_owner_chat(row).await,
            None => false,
        };
        if !is_root_theuth && !is_owner_chat {
            return Err(not_child());
        }

        let descendants = store.descendants(caller).await.unwrap_or_default();
        if let Some(id) = to.strip_prefix("session:") {
            let target: SessionId = id.parse().map_err(|_| not_child())?;
            if target == caller {
                return Err(not_child());
            }
            if let Some((_, row)) = descendants.iter().find(|(_, r)| r.id == target) {
                return Ok((
                    target,
                    row.name.clone().unwrap_or_else(|| target.to_string()),
                ));
            }
            if is_root_theuth && let Some(row) = self.store.session(target).await.ok().flatten() {
                if self.is_owner_chat(&row).await {
                    return Err(format!(
                        "cannot stop {to}: root `theuth` desk may not stop an owner chat"
                    ));
                }
                if row.parent.is_none()
                    && let Some(desk) = row.desk.as_deref()
                {
                    return Err(format!(
                        "cannot stop {to}: root `theuth` desk may not stop another root desk (`{desk}`)"
                    ));
                }
                return Ok((target, row.name.unwrap_or_else(|| target.to_string())));
            }
            return Err(not_child());
        }

        let mut matches = descendants
            .iter()
            .filter(|(_, r)| r.name.as_deref() == Some(to));
        match (matches.next(), matches.next()) {
            (Some((_, row)), None) => Ok((row.id, to.to_owned())),
            (Some(_), Some(_)) => Err(format!(
                "multiple descendants are named `{to}`; pass canonical `session:<uuid>`"
            )),
            (None, _) => Err(not_child()),
        }
    }

    /// [`StopChild`].
    pub(crate) async fn stop_child(&mut self, m: StopChild) -> Result<StopChildReceipt, String> {
        let (child, _resolved_name) = self.resolve_stop_target(m.caller, &m.to).await?;
        let store_hint = if self.private_member.contains_key(&m.caller) {
            m.caller
        } else {
            child
        };
        self.stop_session_subtree(
            child,
            store_hint,
            Some(m.caller),
            m.force,
            m.kill_jobs,
            true,
        )
        .await
        .map_err(|_| format!("{} is not one of your children", m.to))
    }

    /// [`OwnerStopSubagent`]: owner-authorized stop of any session (and its descendants).
    pub(crate) async fn owner_stop_subagent(
        &mut self,
        m: OwnerStopSubagent,
    ) -> Result<StopChildReceipt, String> {
        self.stop_session_subtree(m.session, m.session, None, m.force, m.kill_jobs, true)
            .await
    }

    /// Core subtree stop shared by [`Self::stop_child`], [`Self::owner_stop_subagent`],
    /// and [`Self::reap_idle_children`].
    ///
    /// When `unload_idle` is `true`, targets in the subtree that are already idle (not
    /// running and not queued) are also unloaded from `self.sessions` after cleanup so
    /// stopped idle subagents leave the live subagent board. Active targets with
    /// `force == false` remain loaded so their cancelled `TurnFinished` lands cleanly.
    async fn stop_session_subtree(
        &mut self,
        child: SessionId,
        store_hint: SessionId,
        caller_for_quiet: Option<SessionId>,
        force: bool,
        kill_jobs: bool,
        unload_idle: bool,
    ) -> Result<StopChildReceipt, String> {
        let store = self.store_for(store_hint);
        let child_row = store
            .session(child)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| format!("session:{child} not found"))?;
        let child_addr = format!("session:{child}");

        // Watch-only observed child whose harness does not support per-child cancel.
        if let Some(obs) = &child_row.observed
            && !obs.can_cancel
        {
            return Ok(StopChildReceipt {
                child: child_addr,
                name: child_row.name,
                status: StopChildStatus::ObservedUnsupported,
                force,
                descendants_stopped: 0,
                jobs_killed: false,
            });
        }

        let tree = store.descendants(child).await.unwrap_or_default();
        let observed_descendants: Vec<SessionSummary> = tree
            .iter()
            .filter(|(_, s)| s.observed.as_ref().is_some_and(|o| o.can_cancel))
            .map(|(_, s)| s.clone())
            .collect();
        let targets: Vec<SessionId> = std::iter::once(child)
            .chain(tree.into_iter().map(|(_, s)| s.id))
            .collect();

        let child_was_queued = self.queued.contains_key(&child);
        #[cfg(not(target_os = "ios"))]
        let child_is_remote_acp = match self.live(child) {
            Some(LiveActor::Acp(a)) => a.ask(crate::acp_child::IsRemote).await.unwrap_or(false),
            _ => false,
        };
        #[cfg(target_os = "ios")]
        let child_is_remote_acp = false;

        let mut quiet = targets.clone();
        if let Some(caller) = caller_for_quiet {
            quiet.push(caller);
        }

        let mut child_stopped = false;
        let mut descendants_stopped = 0usize;
        let mut idle_to_unload: Vec<SessionId> = Vec::new();

        for &id in &targets {
            self.ledger.bump(id);
            if self.queued.contains_key(&id) {
                self.drop_queued_quiet(id, &quiet).await;
                if id != child {
                    descendants_stopped += 1;
                }
                continue;
            }
            if let Some(actor) = self.live(id).cloned() {
                let active = self.running.contains(&id)
                    || self.child_turns.contains_key(&id)
                    || actor.is_running().await;

                #[cfg(not(target_os = "ios"))]
                let local_acp = match &actor {
                    LiveActor::Acp(a) => {
                        let remote = if id == child {
                            child_is_remote_acp
                        } else {
                            a.ask(crate::acp_child::IsRemote).await.unwrap_or(false)
                        };
                        (!remote).then_some(a.clone())
                    }
                    LiveActor::Native(_) => None,
                };

                #[cfg(not(target_os = "ios"))]
                if force && let Some(a) = local_acp {
                    if active {
                        self.stopped_by_parent.insert(id);
                    }
                    let _ = a.tell(crate::acp_child::ClearQueue).await;
                    let _ = a.tell(crate::acp_child::Shutdown).await;
                    if id == child {
                        child_stopped = true;
                    } else {
                        descendants_stopped += 1;
                    }
                    continue;
                }

                if active {
                    self.stopped_by_parent.insert(id);
                    if id == child {
                        child_stopped = true;
                    } else {
                        descendants_stopped += 1;
                    }
                } else if unload_idle {
                    idle_to_unload.push(id);
                }
                actor.tell_cancel_drain(None).await;
            }
        }

        if child_row.observed.as_ref().is_some_and(|o| o.can_cancel) && self.live(child).is_none() {
            self.cancel_observed(child_row.clone()).await;
            child_stopped = true;
        }
        for row in observed_descendants {
            self.cancel_observed(row).await;
            descendants_stopped += 1;
        }

        let target_addrs: Vec<String> = targets.iter().map(|id| format!("session:{id}")).collect();
        self.expire_waits("cancelled", |w| {
            targets.contains(&w.session) || target_addrs.iter().any(|a| a == &w.to)
        });
        self.bound.retain(|(s, _), _| !targets.contains(s));
        // Quiet children (N2): clear per-child delivery state (suppressed
        // count/tail, pending candidate, last_delivered) on stop while keeping
        // any spawn-time `progress: true` opt-in if the parent revives it later.
        for &id in &targets {
            if let Some(d) = self.child_delivery.get_mut(&id) {
                d.reset_all();
                if !d.progress {
                    self.child_delivery.remove(&id);
                }
            }
        }
        child_waits::child_gone(self, &targets, "was stopped", &quiet).await;
        self.clear_peer_waits_for(&targets).await;

        if kill_jobs
            && let Ok(Some(jobs)) = ActorRef::<tools::jobs::Jobs>::lookup(tools::jobs::JOBS_ACTOR)
        {
            for &id in &targets {
                if let Err(e) = jobs.ask(tools::jobs::KillSession { session: id }).await {
                    tracing::warn!(session = %id, "stop_subagent: KillSession: {e}");
                }
                let _ = jobs.tell(tools::CancelReminders { session: id }).await;
            }
        }

        for id in idle_to_unload {
            self.unload_session_only(id).await;
        }

        for &id in &targets {
            self.display_activity.mark_stopped(id, kill_jobs);
            let _ = self.store_for(id).mark_stopped_if_unset(id).await;
        }
        // Emit leaves-first so descendants and child report `idle` and propagate up to the parent.
        self.emit_activity_changed_many(targets.iter().rev().copied())
            .await;

        let status = if child_was_queued {
            StopChildStatus::QueuedDropped
        } else if child_is_remote_acp && child_stopped {
            StopChildStatus::StopRequestedRemote
        } else if child_stopped || descendants_stopped > 0 {
            StopChildStatus::Stopped
        } else {
            StopChildStatus::AlreadyIdle
        };

        Ok(StopChildReceipt {
            child: child_addr,
            name: child_row.name,
            status,
            force,
            descendants_stopped,
            jobs_killed: kill_jobs,
        })
    }

    /// Whether `id` is currently idle for reaping purposes:
    /// no running turn, no queued spawn, no pending tool operation, no pending approval,
    /// no live wait (`send_message` reply wait or `wait_peer`), and no active observed state.
    async fn is_session_idle_for_reap(&self, id: SessionId, row: Option<&SessionSummary>) -> bool {
        if self.running.contains(&id)
            || self.child_turns.contains_key(&id)
            || self.queued.contains_key(&id)
            || self.approvals.contains_key(&id)
            || !self.ledger.operations_of(id).is_empty()
            || self.waits.values().any(|w| w.session == id)
            || self.activity.waits.keys().any(|(caller, _)| *caller == id)
        {
            return false;
        }
        if let Some(obs) = row.and_then(|r| r.observed.as_ref())
            && matches!(
                obs.state,
                crate::ObservedState::Running | crate::ObservedState::RequiresAction
            )
        {
            return false;
        }
        if let Some(actor) = self.live(id).cloned()
            && actor.is_running().await
        {
            return false;
        }
        true
    }

    /// Reap every IDLE direct subagent child (and its descendants) of `parent` when `parent`
    /// ends (stopped/unloaded or archived/closed).
    ///
    /// A direct child is reaped iff it AND every descendant in its subtree satisfies
    /// [`Self::is_session_idle_for_reap`] (no running turn, no pending tool/approval, no live
    /// wait). Reaped subtrees are stopped the same way `stop_child` stops them (with
    /// `kill_jobs = true`) and unloaded from `self.sessions` so they leave the subagent board.
    ///
    /// **Busy-child policy**: a busy child (or a child with a busy descendant) is NOT reaped
    /// and is left alone (it is not auto-reaped when it next goes idle). This preserves
    /// continuing children of archived desk streams that park/reparent/flush results on
    /// completion; any lingering child can still be stopped later by the owner (`subagent_stop`)
    /// or the root `theuth` desk (`stop_subagent`).
    pub(crate) async fn reap_idle_children(&mut self, parent: SessionId) -> Vec<SessionId> {
        let store = self.store_for(parent).clone();
        let all_desc = store.descendants(parent).await.unwrap_or_default();
        let mut direct_children: Vec<(SessionId, Option<SessionSummary>)> = all_desc
            .iter()
            .filter(|(depth, row)| *depth == 1 && row.kind != SessionKind::Stream)
            .map(|(_, row)| (row.id, Some(row.clone())))
            .collect();
        let mut seen: HashSet<SessionId> = direct_children.iter().map(|(id, _)| *id).collect();
        for (&id, live) in &self.sessions {
            if live.kind != SessionKind::Stream
                && live.parent.as_ref().is_some_and(|(p, _)| *p == parent)
                && seen.insert(id)
            {
                let row = store.session(id).await.ok().flatten();
                direct_children.push((id, row));
            }
        }

        let jobs_alive = ActorRef::<tools::jobs::Jobs>::lookup(tools::jobs::JOBS_ACTOR)
            .ok()
            .flatten()
            .is_some();

        let mut reaped = Vec::new();
        for (child, child_row) in direct_children {
            let sub_rows = store.descendants(child).await.unwrap_or_default();
            let mut subtree: Vec<(SessionId, Option<SessionSummary>)> =
                Vec::with_capacity(1 + sub_rows.len());
            subtree.push((child, child_row));
            for (_, row) in sub_rows {
                subtree.push((row.id, Some(row)));
            }

            let has_reapable_state = jobs_alive
                || subtree.iter().any(|(id, row)| {
                    self.sessions.contains_key(id)
                        || self.queued.contains_key(id)
                        || self.waits.values().any(|w| w.session == *id)
                        || self.activity.waits.keys().any(|(c, _)| c == id)
                        || row
                            .as_ref()
                            .and_then(|r| r.observed.as_ref())
                            .is_some_and(|o| o.can_cancel)
                });
            if !has_reapable_state {
                continue;
            }

            let mut all_idle = true;
            for (id, row) in &subtree {
                if !self.is_session_idle_for_reap(*id, row.as_ref()).await {
                    all_idle = false;
                    break;
                }
            }
            if !all_idle {
                continue;
            }

            if self
                .stop_session_subtree(child, parent, Some(parent), false, true, true)
                .await
                .is_ok()
            {
                reaped.push(child);
            }
        }
        reaped
    }
}

