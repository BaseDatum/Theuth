impl Agents {
    /// `AgentEvent::TurnFinished` for `session`: the child-turn bookkeeping,
    /// the hand-off of a child's result, and the one retry of results this
    /// session refused earlier (R2.7).
    async fn turn_finished(&mut self, session: SessionId, turn: TurnId, stop_reason: &str) {
        self.running.remove(&session);
        self.running_turn_seq.remove(&session);
        if !self.closing.contains(&session)
            && let Err(e) = self
                .store_for(session)
                .close_open_inner_calls(session, NOT_RUN)
                .await
        {
            tracing::warn!(session = %session, "close_open_inner_calls: {e:#}");
        }
        if let Some(timer) = self.child_turns.remove(&session).and_then(|ct| ct.timer) {
            timer.abort();
        }
        // 178 F1: an ACP prompt's run clock stops with it (a native turn
        // stops its own at the end of `drive`).
        #[cfg(not(target_os = "ios"))]
        if matches!(
            self.sessions.get(&session).map(|l| &l.actor),
            Some(LiveActor::Acp(_))
        ) {
            crate::durability::run_clock::stop_session(session);
        }
        self.last_stop
            .insert(session, (stop_reason.to_owned(), Utc::now()));
        self.search.invalidate();
        let stream_turn_reply = if self.streams.is_auto_end_stream(session) {
            self.turn_text.get(&(session, turn)).cloned()
        } else {
            None
        };
        self.child_finished(session, turn, stop_reason).await;
        self.on_stream_turn_finished(session, stop_reason, stream_turn_reply.as_deref())
            .await;
        for u in self.undelivered.remove(&session).unwrap_or_default() {
            match self
                .deliver_result(
                    u.child,
                    u.turn,
                    session,
                    &u.text,
                    u.raw_text.as_deref(),
                    u.scope,
                    false,
                    false,
                    true,
                )
                .await
            {
                Ok(true) => {
                    if let Some(raw) = u.raw_text {
                        self.child_delivery
                            .entry(u.child)
                            .or_default()
                            .last_delivered = Some(raw);
                    }
                }
                Ok(false) => {}
                Err(reason) => {
                    self.result_refused(session, &reason, false, u).await;
                }
            }
        }
        self.idle_check(session).await;
        // 155 §5.3: idle/done (and running's end) are state-relevant.
        self.check_peer_waits(session).await;
        self.emit_activity_changed(session).await;
    }

    /// Answer the live waiter of `request` with `text` as `child`'s reply
    /// (`reply:<turn>`, 50 §5.3): the store verifies the reversed endpoints
    /// and marks the request `replied`; the waiter takes the receipt, or —
    /// when its tool call is already gone — the reply reaches the requester
    /// as ordinary input. `Some(requester)` when a reply was recorded;
    /// `None` with no live waiter or an off route (the result is then the
    /// parent's alone).
    async fn answer_bound(
        &mut self,
        child: SessionId,
        turn: TurnId,
        request: Uuid,
        text: &str,
    ) -> Option<SessionId> {
        let requester = self.waits.get(&request)?.session;
        let generation = match self.communication.0.write().route(child, requester) {
            Ok(g) => g,
            Err(e) => {
                tracing::info!(session = %child, %requester, "bound reply not delivered: {e}");
                return None;
            }
        };
        let (from_key, to_key) = (format!("session:{child}"), format!("session:{requester}"));
        let request_id = format!("reply:{turn}");
        let receipt = match self
            .store
            .accept_exchange(&AcceptExchange {
                sender: &from_key,
                recipient: &to_key,
                sender_session: Some(child),
                recipient_session: Some(requester),
                request_id: Some(&request_id),
                reply_to: Some(request),
                // Inherited from the request by the store (50 §6.3).
                request_scope: None,
                generation: generation.revision() as i64,
                body: text,
            })
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(session = %child, %request, "bound reply exchange: {}", comm_err(e));
                return None;
            }
        };
        if receipt.state != PeerMessageState::Accepted || !self.enqueued.insert(receipt.id) {
            return Some(requester);
        }
        self.peer_changed(&receipt).await;
        let original = match self.store.exchange_receipt(request).await {
            Ok(Some(r)) => r,
            _ => return Some(requester),
        };
        let revision = generation.revision() as i64;
        if self.settle_wait_and_emit(&original).await {
            // `send_message{await_reply}` already owns this bound reply; wake
            // any co-waiting `wait_peer(replied:<request>)` with
            // `take_ownership = false` so a cancel cannot flip it back.
            self.settle_reply_waits(requester, child, request, receipt.id, text, false);
            if let Ok(Some(r)) = self
                .store
                .consume_exchange_direct(receipt.id, requester, revision)
                .await
            {
                self.peer_changed(&r).await;
            }
            self.enqueued.remove(&receipt.id);
            self.peer_changed(&original).await;
            return Some(requester);
        }
        // If no `await_reply` waited (or it timed out), a live blocking
        // `wait_peer(replied:<request>)` claims the bound reply directly.
        if self.settle_reply_waits(requester, child, request, receipt.id, text, true) {
            if let Ok(Some(r)) = self
                .store
                .consume_exchange_direct(receipt.id, requester, revision)
                .await
            {
                self.peer_changed(&r).await;
            }
            self.enqueued.remove(&receipt.id);
            self.peer_changed(&original).await;
            return Some(requester);
        }
        // The awaiting call timed out under us: ordinary correlated input.
        match self.store.peer_record(requester, receipt.id).await {
            Ok(Some(record)) => {
                if let Err(reason) = self.enqueue_peer(record, generation, false, false).await {
                    self.enqueued.remove(&receipt.id);
                    match self.store.fail_exchange(receipt.id, &reason).await {
                        Ok(r) => self.peer_changed(&r).await,
                        Err(e) => tracing::error!(id = %receipt.id, "fail_exchange: {e:#}"),
                    }
                }
            }
            Ok(None) => tracing::error!(id = %receipt.id, "accepted reply has no record"),
            Err(e) => tracing::error!(id = %receipt.id, "peer_record: {e:#}"),
        }
        Some(requester)
    }
}

impl Agents {
    /// The network module settles exported tasks only from an idle session
    /// with no ledger activity, never from `TurnFinished` alone (50 §6.3).
    async fn idle_check(&mut self, session: SessionId) {
        if self.ledger.activity(session).is_none() {
            self.network_session_idle(session).await;
        }
    }
}

impl Agents {
    #[cfg(test)]
    pub(crate) fn auth_for_test(&self) -> &Auth {
        &self.auth
    }

    /// [`Cancel`].
    ///
    /// A boxed future, not an `async fn`: an `async fn` body (and everything it awaits) is compiled
    /// again in every crate that polls it; through this box other crates share one compiled copy.
    pub(crate) fn cancel(&mut self, mut m: Cancel) -> futures::future::BoxFuture<'_, ()> {
        Box::pin(async move {
            // `Tree`: every running descendant, not one level (design doc 19 §2.3).
            // `Root` (the default): the target alone; its children keep working and
            // their later `TurnFinished` reaches the parent as when it is idle (133 §2).
            let tree = match m.scope {
                CancelScope::Root => Vec::new(),
                CancelScope::Tree => self
                    .store_for(m.session)
                    .descendants(m.session)
                    .await
                    .unwrap_or_default(),
            };
            // 141 §7.7: a watch-only child has no actor; its stop goes to the
            // harness that runs it. The target itself is always forwarded (the
            // actor answers "cannot stop" when the harness offers no per-child
            // cancel); tree descendants only when the harness said it can.
            let mut observed: Vec<SessionSummary> = tree
                .iter()
                .filter(|(_, s)| s.observed.as_ref().is_some_and(|o| o.can_cancel))
                .map(|(_, s)| s.clone())
                .collect();
            if m.scope == CancelScope::Root
                && self.live(m.session).is_none()
                && let Ok(Some(row)) = self.store_for(m.session).session(m.session).await
                && row.observed.is_some()
            {
                observed.push(row);
            }
            let ids: Vec<SessionId> = std::iter::once(m.session)
                .chain(tree.into_iter().map(|(_, s)| s.id))
                .collect();
            for &id in &ids {
                // Stop control (47 §4.3): candidates admitted before this are stale.
                self.ledger.bump(id);
                // A queued spawn turn is this stop's work too (01 §2.6): it never starts.
                self.drop_queued(id).await;
                let had_usage_park = self.disarm_usage_park(id);
                if let Some(live) = self
                    .sessions
                    .get(&id)
                    .filter(|_| id == m.session || self.running.contains(&id))
                {
                    // 76 §7: only the target keeps its heard prefix; descendants drop theirs.
                    let keep = if id == m.session { m.keep.take() } else { None };
                    live.actor.tell_cancel_hold(keep, m.hold_queue).await;
                }
                // Kill switch / Stop wins over a parked usage-limit turn: close the open
                // parked turn in the journal so neither a timer nor a restart resumes it.
                if had_usage_park || !self.running.contains(&id) {
                    self.cancel_parked_usage_turn(id).await;
                }
            }
            for row in observed {
                self.cancel_observed(row).await;
            }
            // The cancelled turns' awaiting tool calls are gone: their waits
            // expire explicitly (50 §5.3), never left for a late reply.
            let expired = self.expire_waits("cancelled", |w| ids.contains(&w.session));
            self.bound.retain(|(s, _), _| !ids.contains(s));
            self.emit_activity_changed_many(expired).await;
        })
    }
}

