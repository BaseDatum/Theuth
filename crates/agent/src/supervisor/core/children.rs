impl Agents {
    /// 183 Z3-R3: `session`, or an ancestor, is a contact's inbox.
    pub(crate) fn under_inbox(&self, session: SessionId) -> bool {
        let mut cur = session;
        for _ in 0..64 {
            if self.network.is_inbox(cur) {
                return true;
            }
            match self.sessions.get(&cur).and_then(|l| l.parent.as_ref()) {
                Some((parent, _)) => cur = *parent,
                None => return false,
            }
        }
        false
    }

    /// [`IdentitySource::identity`] over `session`'s lineage; `None` without a
    /// source or for a session of theuth's. 125 §5.1: an advisor session
    /// speaks as the advisor, whatever the roster says.
    pub(crate) async fn identity_of(&self, session: SessionId) -> Option<String> {
        if self.advisors.contains(&session) {
            return Some(crate::advisor::identity::identity(
                &self.rt.data_dir,
                self.advisor_cfg.max_notes_per_update,
            ));
        }
        // 183 §7.6: a contact's inbox speaks as the exported agent — also after a restart,
        // before the contact writes again and before the roster's source joins (Z3-R3: the
        // persona of its last admission is kept with the inbox).
        if let Some(persona) = self.network.inbox_persona(session) {
            return persona.identity.clone();
        }
        if let Ok(Some(identity)) = self.store.a2a_inbox_identity(session).await {
            return identity;
        }
        let source = self.identity.as_ref()?;
        // 238: any parallel stream (`SessionKind::Stream`) speaks with stream 0's exact identity
        // so the system prompt prefix stays byte-identical (for both desk streams and user-forked
        // streams).
        if let Ok(Some(row)) = self.store_for(session).session(session).await
            && row.kind == SessionKind::Stream
            && let Some(root) = row.stream_of
        {
            return source.identity(&[root]).await;
        }
        let lineage = self.lineage_of(session).await;
        source.identity(&lineage).await
    }

    /// `[session, parent, …, root]` from live actors, falling back to the store
    /// so post-restart sessions still resolve their full ancestry.
    pub(crate) async fn lineage_of(&self, session: SessionId) -> Vec<SessionId> {
        let mut lineage = vec![session];
        let mut cur = session;
        while let Some((parent, _)) = self.sessions.get(&cur).and_then(|l| l.parent.as_ref()) {
            if lineage.contains(parent) {
                break;
            }
            lineage.push(*parent);
            cur = *parent;
        }
        if let Ok(stored) = self.store_for(session).lineage(cur).await {
            for sid in stored.chain {
                if !lineage.contains(&sid) {
                    lineage.push(sid);
                }
            }
        }
        lineage
    }

    /// Whether `id` currently has live in-flight work on this engine: a live actor with
    /// a running turn, active child turn, queued spawn, pending approval, or active peer
    /// wait, or an ACP child whose boot respawn is pending or in flight.
    fn child_in_flight(&self, id: SessionId) -> bool {
        let live_actor = self.sessions.get(&id).is_some_and(|l| l.actor.is_alive());
        let active = live_actor
            && (self.running.contains(&id)
                || self.child_turns.contains_key(&id)
                || self.queued.contains_key(&id)
                || self.approvals.contains_key(&id)
                || self.waits.values().any(|w| w.session == id));
        #[cfg(not(target_os = "ios"))]
        let boot_respawn = self.boot.as_ref().is_some_and(|b| b.contains(id));
        #[cfg(target_os = "ios")]
        let boot_respawn = false;
        active || boot_respawn
    }

    /// All currently live (unfinished) non-stream subagent child sessions on this engine,
    /// each tagged with its direct `parent` and ancestry `lineage` so the limit gate can
    /// enforce both per-session (`max_live_children`) and agent-wide (`max_live_children_agent`) caps.
    pub(crate) async fn all_live_children(&self, parent_hint: SessionId) -> Vec<LiveChildInfo> {
        self.all_live_children_opt(Some(parent_hint)).await
    }

    async fn all_live_children_opt(&self, parent_hint: Option<SessionId>) -> Vec<LiveChildInfo> {
        let mut raw: Vec<(SessionId, SessionId, Option<String>)> = Vec::new();
        let mut seen: HashSet<SessionId> = HashSet::new();
        for (&id, l) in &self.sessions {
            let Some((p, ref name)) = l.parent else {
                continue;
            };
            if l.kind == SessionKind::Stream {
                continue;
            }
            if !l.actor.is_alive() {
                continue;
            }
            let unfinished = self.running.contains(&id)
                || self.child_turns.contains_key(&id)
                || self.queued.contains_key(&id)
                || self.approvals.contains_key(&id)
                || self.waits.values().any(|w| w.session == id);
            if unfinished && seen.insert(id) {
                raw.push((id, p, Some(name.clone())));
            }
        }
        // Check both the primary store and parent_hint's store (for private sessions),
        // counting a stored `child_result` wait only when its target is in flight on
        // this engine (ignoring stale rows left across restart or spared delivery).
        let primary = self.store.child_waits(crate::store::Scope::Here).await;
        let extra = match parent_hint {
            Some(hint) => {
                let hint_store = self.store_for(hint);
                if std::ptr::eq(&self.store, hint_store) {
                    None
                } else {
                    Some(hint_store.child_waits(crate::store::Scope::Here).await)
                }
            }
            None => None,
        };
        for waits in [primary].into_iter().chain(extra).flatten() {
            for w in waits {
                if let Ok(child) = w.target.parse::<SessionId>()
                    && !self
                        .sessions
                        .get(&child)
                        .is_some_and(|l| l.kind == SessionKind::Stream)
                    && self.child_in_flight(child)
                    && seen.insert(child)
                {
                    let name = self
                        .sessions
                        .get(&child)
                        .and_then(|l| l.parent.as_ref().map(|(_, n)| n.clone()));
                    raw.push((child, w.session, name));
                }
            }
        }
        let mut live: Vec<LiveChildInfo> = Vec::with_capacity(raw.len());
        for (session, parent, name) in raw {
            let mut lineage = self.lineage_of(parent).await;
            if !lineage.contains(&session) {
                lineage.insert(0, session);
            }
            live.push(LiveChildInfo {
                session,
                parent,
                name,
                lineage,
            });
        }
        live.sort_by_key(|a| a.session.0);
        live
    }
}

impl Agents {
    /// A queued child's first turn got its permit ([`StartChildTurn`]): the
    /// scope it runs under, if a request scope owns the child (its input is
    /// registered as that scope's work, 50 §6.3). `Err` when the scope was
    /// cancelled while it waited: the ticket is released, the `child:<id>`
    /// work settled, and nothing is routed.
    async fn claim_child_turn(
        &mut self,
        child: SessionId,
        ticket: InputTicket,
    ) -> Result<Option<Uuid>, ()> {
        let Some(&OwnedChild { scope, cancelled }) = self.owned_children.get(&child) else {
            return Ok(None);
        };
        if cancelled || !self.network_input_queued(scope, ticket).await {
            self.owned_children.remove(&child);
            self.ledger.release(child, ticket);
            self.network_settle_work(scope, &format!("child:{child}"))
                .await;
            self.recheck_suppressed_for(child).await;
            return Err(());
        }
        Ok(Some(scope))
    }

    /// Disable follow-through for `subtree` (`None` = everything) after the
    /// policy barrier moved (50 §2.2, §8): accepted-unconsumed input is
    /// suppressed durably, live runners drop their queued peer inputs,
    /// affected waits expire with `communication_disabled`, and the network
    /// module is told. Suppressed input never revives on re-enable.
    async fn revoke(&mut self, subtree: Option<SessionId>) {
        const REASON: &str = tools::communication::DISABLED;
        match self.store.suppress_exchanges(subtree, REASON).await {
            Ok(receipts) => {
                for r in &receipts {
                    self.peer_changed(r).await;
                }
            }
            Err(e) => tracing::error!("suppress_exchanges: {e:#}"),
        }
        // Live runners in the subtree (the ledger mirrors the same parent links).
        let affected: Vec<SessionId> = match subtree {
            None => self.sessions.keys().copied().collect(),
            Some(root) => self.ledger.subtree(root),
        };
        for s in affected {
            if let Some(LiveActor::Native(a)) = self.live(s) {
                let _ = a.tell(SuppressPeerInputs).await;
            }
        }
        let expired = self.expire_waits(REASON, |w| !w.generation.live());
        self.emit_activity_changed_many(expired).await;
        self.expire_blocking_waits(REASON, |w| !w.generation.live());
        self.network_revoked(subtree, REASON).await;
    }

    /// A child's turn ended: hand its result on through the same durable
    /// intake as any peer message (50 §7), then release the child. The turn
    /// bound to an awaited request answers exactly that request first, to
    /// whichever session asked (`reply:<turn>`, 50 §5.3); the parent gets
    /// the result as uncorrelated input from `session:<child>`
    /// (`result:<turn>`) unless it already took it as that reply. Both keys
    /// are durable dedup keys, so a repeated finish for the same turn never
    /// injects twice, across restarts too. Off routes deliver nothing while
    /// the transcript stays inspectable. The text is this turn's own final
    /// result ([`PeerTurnFinished`]); a missing one is an error, never
    /// another turn's text. A child a request scope owns (50 §6.3) hands
    /// its result off as that scope's input — or, once the scope was
    /// cancelled, records it `failed` and wakes nobody — and its `child:<id>`
    /// work settles only here, after the child left the ledger, so the task
    /// never completes or cancels while the child could still act. The
    /// child stays counted in the ledger until this ran
    /// (`Ledger::handed_off`), and the parent's ticket is admitted inside
    /// `enqueue_peer` before the child is released (47 §3.2).
    /// Whether `child` still has pending work that will wake it when a turn finishes:
    /// - ledger activity under `child`'s subtree (`child_pending_activity`):
    ///   live queued inputs (`pending`), busy descendants, or running non-PTY
    ///   operations owned by `child`'s subtree (pipe `shell()` jobs, commands,
    ///   tool invocations, pending `remind_me_in` reminders). Excludes long-lived
    ///   interactive PTY jobs (`Kind::Pty`), unknown sessions/ops, and ops with
    ///   unknown owners;
    /// - any descendant in `self.running` or any registered `wait_peer` wait held
    ///   by `child`'s subtree;
    /// - any persisted reminder row for `child`'s subtree.
    ///
    /// When `false`, the turn end is **final** (no pending work remains).
    async fn child_has_pending_work(&self, child: SessionId) -> bool {
        if self.ledger.child_pending_activity(child).is_some() {
            return true;
        }
        let subtree = self.ledger.subtree(child);
        if subtree.iter().any(|d| {
            (*d != child && self.running.contains(d))
                || self.activity.waits.keys().any(|(caller, _)| caller == d)
        }) {
            return true;
        }
        self.store_for(child)
            .reminders()
            .await
            .is_ok_and(|rows| rows.iter().any(|r| subtree.contains(&r.session)))
    }

    fn has_suppressed_candidates(&self) -> bool {
        self.child_delivery
            .values()
            .any(|d| d.pending_final.is_some())
    }

    /// Whether `candidate` is `root` or a descendant of `root`.
    fn is_in_subtree(&self, root: SessionId, candidate: SessionId) -> bool {
        if candidate == root {
            return true;
        }
        if self.ledger.subtree(root).contains(&candidate) {
            return true;
        }
        let mut cur = candidate;
        for _ in 0..64 {
            let Some((p, _)) = self.sessions.get(&cur).and_then(|l| l.parent.as_ref()) else {
                break;
            };
            if *p == root {
                return true;
            }
            cur = *p;
        }
        false
    }

    /// Collect `session` and every ancestor (bottom-up), consulting both the
    /// ledger and live session parent links so forgotten or not-yet-registered
    /// nodes still reach their ancestors.
    fn ancestor_chain(&self, mut cur: SessionId) -> Vec<SessionId> {
        let mut out = vec![cur];
        for _ in 0..64 {
            let next = self.ledger.parent_of(cur).or_else(|| {
                self.sessions
                    .get(&cur)
                    .and_then(|l| l.parent.as_ref().map(|(p, _)| *p))
            });
            let Some(p) = next else {
                break;
            };
            if out.contains(&p) {
                break;
            }
            out.push(p);
            cur = p;
        }
        out
    }

    /// Arm a one-shot timer for [`SUPPRESSED_IDLE_FLUSH_AFTER`] when the
    /// supervisor actor is registered; returns `None` in unit fixtures without
    /// a registered actor.
    fn arm_suppressed_flush_timer(
        &self,
        deadline: tokio::time::Instant,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let me = ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten()?;
        Some(tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            let _ = me.tell(FlushSuppressedIdle).await;
        }))
    }

    /// Deliver `child`'s recorded suppressed final-candidate (plus digest) once,
    /// consuming its open `child_result` wait and settling any A2A work.
    async fn deliver_suppressed_candidate(&mut self, child: SessionId) {
        let Some(entry) = self.child_delivery.get_mut(&child) else {
            return;
        };
        let Some(mut candidate) = entry.pending_final.take() else {
            return;
        };
        let digest = entry.format_digest();
        entry.clear_suppressed();

        let parent = candidate.parent;
        let turn = candidate.turn;
        let text = std::mem::take(&mut candidate.text);
        drop(candidate);

        child_waits::child_result_delivered(self, parent, child).await;
        self.mirror(child).await;

        let owned = self.owned_children.remove(&child);
        let scope = owned.as_ref().map(|o| o.scope);
        let cancelled = owned.as_ref().is_some_and(|o| o.cancelled);

        let is_dup = !cancelled
            && self
                .child_delivery
                .get(&child)
                .and_then(|d| d.last_delivered.as_deref())
                == Some(text.as_str());

        if !is_dup {
            let delivery_text = if digest.is_empty() {
                text.clone()
            } else if text.is_empty() {
                digest
            } else {
                format!("{text}\n\n{digest}")
            };
            match self
                .deliver_result(
                    child,
                    turn,
                    parent,
                    &delivery_text,
                    Some(text.as_str()),
                    scope,
                    cancelled,
                    false,
                    false,
                )
                .await
            {
                Ok(true) => {
                    self.child_delivery.entry(child).or_default().last_delivered = Some(text);
                }
                Ok(false) => {}
                Err(reason) => {
                    self.result_refused(
                        parent,
                        &reason,
                        true,
                        Undelivered {
                            child,
                            turn,
                            text: delivery_text,
                            raw_text: Some(text),
                            scope,
                        },
                    )
                    .await;
                }
            }
        } else {
            tracing::debug!(
                session = %child,
                %turn,
                %parent,
                "dropping duplicate suppressed child final text on settle"
            );
        }

        if let Some(o) = owned {
            self.network_settle_work(o.scope, &format!("child:{child}"))
                .await;
        }
        // 155 §5.3: `child_result` wait is now cleared -> `wait_peer(until=["done"])` can fire.
        self.check_peer_waits(child).await;
    }

    /// Re-check `candidates` (bottom-up): if a candidate is idle with a
    /// suppressed final-candidate and has no remaining pending work, deliver it.
    async fn recheck_suppressed_candidates(&mut self, candidates: &[SessionId]) {
        if !self.has_suppressed_candidates() {
            return;
        }
        for &child in candidates {
            if !self
                .child_delivery
                .get(&child)
                .is_some_and(|d| d.pending_final.is_some())
            {
                continue;
            }
            if !self.ledger.is_idle(child) || self.running.contains(&child) {
                continue;
            }
            if !self.child_has_pending_work(child).await {
                Box::pin(self.deliver_suppressed_candidate(child)).await;
            }
        }
    }

    /// Re-check `session` and all of its ancestors (bottom-up) after pending
    /// work in `session` settles.
    pub(super) async fn recheck_suppressed_for(&mut self, session: SessionId) {
        if !self.has_suppressed_candidates() {
            return;
        }
        let chain = self.ancestor_chain(session);
        self.recheck_suppressed_candidates(&chain).await;
    }

    /// Re-check strict ancestors of `session` (parent and above, bottom-up),
    /// used after `session`'s own turn finishes without redundantly re-checking
    /// `session` itself.
    async fn recheck_suppressed_strict_ancestors(&mut self, session: SessionId) {
        if !self.has_suppressed_candidates() {
            return;
        }
        let chain = self.ancestor_chain(session);
        if chain.len() > 1 {
            self.recheck_suppressed_candidates(&chain[1..]).await;
        }
    }

    /// Backstop: flush any idle child that has held a suppressed turn-end for
    /// at least `self.suppressed_idle_flush_after` with no turn running since
    /// and no queued input pending. Flushes leaves before ancestors so a
    /// grandchild waking its parent adds a pending ticket before the parent is
    /// evaluated on the same tick.
    async fn flush_suppressed_idle_at(&mut self, now: tokio::time::Instant) {
        let mut due: Vec<(usize, SessionId)> = self
            .child_delivery
            .iter()
            .filter_map(|(&child, d)| {
                let cand = d.pending_final.as_ref()?;
                let elapsed = now.saturating_duration_since(cand.suppressed_at);
                (elapsed >= self.suppressed_idle_flush_after
                    && self.ledger.is_idle(child)
                    && self.ledger.pending_count(child) == 0
                    && !self.running.contains(&child))
                .then(|| (self.ledger.subtree(child).len(), child))
            })
            .collect();
        due.sort_by_key(|(subtree_len, _)| *subtree_len);
        for (_, child) in due {
            if self.ledger.is_idle(child)
                && self.ledger.pending_count(child) == 0
                && !self.running.contains(&child)
            {
                self.deliver_suppressed_candidate(child).await;
            }
        }
    }

    /// Boot reconciliation for quiet children: an idle child whose suppressed
    /// interim turn-end was held only in memory before restart keeps an open
    /// `waits(child_result)` row on its parent. Once reminders, reaped jobs,
    /// native resumes, ACP respawns, and spared results have run, reconcile any
    /// remaining idle `child_result` wait whose child has `last_stop` set and
    /// no open turn, re-armed reminder, reaped job, active `wait_peer`, boot
    /// respawn, or remote pending descendant in its subtree by delivering its
    /// last final from the transcript once (keyed by `result:<last_finished_turn>`)
    /// and clearing the wait. When pending boot work remains, restore its
    /// `SuppressedCandidate` and idle backstop instead of silently skipping.
    async fn reconcile_suppressed_child_waits(
        &mut self,
        open: &[crate::store::durability::OpenTurnRow],
        reaped_sessions: &HashSet<SessionId>,
    ) {
        let waits = match self.store.child_waits(crate::store::Scope::Here).await {
            Ok(w) if !w.is_empty() => w,
            Ok(_) => return,
            Err(e) => {
                tracing::error!("quiet children boot reconcile: child_waits: {e:#}");
                return;
            }
        };
        let open_sessions: HashSet<SessionId> = open.iter().map(|(s, _, _)| *s).collect();
        let reminder_sessions: HashSet<SessionId> = self
            .store
            .reminders()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.session)
            .collect();
        let all_wait_targets: HashSet<SessionId> = self
            .store
            .child_waits(crate::store::Scope::All)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|w| w.target.parse::<SessionId>().ok())
            .collect();

        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for w in waits {
            let Ok(child) = w.target.parse::<SessionId>() else {
                continue;
            };
            if !seen.insert((w.session, child)) {
                continue;
            }
            let mut subtree = vec![child];
            let mut remote_descendants = Vec::new();
            if let Ok(desc) = self.store.descendants(child).await {
                for (_, s) in desc {
                    if !s.here {
                        remote_descendants.push(s.id);
                    }
                    subtree.push(s.id);
                }
            }
            entries.push((w.session, child, subtree, remote_descendants));
        }
        // Reconcile leaves before ancestors so a reconciled grandchild wakes
        // its parent before the parent is evaluated.
        entries.sort_by_key(|(_, _, subtree, _)| subtree.len());

        for (parent, child, subtree, remote_descendants) in entries {
            let Ok(Some(child_row)) = self.store.session(child).await else {
                continue;
            };
            if !child_row.here || child_row.kind == SessionKind::Stream {
                continue;
            }
            let Ok(Some((stop_reason, _))) = self.store.last_stop(child).await else {
                continue;
            };
            if self.paused_root(parent).await.is_some() || self.paused_root(child).await.is_some() {
                continue;
            }
            match self.store.session(parent).await {
                Ok(Some(p)) if !p.archived => {}
                Ok(_) => {
                    child_waits::child_result_delivered(self, parent, child).await;
                    continue;
                }
                Err(_) => continue,
            }

            let mut text = self.store.last_turn_text(child).await.unwrap_or_default();
            let is_error = matches!(stop_reason.as_str(), "error" | "cancelled" | "timed_out");
            if let Some(prefix) = failure_prefix(&stop_reason, None, &text) {
                text = format!("{prefix}\n{text}");
            }
            let text = spill::cap(
                parent,
                &child.to_string(),
                &text,
                self.cfg.max_tool_output_chars,
                &self.rt.data_dir.join("spill"),
            );
            let text = self.redact(&text).into_owned();
            let turn = self
                .store
                .last_finished_turn(child)
                .await
                .ok()
                .flatten()
                .unwrap_or_else(TurnId::new);

            let in_boot = |s: SessionId| {
                #[cfg(not(target_os = "ios"))]
                {
                    self.boot.as_ref().is_some_and(|b| b.contains(s))
                }
                #[cfg(target_os = "ios")]
                {
                    let _ = s;
                    false
                }
            };
            let has_pending = subtree.iter().any(|s| {
                open_sessions.contains(s)
                    || reminder_sessions.contains(s)
                    || reaped_sessions.contains(s)
                    || self.running.contains(s)
                    || self.activity.waits.keys().any(|(caller, _)| caller == s)
                    || in_boot(*s)
            }) || remote_descendants
                .iter()
                .any(|d| all_wait_targets.contains(d))
                || !self.ledger.is_idle(child)
                || self.ledger.child_pending_activity(child).is_some();
            if has_pending {
                // Pending boot work (persisted reminder, reaped job, open
                // descendant, active wait_peer) may later cancel or settle
                // without running another turn on `child`. Restore its
                // `SuppressedCandidate`, arm the idle backstop, and populate
                // ledger ancestry so `recheck_suppressed_for` can flush it.
                self.place(parent).await;
                for &s in &subtree {
                    self.place(s).await;
                }
                let now = tokio::time::Instant::now();
                let timer = self.arm_suppressed_flush_timer(now + self.suppressed_idle_flush_after);
                let entry = self.child_delivery.entry(child).or_default();
                if entry.pending_final.is_none() {
                    entry.record_suppressed(&text);
                }
                entry.set_pending_final(SuppressedCandidate {
                    turn,
                    parent,
                    text,
                    suppressed_at: now,
                    timer,
                });
                tracing::debug!(
                    session = %child,
                    %parent,
                    %turn,
                    "restored suppressed child candidate on boot (pending work remains)"
                );
                continue;
            }

            child_waits::child_result_delivered(self, parent, child).await;
            self.mirror(child).await;
            match self
                .deliver_result(
                    child,
                    turn,
                    parent,
                    &text,
                    (!is_error).then_some(text.as_str()),
                    None,
                    false,
                    false,
                    false,
                )
                .await
            {
                Ok(true) => {
                    if !is_error {
                        self.child_delivery.entry(child).or_default().last_delivered = Some(text);
                    }
                }
                Ok(false) => {}
                Err(reason) => {
                    self.result_refused(
                        parent,
                        &reason,
                        true,
                        Undelivered {
                            child,
                            turn,
                            text: text.clone(),
                            raw_text: (!is_error).then_some(text),
                            scope: None,
                        },
                    )
                    .await;
                }
            }
            self.check_peer_waits(child).await;
            tracing::info!(
                session = %child,
                %parent,
                %turn,
                "reconciled idle suppressed child result on boot"
            );
        }
    }

    async fn child_finished(&mut self, child: SessionId, turn: TurnId, stop_reason: &str) {
        // 06 §3.5 (2026-09-24): harness work after its prompt returned;
        // no result exists and nothing is owed to the parent. Keep any
        // `pending_final` from the preceding suppressed turn intact and
        // re-check `child` as well as its ancestors now that the continuation
        // turn has left the ledger.
        #[cfg(not(target_os = "ios"))]
        if stop_reason == crate::acp_child::HARNESS_CONTINUED {
            self.ledger.handed_off(child, turn);
            self.recheck_suppressed_for(child).await;
            return;
        }
        let owned = self.owned_children.remove(&child);
        // 238 D9: desk streams do not hand off a `<message from="session:…">`
        // to stream 0 on every turn; Roster owns sibling and stream-end notes.
        if self
            .sessions
            .get(&child)
            .is_some_and(|l| l.kind == SessionKind::Stream)
        {
            self.turn_text.remove(&(child, turn));
            self.ledger.handed_off(child, turn);
            self.recheck_suppressed_strict_ancestors(child).await;
            return;
        }
        let settled = match self.sessions.get(&child).and_then(|l| l.parent.clone()) {
            Some((parent, _)) => {
                self.hand_off(child, turn, parent, stop_reason, owned.as_ref())
                    .await
            }
            None => {
                self.turn_text.remove(&(child, turn));
                true
            }
        };
        self.ledger.handed_off(child, turn);
        if let Some(o) = owned {
            if settled {
                self.network_settle_work(o.scope, &format!("child:{child}"))
                    .await;
            } else {
                self.owned_children.insert(child, o);
            }
        }
        self.recheck_suppressed_strict_ancestors(child).await;
    }

    /// The delivery half of [`Self::child_finished`]. Returns `true` when the
    /// turn settled (delivered, answered, stopped, cancelled, errored, or
    /// deduplicated), and `false` when an interim turn-end was suppressed
    /// pending the child's final turn.
    async fn hand_off(
        &mut self,
        child: SessionId,
        turn: TurnId,
        parent: SessionId,
        stop_reason: &str,
        owned: Option<&OwnedChild>,
    ) -> bool {
        let request = self.bound.remove(&(child, turn));
        let answered = self.delivered.remove(&(child, turn));
        let timed_out = self.timed_out.remove(&child);
        let stopped_by_parent = self.stopped_by_parent.remove(&child);
        let error = self.child_errors.remove(&(child, turn));
        let text = self.turn_text.remove(&(child, turn));
        if stopped_by_parent && stop_reason == "cancelled" {
            self.fail_final_waits(
                parent,
                child,
                crate::activity::PeerStateWord::NotRunning,
                "child was stopped by parent",
            );
            child_waits::child_result_delivered(self, parent, child).await;
            if let Some(d) = self.child_delivery.get_mut(&child) {
                d.clear_suppressed();
            }
            return true;
        }
        let Some(mut text) = text else {
            child_waits::child_result_delivered(self, parent, child).await;
            let digest = self
                .child_delivery
                .get_mut(&child)
                .map(|d| {
                    let digest = d.format_digest();
                    d.clear_suppressed();
                    digest
                })
                .unwrap_or_default();
            tracing::error!(session = %child, %turn, "child turn finished without its PeerTurnFinished result");
            self.fail_final_waits(
                parent,
                child,
                crate::activity::PeerStateWord::Idle,
                "child turn finished without a final result",
            );
            let msg = if digest.is_empty() {
                format!(
                    "result of subagent session:{child} (turn {turn}) is missing; inspect its transcript"
                )
            } else {
                format!(
                    "result of subagent session:{child} (turn {turn}) is missing; inspect its transcript\n\n{digest}"
                )
            };
            self.error(parent, msg).await;
            return true;
        };
        let is_error = timed_out
            || error.is_some()
            || matches!(stop_reason, "error" | "cancelled" | "timed_out");
        let prefix = if timed_out {
            Some(format!(
                "[timed out after {}s, stop={}]",
                self.cfg.subagents.max_runtime_secs,
                attr(stop_reason)
            ))
        } else {
            failure_prefix(stop_reason, error.as_deref(), &text)
        };
        if let Some(prefix) = prefix {
            text = format!("{prefix}\n{text}");
        }
        // Bound like any tool result; the child's id is the spill file stem (36 §4.1).
        let text = spill::cap(
            parent,
            &child.to_string(),
            &text,
            self.cfg.max_tool_output_chars,
            &self.rt.data_dir.join("spill"),
        );
        let text = self.redact(&text).into_owned();
        // The exact reply goes to whoever is still waiting for it — the
        // parent, or a sibling that asked the child directly.
        let mut parent_answered = answered == Some(parent);
        if let Some(request) = request
            && let Some(requester) = self.answer_bound(child, turn, request, &text).await
        {
            parent_answered |= requester == parent;
        }
        let scope = owned.map(|o| o.scope);
        let cancelled = owned.is_some_and(|o| o.cancelled);

        // Quiet children: by default (`progress: false`), suppress interim
        // turn-ends while the child still has pending work; opt-in
        // `progress: true`, errors/stops, cancelled scopes, and already-answered
        // parent waits always proceed.
        let progress = self.child_delivery.get(&child).is_some_and(|d| d.progress);
        let has_pending_work = self.child_has_pending_work(child).await;
        if !progress && !is_error && !cancelled && !parent_answered && has_pending_work {
            let now = tokio::time::Instant::now();
            let timer = self.arm_suppressed_flush_timer(now + self.suppressed_idle_flush_after);
            let entry = self.child_delivery.entry(child).or_default();
            entry.record_suppressed(&text);
            entry.set_pending_final(SuppressedCandidate {
                turn,
                parent,
                text,
                suppressed_at: now,
                timer,
            });
            child_waits::ensure_suppressed_wait(self, parent, child).await;
            tracing::debug!(
                session = %child,
                %turn,
                %parent,
                "suppressing interim child turn-end (pending work remains)"
            );
            return false;
        }

        // 139 §7.4 (W3): the parent's `child_result` wait is consumed here.
        child_waits::child_result_delivered(self, parent, child).await;

        // Dedup: drop a final (non-error) text that is byte-identical to the
        // last text delivered to this parent from this child.
        let is_final = !has_pending_work;
        if is_final
            && !is_error
            && !cancelled
            && !parent_answered
            && self
                .child_delivery
                .get(&child)
                .and_then(|d| d.last_delivered.as_deref())
                == Some(text.as_str())
        {
            if let Some(d) = self.child_delivery.get_mut(&child) {
                d.clear_suppressed();
            }
            tracing::debug!(
                session = %child,
                %turn,
                %parent,
                "dropping duplicate child final text"
            );
            return true;
        }

        // On error after a suppressed turn (R3), carry the suppressed final's
        // full text rather than only the 2-line digest tail so earlier findings
        // are not lost.
        let suffix = self
            .child_delivery
            .get_mut(&child)
            .map(|d| {
                let prior = is_error
                    .then(|| {
                        d.pending_final
                            .take()
                            .map(|mut c| std::mem::take(&mut c.text))
                    })
                    .flatten()
                    .filter(|s| !s.is_empty());
                let suffix = match prior {
                    Some(full) => {
                        let header = d.format_digest_header();
                        if header.is_empty() {
                            full
                        } else {
                            format!("{header}\n{full}")
                        }
                    }
                    None => d.format_digest(),
                };
                d.clear_suppressed();
                suffix
            })
            .unwrap_or_default();
        let delivery_text = if suffix.is_empty() {
            text.clone()
        } else if text.is_empty() {
            suffix
        } else {
            format!("{text}\n\n{suffix}")
        };

        match self
            .deliver_result(
                child,
                turn,
                parent,
                &delivery_text,
                (!is_error).then_some(text.as_str()),
                scope,
                cancelled,
                parent_answered,
                false,
            )
            .await
        {
            Ok(delivered_to_parent) => {
                if delivered_to_parent && !is_error {
                    self.child_delivery.entry(child).or_default().last_delivered = Some(text);
                }
            }
            Err(reason) => {
                // R2.7: the parent hears about it, and the result is offered once
                // more when the parent's current turn ends (it may free the quota).
                self.result_refused(
                    parent,
                    &reason,
                    true,
                    Undelivered {
                        child,
                        turn,
                        text: delivery_text,
                        raw_text: (!is_error).then_some(text),
                        scope,
                    },
                )
                .await;
            }
        }
        true
    }

    /// Hand `text` — `child`'s result for `turn` — to `parent` through the
    /// durable intake (50 §7): one `result:<turn>` exchange (`:retry` on the
    /// second offer), consumed directly when the parent already took it as
    /// a reply, failed when the owning scope was cancelled. Returns `Ok(true)`
    /// when a delivery was enqueued/forwarded to `parent`, `Ok(false)` when
    /// communication is off, the parent is an archived parallel stream (parked),
    /// the row was a duplicate, or nothing was owed, and `Err(reason)` when the
    /// intake refused it (quota, chain, no runner).
    #[allow(clippy::too_many_arguments)]
    async fn deliver_result(
        &mut self,
        child: SessionId,
        turn: TurnId,
        parent: SessionId,
        text: &str,
        _raw_text: Option<&str>,
        scope: Option<Uuid>,
        cancelled: bool,
        parent_answered: bool,
        retry: bool,
    ) -> Result<bool, String> {
        let generation = self.communication.0.write().route(child, parent);
        let Ok(generation) = generation else {
            tracing::info!(session = %child, %parent, "child result not delivered: communication off");
            self.fail_final_waits(
                parent,
                child,
                crate::activity::PeerStateWord::Idle,
                "communication is off",
            );
            return Ok(false);
        };
        let (from_key, to_key) = (format!("session:{child}"), format!("session:{parent}"));
        let request_id = if retry {
            format!("result:{turn}:retry")
        } else {
            format!("result:{turn}")
        };
        // Closed/archived parallel stream: durably record the exchange row in
        // parked state (`parked = 1`) without enqueueing it, so it survives
        // restart without waking the archived stream and can be atomically
        // re-addressed and enqueued once by `ReparentChild` (to a resume
        // holder) or `DeliverParkedChildResult` (to the owner desk).
        if !cancelled
            && !parent_answered
            && self
                .store
                .session(parent)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.kind == SessionKind::Stream && r.archived)
        {
            let (receipt, dedup) = self
                .store
                .park_exchange(&AcceptExchange {
                    sender: &from_key,
                    recipient: &to_key,
                    sender_session: Some(child),
                    recipient_session: Some(parent),
                    request_id: Some(&request_id),
                    reply_to: None,
                    request_scope: scope,
                    generation: generation.revision() as i64,
                    body: text,
                })
                .await
                .map_err(comm_err)?;
            tracing::info!(
                session = %child,
                %parent,
                %turn,
                id = %receipt.id,
                dedup,
                "child result durably parked for archived stream parent"
            );
            return Ok(false);
        }
        let receipt = self
            .store
            .accept_exchange(&AcceptExchange {
                sender: &from_key,
                recipient: &to_key,
                sender_session: Some(child),
                recipient_session: Some(parent),
                request_id: Some(&request_id),
                reply_to: None,
                request_scope: scope,
                generation: generation.revision() as i64,
                body: text,
            })
            .await
            .map_err(comm_err)?;
        if receipt.state != PeerMessageState::Accepted || !self.enqueued.insert(receipt.id) {
            // Durable dedup: this turn's result was already accounted for.
            return Ok(false);
        }
        self.peer_changed(&receipt).await;
        if cancelled {
            // The scope was cancelled while the child ran: its result is
            // recorded, never a continuation of the cancelled request.
            self.fail_final_waits(
                parent,
                child,
                crate::activity::PeerStateWord::NotRunning,
                "child turn was cancelled",
            );
            self.enqueued.remove(&receipt.id);
            match self.store.fail_exchange(receipt.id, "cancelled").await {
                Ok(r) => self.peer_changed(&r).await,
                Err(e) => tracing::error!(id = %receipt.id, "fail_exchange: {e:#}"),
            }
            return Ok(false);
        }
        if parent_answered {
            // The parent already holds this result as the reply to its own
            // request (50 §7): the durable record exists, consumed without a
            // second turn. Pass `take_ownership = false` so a concurrent
            // `wait_peer` that gets cancelled never flips this exchange back
            // to `accepted`.
            self.settle_final_waits(parent, child, receipt.id, text, false);
            let revision = generation.revision() as i64;
            if let Ok(Some(r)) = self
                .store
                .consume_exchange_direct(receipt.id, parent, revision)
                .await
            {
                self.peer_changed(&r).await;
            }
            self.enqueued.remove(&receipt.id);
            return Ok(false);
        }
        // A parent blocked in `wait_peer(child, until=["final"])` takes the
        // turn-final result directly, matching `send_message{await_reply}`:
        // mark the exchange `consumed` and skip `enqueue_peer` so no duplicate
        // `<message>` wakes the parent a second time.
        //
        // Crash window (after `consume_exchange_direct`, before `call_finished`):
        // the `tool_calls` row stays `started`; for a direct `wait_peer` call
        // (`WaitPeerTool::RISK == Risk::ReadOnly`), `Turn::resume_started`
        // replans and replays `wait_peer` at boot, where Step 2
        // (`latest_child_result(..., false)`) returns the `consumed` final once
        // the child is idle. For a Python-hosted `wait_peer` call,
        // `resume_python` marks the cell interrupted instead of replaying. If
        // the parent turn is superseded or the child starts a new turn first,
        // `deliver_spared_results` does not sweep `consumed` rows; the final
        // stays readable via `peer_message` or a later idle `wait_peer`.
        if self.settle_final_waits(parent, child, receipt.id, text, true) {
            let revision = generation.revision() as i64;
            if let Ok(Some(r)) = self
                .store
                .consume_exchange_direct(receipt.id, parent, revision)
                .await
            {
                self.peer_changed(&r).await;
            }
            self.enqueued.remove(&receipt.id);
            return Ok(false);
        }
        // 139 §8 "Children" (69 P): the parent moved to another engine — its
        // owner runs the intake. `enqueue_peer` would spawn a local actor for
        // a session this engine no longer owns, whose intake refuses the row.
        if let Some(owner) = self.remote_owner(parent).await {
            if self.rt.is_paused_all()
                && !self.rt.is_owner_driven(child)
                && !self.rt.is_owner_driven(parent)
            {
                self.enqueued.remove(&receipt.id);
                return Ok(false);
            }
            let m = Deliver {
                from: child,
                to: to_key,
                text: text.to_owned(),
                await_reply: false,
                reply_to: None,
                request_id: Some(request_id),
                admitted: CancellationToken::new(),
            };
            self.forward_peer(owner, parent, &m, text.to_owned(), receipt, generation)
                .await?;
            return Ok(true);
        }
        let record = match self.store.peer_record(parent, receipt.id).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                tracing::error!(id = %receipt.id, "accepted child result has no record");
                return Ok(false);
            }
            Err(e) => {
                tracing::error!(id = %receipt.id, "peer_record: {e:#}");
                return Ok(false);
            }
        };
        if let Err(reason) = self.enqueue_peer(record, generation, false, false).await {
            self.enqueued.remove(&receipt.id);
            match self.store.fail_exchange(receipt.id, &reason).await {
                Ok(r) => self.peer_changed(&r).await,
                Err(e) => tracing::error!(id = %receipt.id, "fail_exchange: {e:#}"),
            }
            return Err(reason);
        }
        Ok(true)
    }

    /// A child's result the parent's intake refused (R2.7): an error on the
    /// parent naming the child and the reason; with `retry`, the result is
    /// kept for one more offer at the parent's next `TurnFinished`.
    async fn result_refused(
        &mut self,
        parent: SessionId,
        reason: &str,
        retry: bool,
        result: Undelivered,
    ) {
        let name = self
            .sessions
            .get(&result.child)
            .and_then(|l| l.parent.as_ref())
            .map_or_else(|| format!("session:{}", result.child), |(_, n)| n.clone());
        tracing::error!(session = %result.child, %parent, retry, "child result not delivered: {reason}");
        let again = if retry {
            "; offered once more when this turn ends"
        } else {
            ""
        };
        self.error(
            parent,
            format!(
                "result of {name} (session:{}) not delivered: {reason}; read it with session_read{again}",
                result.child
            ),
        )
        .await;
        if retry {
            self.undelivered.entry(parent).or_default().push(result);
        }
    }

}

impl Agents {
    /// Check whether `session` may spawn subagents under `agent.subagents.max_depth`
    /// (applying the 238 D9 stream exemption). Returns `(allowed, raw_depth, max_depth)`.
    pub(crate) async fn check_can_spawn(
        &self,
        session: SessionId,
    ) -> Result<(bool, u8, u8), String> {
        let depth = self
            .store_for(session)
            .depth(session)
            .await
            .map_err(|e| e.to_string())?;
        let kind = match self.sessions.get(&session).map(|l| l.kind) {
            Some(k) => k,
            None => self
                .store_for(session)
                .session(session)
                .await
                .ok()
                .flatten()
                .map(|r| r.kind)
                .unwrap_or_default(),
        };
        let max_depth = self.cfg.subagents.max_depth;
        Ok((can_spawn(depth, kind, max_depth), depth, max_depth))
    }
}

impl Agents {
    /// The two child-work pools of the tree rooted at `root` (01 §2.6),
    /// created at the configured sizes on first use.
    fn tree_pools(&mut self, root: SessionId) -> &TreePools {
        let cfg = &self.cfg.subagents;
        self.pools
            .entry(root)
            .or_insert_with(|| TreePools::new(cfg))
    }

    /// The `spawn_subagent` line telling the parent its child waits (01 §2.6).
    fn queued_notice(&self, pool: Pool, root: SessionId, permits: &Semaphore) -> String {
        let cap = match pool {
            Pool::Native => self.cfg.subagents.max_concurrent,
            Pool::External => self.cfg.subagents.max_concurrent_external,
        }
        .max(1);
        let held = cap.saturating_sub(permits.available_permits());
        let mut running: Vec<(DateTime<Utc>, &str)> = self
            .child_turns
            .iter()
            .filter(|(_, ct)| {
                ct.permit
                    .as_ref()
                    .is_some_and(|p| p.pool == pool && p.root == root)
            })
            .filter_map(|(id, ct)| {
                let (_, name) = self.sessions.get(id)?.parent.as_ref()?;
                Some((ct.started_at, name.as_str()))
            })
            .collect();
        running.sort();
        let running = running
            .iter()
            .take(5)
            .map(|(at, name)| format!("{name} since {}", at.format("%H:%M")))
            .collect::<Vec<_>>()
            .join(", ");
        let running = if running.is_empty() {
            String::new()
        } else {
            format!(" (running: {running})")
        };
        tracing::info!(
            pool = pool.name(),
            root = %short_id(root),
            held = %format!("{held}/{cap}"),
            "child queued"
        );
        format!(
            "Queued: all {cap} {} child slots of this orchestrator are busy{running}; it starts when one frees. Messages you send it are delivered after its brief.",
            pool.name()
        )
    }

    /// Route a child's brief as its first turn under `permit` (`None`: a
    /// human promoted it, 01 §2.6) and start the `max_runtime_secs` timer.
    /// A child closed meanwhile, or whose owning scope was cancelled
    /// ([`Self::claim_child_turn`]), gets nothing: its ticket is released.
    async fn start_child_turn(
        &mut self,
        child: SessionId,
        permit: Option<SpawnPermit>,
        text: String,
        ticket: InputTicket,
        me: Option<ActorRef<Agents>>,
    ) {
        if self.closing.contains(&child) {
            self.ledger.release(child, ticket);
            self.network_input_dropped(ticket).await;
            self.recheck_suppressed_for(child).await;
            return;
        }
        let Ok(scope) = self.claim_child_turn(child, ticket).await else {
            return;
        };
        // Master kill switch (`pause_all`): hold child briefs durably for non-owner
        // trees without sending OpenerContext, starting a turn, prompting ACP, or
        // arming the cap timer. Children spawned by an owner-driven tree inherit
        // `is_owner_driven(child)` and run normally.
        let owner_child = self.rt.is_owner_driven(child);
        if self.rt.is_paused_all() && !owner_child {
            self.hold_while_paused(
                child,
                Held::Routed {
                    id: None,
                    text,
                    files: Vec::new(),
                    channel: None,
                    ticket,
                    scope,
                    defer: false,
                    origin: Some(crate::InputOrigin::Harness),
                },
            );
            self.arm_child_turn(child, permit, chrono::Duration::zero(), None);
            return;
        }
        // 137 R1-D1: a native child of an endless parent opens with the
        // parent's view before its brief (its prompt says so, R1-D1 note).
        if let Some(Live {
            actor: LiveActor::Native(actor),
            parent: Some((parent, _)),
            ..
        }) = self.sessions.get(&child)
            && self.endless.active(*parent)
        {
            let (actor, parent) = (actor.clone(), *parent);
            let blocks = crate::endless_ext::render_snapshot(&self.endless, parent).await;
            if !blocks.is_empty() {
                let _ = actor
                    .tell(crate::loop_::OpenerContext(
                        blocks.into_iter().map(|b| b.text).collect(),
                    ))
                    .await;
            }
        }
        let _ = self
            .route(
                child,
                None,
                text,
                Vec::new(),
                None,
                ticket,
                scope,
                false,
                owner_child,
                Some(crate::InputOrigin::Harness),
            )
            .await;
        // 179: a brief a pause held starts no turn yet — the permit is kept,
        // the cap's timer is armed when the turn really starts (`turn_began`),
        // so the paused time never counts.
        let me = match self.paused_root(child).await {
            Some(_) => None,
            None => me.or_else(|| ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten()),
        };
        self.arm_child_turn(child, permit, chrono::Duration::zero(), me);
    }

    /// A turn of `session` began (`TurnStarted`) or was resumed after a
    /// restart (`TurnResumed`: `resumed` = its turn and `interrupted_at`).
    /// 178 W1: every child turn is capped — native and ACP, spawn, follow-up
    /// or resumed — with what is left of `max_runtime_secs` after the run
    /// time the journal shows before the restart (downtime never counts).
    async fn turn_began(
        &mut self,
        session: SessionId,
        resumed: Option<(TurnId, DateTime<Utc>)>,
        me: ActorRef<Agents>,
    ) {
        self.running.insert(session);
        self.display_activity.clear_stopped(session);
        let live = self.sessions.get(&session);
        let child = live.is_some_and(|l| l.parent.is_some());
        // 178 F1: an ACP prompt's run clock lives here (its journal turn is
        // the supervisor's); the drain reads it for the `suspended` row.
        #[cfg(not(target_os = "ios"))]
        let acp_ran = if matches!(live.map(|l| &l.actor), Some(LiveActor::Acp(_))) {
            self.acp_run_clock(session).await
        } else {
            0
        };
        #[cfg(target_os = "ios")]
        let acp_ran = 0;
        if child
            && self
                .child_turns
                .get(&session)
                .is_none_or(|ct| ct.timer.is_none())
        {
            let ran_ms = match resumed {
                Some((turn, at)) => self
                    .store_for(session)
                    .turn_run_ms(session, turn, Some(at))
                    .await
                    .unwrap_or_else(|e| {
                        tracing::warn!(session = %session, "178: child run time unknown: {e:#}");
                        0
                    }),
                None => acp_ran,
            };
            let ran = crate::durability::ran_delta(ran_ms);
            self.arm_child_turn(session, None, ran, Some(me));
        }
        // 155 §5.3: a turn starting ends `idle`/`done`.
        self.check_peer_waits(session).await;
        self.emit_activity_changed(session).await;
    }

    /// 178 F1: start the run clock of the ACP session's open journal turn
    /// (146 D9: one per prompt, kept open across a restart and respawned on)
    /// from the run time its journal holds; returns that run time (ms).
    #[cfg(not(target_os = "ios"))]
    async fn acp_run_clock(&self, session: SessionId) -> u64 {
        let store = self.store_for(session);
        let turn = match store.open_turn(session).await {
            Ok(Some((turn, _))) => turn,
            Ok(None) => return 0,
            Err(e) => {
                tracing::warn!(session = %session, "178: ACP open turn unknown: {e:#}");
                return 0;
            }
        };
        let ran = store
            .turn_run_ms(session, turn, None)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(session = %session, "178: ACP run time unknown: {e:#}");
                0
            });
        crate::durability::run_clock::start(session, turn, ran);
        ran
    }

    /// The one arming point of a child turn's `max_runtime_secs` timer
    /// (178 W1): a turn that already has a timer keeps it; otherwise the
    /// timer gets [`crate::durability::remaining_run`] after `ran`, and
    /// `started_at` is `now - ran` so status shows the turn's true age.
    fn arm_child_turn(
        &mut self,
        child: SessionId,
        permit: Option<SpawnPermit>,
        ran: chrono::Duration,
        me: Option<ActorRef<Agents>>,
    ) {
        let cap = Duration::from_secs(self.cfg.subagents.max_runtime_secs);
        let budget = crate::durability::remaining_run(cap, ran);
        self.arms += 1;
        let arm = self.arms;
        let ct = self.child_turns.entry(child).or_insert_with(|| ChildTurn {
            permit: None,
            timer: None,
            arm: 0,
            started_at: Utc::now().checked_sub_signed(ran).unwrap_or_else(Utc::now),
        });
        if permit.is_some() {
            ct.permit = permit;
        }
        if ct.timer.is_none() && me.is_some() {
            ct.arm = arm;
            // 179: an entry kept timer-less while a pause held the brief
            // counts from now, not from the spawn.
            ct.started_at = Utc::now().checked_sub_signed(ran).unwrap_or_else(Utc::now);
            ct.timer = me.map(|me| runtime_timer(child, arm, me, budget));
        }
        if !ran.is_zero() {
            tracing::info!(session = %child, ran_secs = ran.num_seconds(), budget_secs = budget.as_secs(), "178: resumed child turn capped with its remaining run time");
        }
    }
}

impl Agents {
    /// 141 §7.7: stop watch-only `row` through the live harness actor that
    /// runs it — its parent, or the nearest ACP ancestor when nested. No
    /// live harness: nothing to tell; the row is already lost or terminal.
    async fn cancel_observed(&self, row: SessionSummary) {
        #[cfg(not(target_os = "ios"))]
        {
            let mut parent = row.parent;
            let mut hops = 0;
            while let Some(p) = parent
                && hops < 8
            {
                if let Some(LiveActor::Acp(a)) = self.live(p) {
                    let _ = a.tell(CancelObserved { child: row.id }).await;
                    return;
                }
                parent = self
                    .store_for(p)
                    .session(p)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|r| r.parent);
                hops += 1;
            }
        }
        tracing::info!(session = %row.id, "cancel: watch-only child has no live harness");
    }

    /// Engine start (141 §7.8, D11): non-terminal watch-only children whose
    /// harness is not live become `unknown` / "lost contact"; each is
    /// published so an open UI updates.
    async fn mark_observed_lost(&self) {
        #[cfg(not(target_os = "ios"))]
        let live: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, l)| matches!(l.actor, LiveActor::Acp(_)) && l.actor.is_alive())
            .map(|(id, _)| *id)
            .collect();
        #[cfg(target_os = "ios")]
        let live: Vec<SessionId> = Vec::new();
        let lost = match self.store.mark_observed_lost(&live).await {
            Ok(lost) => lost,
            Err(e) => {
                tracing::warn!("mark_observed_lost: {e:#}");
                return;
            }
        };
        for id in lost {
            let Ok(Some(row)) = self.store.session(id).await else {
                continue;
            };
            let (Some(parent), Some(observed)) = (row.parent, row.observed) else {
                continue;
            };
            self.rt
                .publish(AgentEvent::ObservedChildChanged {
                    parent,
                    child: id,
                    name: row.name.unwrap_or_default(),
                    model: row.harness_model,
                    observed,
                })
                .await;
        }
    }
}

#[cfg(not(target_os = "ios"))]
impl Agents {
    /// The live ACP actor of `id` when it runs on a remote node (over a dial).
    async fn node_child(&self, id: SessionId) -> Option<ActorRef<AcpChild>> {
        match self.live(id) {
            Some(LiveActor::Acp(a)) if a.ask(crate::acp_child::IsRemote).await.unwrap_or(false) => {
                Some(a.clone())
            }
            _ => None,
        }
    }

    /// `set_model` on a node child: the node's own `model` select, through
    /// [`crate::acp_child::SetOption`] (a node refusing, or an older node with
    /// no such select, answers with its own text). The child records the model
    /// the node then reports (`harness_model`, `HarnessModelChanged`); queued
    /// behind a running turn it lands when that turn ends. The reply resolves
    /// the id in this catalog, else names it as the node did: a model only the
    /// node knows is a switch, not an error.
    async fn set_node_child_model(
        &self,
        child: &ActorRef<AcpChild>,
        model: &str,
    ) -> Result<ModelInfo, String> {
        let r = child
            .ask(crate::acp_child::SetOption {
                config_id: "model".into(),
                value: model.into(),
            })
            .await
            .map_err(|e| e.to_string())?;
        let now = r
            .options
            .iter()
            .find(|o| o.id == "model" || o.category.as_deref() == Some("model"))
            .filter(|_| !r.pending)
            .map_or_else(|| model.to_owned(), |o| o.current.clone());
        Ok(match self.catalog.resolve(&now, &*self.configured) {
            Ok(resolved) => ModelInfo::from(&resolved),
            Err(_) => {
                let (provider, name) = now.split_once('/').unwrap_or(("", &now));
                ModelInfo {
                    id: now.clone(),
                    name: name.to_owned(),
                    provider: provider.to_owned(),
                    context: 0,
                    reasoning: false,
                    image: false,
                    efforts: Vec::new(),
                    budget_min: None,
                    budget_max: None,
                    local: false,
                }
            }
        })
    }
}

#[cfg(not(target_os = "ios"))]
impl Agents {
    /// Cached options for an external-harness session whose ACP actor is
    /// parked, cold (after restart), or otherwise not running (empty when
    /// never connected).
    async fn cached_harness_options(
        &self,
        session: SessionId,
    ) -> Result<Vec<acp::ConfigOption>, String> {
        let (mut options, pending) = self
            .store
            .harness_options_state(session)
            .await
            .map_err(|e| e.to_string())?;
        crate::acp_child::overlay_cached_options(&mut options, &pending);
        Ok(options)
    }

    /// Record an option change on a parked/stopped external-harness session;
    /// persisted in `harness_options` and applied on the next connect/relaunch
    /// before any prompt runs.
    async fn record_parked_harness_option(
        &self,
        session: SessionId,
        agent: &str,
        config_id: &str,
        value: &str,
    ) -> Result<acp::SetOptionResult, String> {
        let (mut options, mut pending) = self
            .store
            .harness_options_state(session)
            .await
            .map_err(|e| e.to_string())?;
        crate::acp_child::overlay_cached_options(&mut options, &pending);
        let recorded = crate::acp_child::record_cached_option(
            agent,
            &mut options,
            &mut pending,
            config_id,
            value,
        )?;
        self.store
            .save_harness_options_state(session, &options, &pending)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(model) = recorded.model {
            if let Err(e) = self.store.set_harness_model(session, &model).await {
                tracing::warn!(session = %session, "set_harness_model: {e:#}");
            } else {
                self.rt
                    .publish(AgentEvent::HarnessModelChanged { session, model })
                    .await;
            }
        }
        Ok(acp::SetOptionResult {
            options,
            pending: false,
        })
    }
}

/// State of a child's most recent suppressed interim turn-end, held so that if
/// all pending work settles without another child turn (or the idle backstop
/// elapses while idle), the supervisor delivers it as the final once.
struct SuppressedCandidate {
    turn: TurnId,
    parent: SessionId,
    /// Capped, redacted text of the suppressed turn (also used for `last_delivered` dedup).
    text: String,
    /// When the turn was suppressed (monotonic clock).
    suppressed_at: tokio::time::Instant,
    /// One-shot backstop timer armed when the supervisor actor is registered.
    timer: Option<tokio::task::JoinHandle<()>>,
}

/// 178 W6: the line that leads a child result whose turn did not end well —
/// an `error` (with the turn's last error, first line, ≤ 200 chars), a
/// `cancelled` (the runtime cap has its own prefix) or no reply at all.
/// `None` for an ordinary result.
fn failure_prefix(stop_reason: &str, error: Option<&str>, text: &str) -> Option<String> {
    match stop_reason {
        "error" => {
            let why: String = error
                .and_then(|e| e.lines().find(|l| !l.trim().is_empty()))
                .unwrap_or("unknown error")
                .trim()
                .chars()
                .take(200)
                .collect();
            Some(format!("[child turn ended: error — {why}]"))
        }
        "cancelled" => Some("[child turn cancelled]".into()),
        _ if text.trim().is_empty() => Some("[child turn ended with no reply]".into()),
        _ => None,
    }
}

/// The `max_runtime_secs` timer of one child turn (arm `arm`):
/// [`ChildTimedOut`] after `after` unless aborted when the turn ends.
fn runtime_timer(child: SessionId, arm: u64, me: ActorRef<Agents>, after: Duration) -> AbortHandle {
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        let _ = me.tell(ChildTimedOut(child, arm)).await;
    })
    .abort_handle()
}

