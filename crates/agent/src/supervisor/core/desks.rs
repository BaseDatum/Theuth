impl Agents {
    /// Resolve the live target session for a parked child result whose original
    /// recipient was `parked_recipient` (typically an archived `SessionKind::Stream`).
    /// Never returns an archived stream: resolves the stream's owner desk via
    /// `hint`, `stream_of`, or the agent's current live desk session.
    async fn resolve_owner_desk(
        &self,
        store: &Store,
        parked_recipient: SessionId,
        hint: Option<SessionId>,
    ) -> Option<SessionId> {
        if let Some(d) = hint
            && store
                .session(d)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| !r.archived && r.kind != SessionKind::Stream)
        {
            return Some(d);
        }
        let rec_row = store.session(parked_recipient).await.ok().flatten()?;
        if rec_row.kind == SessionKind::Stream && rec_row.archived {
            let desk_id = rec_row.stream_of.or(rec_row.parent)?;
            let desk_row = store.session(desk_id).await.ok().flatten()?;
            if !desk_row.archived {
                return Some(desk_id);
            }
            if let Some(agent_name) = desk_row.desk.as_deref()
                && let Some(live_id) = store.desk_session(agent_name).await.ok().flatten()
                && store
                    .session(live_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|r| !r.archived)
            {
                return Some(live_id);
            }
            return None;
        }
        (!rec_row.archived).then_some(parked_recipient)
    }

    /// Atomically claim every durably parked child result for `child`,
    /// re-address it to `target`, and enqueue it once into `target`.
    pub(super) async fn deliver_parked_to(&mut self, child: SessionId, target: SessionId) {
        let store = self.store_for(child).clone();
        match store.parked_exchanges_for_child(child).await {
            Ok(rows) if rows.is_empty() => return,
            Ok(_) => {}
            Err(e) => {
                tracing::error!(%child, %target, "parked_exchanges_for_child: {e:#}");
                return;
            }
        }
        // Master kill switch (`pause_all`): keep parked rows intact (`parked = 1`)
        // for non-owner-driven trees while paused and record `(child, target)` so
        // global resume delivers each parked result once (local or remote).
        if self.rt.is_paused_all()
            && !self.rt.is_owner_driven(child)
            && !self.rt.is_owner_driven(target)
        {
            self.hold_parked_while_paused(child, target);
            return;
        }
        self.mirror(target).await;
        self.mirror(child).await;
        let generation = match self.communication.0.write().route(child, target) {
            Ok(g) => g,
            Err(e) => {
                tracing::info!(%child, %target, "parked child result not delivered: {e}");
                return;
            }
        };
        let claimed = match store
            .claim_parked_exchanges(child, target, generation.revision() as i64)
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!(%child, %target, "claim_parked_exchanges: {e:#}");
                return;
            }
        };
        for record in claimed {
            let id = record.receipt.id;
            if !self.enqueued.insert(id) {
                continue;
            }
            self.peer_changed(&record.receipt).await;
            if let Some(owner) = self.remote_owner(target).await {
                let m = Deliver {
                    from: child,
                    to: record.receipt.to.clone(),
                    text: record.text.clone(),
                    await_reply: false,
                    reply_to: record.receipt.reply_to,
                    request_id: None,
                    admitted: CancellationToken::new(),
                };
                if let Err(e) = self
                    .forward_peer(
                        owner,
                        target,
                        &m,
                        record.text,
                        record.receipt,
                        generation.clone(),
                    )
                    .await
                {
                    tracing::warn!(%child, %target, "parked child result not forwarded: {e}");
                }
                continue;
            }
            if let Err(reason) = self
                .enqueue_peer(record, generation.clone(), false, false)
                .await
            {
                self.enqueued.remove(&id);
                match store.fail_exchange(id, &reason).await {
                    Ok(r) => self.peer_changed(&r).await,
                    Err(e) => tracing::error!(%id, "fail_exchange: {e:#}"),
                }
                self.error(
                    target,
                    format!("subagent result from session:{child} not delivered: {reason}"),
                )
                .await;
            }
        }
    }
}

impl Agents {
    /// A desk's configured model id (the one its `fallback:` list is set against).
    fn desk_primary(&self, desk: SessionId) -> String {
        self.desk_models
            .get(&desk)
            .and_then(|m| m.clone())
            .unwrap_or_else(|| self.default_model.clone())
    }

    /// `list` resolved through the catalog for a native session's usage-limit
    /// fallback: an entry that names an external harness, or a model the catalog
    /// does not resolve or has no credentials for, is skipped (and logged).
    fn resolve_fallback(&self, session: SessionId, list: &[crate::FallbackModel]) -> Vec<Resolved> {
        let mut out = Vec::new();
        for f in list {
            if let Some(h) = &f.harness {
                tracing::debug!(%session, harness = %h, model = %f.model, "fallback entry names an external harness; a native session skips it");
                continue;
            }
            match self.resolve_keyed(&f.model) {
                Ok(r) => out.push(r),
                Err(e) => {
                    tracing::warn!(%session, model = %f.model, "fallback entry skipped: {e}");
                }
            }
        }
        out
    }

    /// Hand the live native session `id` (and any live parallel streams of `id`)
    /// its fallback list (resolved) and the model it was set against; a no-op
    /// for sessions that are not live.
    async fn push_fallback(&self, id: SessionId) {
        let raw = self.desk_fallbacks.get(&id);
        let primary = Some(self.desk_primary(id));
        if let Some(LiveActor::Native(actor)) = self.live(id) {
            let list = raw
                .map(|l| self.resolve_fallback(id, l))
                .unwrap_or_default();
            let _ = actor
                .tell(crate::loop_::SetFallback {
                    list,
                    primary: primary.clone(),
                })
                .await;
        }
        // 01a25fc9-e3ef #1: parallel desk streams inherit the desk's fallback list too.
        let streams: Vec<(SessionId, ActorRef<crate::loop_::Session>)> = self
            .sessions
            .iter()
            .filter_map(|(&sid, live)| {
                if live.kind == SessionKind::Stream
                    && live.parent.as_ref().is_some_and(|(p, _)| *p == id)
                    && let LiveActor::Native(actor) = &live.actor
                {
                    Some((sid, actor.clone()))
                } else {
                    None
                }
            })
            .collect();
        for (sid, actor) in streams {
            let list = raw
                .map(|l| self.resolve_fallback(sid, l))
                .unwrap_or_default();
            let _ = actor
                .tell(crate::loop_::SetFallback {
                    list,
                    primary: primary.clone(),
                })
                .await;
        }
    }
}

impl Agents {
    /// 194: the agent's configured effort if the desk's effective `model` takes it
    /// (dropped with a warning otherwise).
    fn desk_effort(&self, id: SessionId, model: &str, effort: Option<String>) -> Option<String> {
        effort.filter(|e| {
            self.check_effort(Some(model), e)
                .map_err(|err| tracing::warn!(session = %id, "desk effort dropped: {err}"))
                .is_ok()
        })
    }

    /// 194: put the desk row on `effort`, `None` meaning the default for new sessions
    /// when `model` takes it — live through [`Self::apply_effort`] when its actor runs,
    /// else on the row its actor will load. No-op when it already is.
    async fn put_desk_effort(&self, id: SessionId, model: &str, effort: Option<String>) {
        let effort = effort.or_else(|| {
            self.default_effort
                .clone()
                .filter(|e| self.check_effort(Some(model), e).is_ok())
        });
        let Ok(Some(row)) = self.store_for(id).session(id).await else {
            return;
        };
        if row.effort == effort || row.agent.is_some() {
            return;
        }
        match self.live(id).and_then(|a| a.native().ok()).cloned() {
            Some(actor) => self.apply_effort(id, &actor, effort).await,
            None => {
                if let Err(e) = self.store_for(id).set_effort(id, effort.as_deref()).await {
                    tracing::warn!(session = %id, "desk effort: {e:#}");
                }
            }
        }
    }
}

impl Agents {
    /// Whether `id` is an owner chat (durable OR private root owner chat).
    /// Matches [`Message<crate::IsOwnerChat>`].
    async fn is_owner_chat_session(&self, id: SessionId) -> bool {
        if self.closing.contains(&id) || self.network.is_inbox(id) {
            return false;
        }
        if let Some(&root) = self.private_member.get(&id) {
            if root != id {
                return false;
            }
            let Some(p) = self.private.get(&root) else {
                return false;
            };
            if p.closing {
                return false;
            }
            return p.store.is_private_owner_chat(id).await.unwrap_or(false);
        }
        self.store.is_owner_chat(id).await.unwrap_or(false)
    }
}

