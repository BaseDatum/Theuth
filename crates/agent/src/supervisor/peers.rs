//! Peer messages, communication policy, peer listing and access rows.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;


/// `ask` → `Result<Delivered, String>`: route a peer message (50 §5.2). The
/// exchange is persisted (`accepted`) before the reply; `Err` is a refused
/// admission (unknown address, disabled route, over quota, oversized,
/// revoked admission, conflicting retry) and nothing was sent.
#[derive(Clone, Debug)]
pub struct Deliver {
    /// Authenticated sender (`ToolCx::session`).
    pub from: SessionId,
    /// `session:<uuid>`, `peer:<name>`, `parent` or a direct child's name.
    pub to: String,
    /// Body; redacted here, at most [`PEER_TEXT_MAX`] bytes after redaction.
    pub text: String,
    /// Register an exact waiter for the answer.
    pub await_reply: bool,
    /// The local message this one answers.
    pub reply_to: Option<Uuid>,
    /// Sender's idempotency key; the minted id when `None`.
    pub request_id: Option<String>,
    /// The generation token the tool call was admitted under, from
    /// `tools::communication::current()`; a cancelled one is refused (50 §8).
    pub admitted: CancellationToken,
}

/// `tell`: the awaiting tool call timed out; drop the waiter (the accepted
/// message stands, a late reply is delivered as ordinary input).
#[derive(Clone, Copy, Debug)]
pub struct DropWait(pub Uuid);

/// `ask` → `Vec<Result<String, String>>`: resolve each address relative to
/// `from` (62 §0.8) to the canonical address a [`PeerReceipt`] carries
/// (`session:<uuid>` | `peer:<name>`), or the same refusal [`Deliver`] would
/// give. Nothing is sent; `send_message` resolves its whole fan-out first.
#[derive(Clone, Debug)]
pub struct Resolve {
    /// Authenticated sender (`ToolCx::session`).
    pub from: SessionId,
    /// Addresses as the model wrote them, in order.
    pub to: Vec<String>,
}

/// `ask` → `String`: the child's identity line only (design doc 07 §10 — the
/// roster and static guidance live in [`frame::baseline`]). Empty for a root session.
#[derive(Clone, Copy, Debug)]
pub struct PeerContext {
    /// Session.
    pub session: SessionId,
}

/// The `<peer_state>` wrapper (155 §5.3): a `wait_peer` settled — the word
/// it reached (or `not_running` / `timeout`) and the one-line reason.
pub(crate) fn peer_state(
    name: &str,
    session: SessionId,
    state: crate::activity::PeerStateWord,
    since_secs: u64,
    body: &str,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    format!(
        "<peer_state child=\"{}\" session=\"{session}\" state=\"{}\" since_secs=\"{since_secs}\" at=\"{}\">\n{body}\n</peer_state>",
        attr(name),
        state.as_str(),
        clock::hhmm(now)
    )
}

/// `tell` (internal, 183 §6.3): a [`ForwardJob`] came back to the mailbox; settle the receipt
/// and answer the [`Deliver`] that started it.
struct ForwardOutcome {
    delivered: Delivered,
    result: Result<(), String>,
    reply: Option<kameo::reply::ReplySender<Result<Delivered, String>>>,
}

impl Message<Deliver> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<Delivered, String>>;

    /// 183 §6.3 (the 176 E1 shape): resolve, policy, accept and the waiter in the mailbox;
    /// the network leg to another engine's owner off it, settled by [`ForwardOutcome`]. Two
    /// engines messaging each other at once no longer hold each other's mailbox for 30 s.
    async fn handle(&mut self, m: Deliver, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (delegated, reply) = ctx.reply_sender();
        match self.deliver_step(m, None).await {
            Ok(Step::Forward(delivered, job)) => {
                self.forwarding.insert(delivered.receipt.id, Vec::new());
                let me = ctx.actor_ref().clone();
                tokio::spawn(async move {
                    let result = job.run().await;
                    let _ = me
                        .tell(ForwardOutcome {
                            delivered,
                            result,
                            reply,
                        })
                        .await;
                });
            }
            Ok(Step::InFlight(id)) => {
                if let Some(r) = reply {
                    self.forwarding.entry(id).or_default().push(r);
                }
            }
            Ok(Step::Done(d)) => {
                if let Some(r) = reply {
                    r.send(Ok(d));
                }
            }
            Err(e) => {
                if let Some(r) = reply {
                    r.send(Err(e));
                }
            }
        }
        delegated
    }
}

impl Message<ForwardOutcome> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ForwardOutcome, _: &mut Context<Self, Self::Reply>) {
        let waiters = self.forwarding.remove(&m.delivered.receipt.id);
        let d = self.forward_settled(m.delivered, m.result).await;
        for r in waiters.into_iter().flatten() {
            r.send(Ok(Delivered {
                receipt: d.receipt.clone(),
                reply: None,
            }));
        }
        if let Some(r) = m.reply {
            r.send(Ok(d));
        }
    }
}

impl Message<PeerDeliver> for Agents {
    type Reply = Result<PeerReceipt, PeerDeliverError>;

    async fn handle(&mut self, m: PeerDeliver, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.peer_deliver(m).await
    }
}

impl Message<DropWait> for Agents {
    type Reply = ();

    async fn handle(&mut self, DropWait(id): DropWait, _: &mut Context<Self, Self::Reply>) {
        if let Some(w) = self.waits.remove(&id) {
            self.bound.retain(|_, b| *b != id);
            self.emit_activity_changed(w.session).await;
        } else {
            self.bound.retain(|_, b| *b != id);
        }
    }
}

impl Message<Resolve> for Agents {
    type Reply = Vec<Result<String, String>>;

    async fn handle(&mut self, m: Resolve, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.resolve_all(m.from, &m.to).await
    }
}

impl Message<PeerConsumed> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PeerConsumed, _: &mut Context<Self, Self::Reply>) {
        self.enqueued.remove(&m.id);
        // The turn that consumed an awaited request is bound to it (50 §5.3).
        if self
            .waits
            .get(&m.id)
            .is_some_and(|w| w.to == format!("session:{}", m.session))
        {
            self.bound.insert((m.session, m.turn), m.id);
        }
        // Live typed provenance (50 §10), from the durable record only.
        match self.store.peer_record(m.session, m.id).await {
            Ok(Some(r)) => {
                self.peer_changed(&r.receipt).await;
                self.rt
                    .publish(PeerDelivered {
                        session: m.session,
                        origin: r.origin(),
                        text: r.text,
                        seq: m.seq,
                        turn: m.turn,
                        files: r.files,
                    })
                    .await;
            }
            Ok(None) => {
                tracing::error!(session = %m.session, id = %m.id, "consumed exchange has no record")
            }
            Err(e) => tracing::error!(id = %m.id, "peer_record: {e:#}"),
        }
        // 186 (D4): a full contact's task completes on consumption.
        self.full_consumed(m.id).await;
    }
}

impl Message<PeerIntakeFailed> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PeerIntakeFailed, _: &mut Context<Self, Self::Reply>) {
        self.peer_intake_failed(m).await;
    }
}

impl Message<PeerTurnFinished> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PeerTurnFinished, _: &mut Context<Self, Self::Reply>) {
        // Arrives before `TurnFinished`: `child_finished` takes the text by turn.
        let is_subagent = match self.sessions.get(&m.session) {
            Some(l) => l.parent.is_some() && l.kind != SessionKind::Stream,
            None => self
                .store_for(m.session)
                .session(m.session)
                .await
                .ok()
                .flatten()
                .is_some_and(|r| r.parent.is_some() && r.kind != SessionKind::Stream),
        };
        if self
            .sessions
            .get(&m.session)
            .is_some_and(|l| l.parent.is_some())
            || self.streams.is_auto_end_stream(m.session)
        {
            self.turn_text.insert((m.session, m.turn), m.text.clone());
        }
        let completed = !matches!(
            m.stop_reason.as_str(),
            "cancelled" | "timed_out" | "interrupted" | "suspended"
        );
        let limit_gate = self.limit_gate.read().clone();
        if completed
            && is_subagent
            && let Some(gate) = limit_gate
        {
            let lineage = self.lineage_of(m.session).await;
            gate.record_completed_turn(m.session, &lineage, true, &m.tools, &m.text);
        }
        self.network_turn_finished(&m).await;
    }
}

impl Message<GetCommunication> for Agents {
    type Reply = Result<CommunicationState, String>;

    async fn handle(
        &mut self,
        m: GetCommunication,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if let Some(s) = m.session {
            self.mirror(s).await;
        }
        self.communication
            .0
            .read()
            .state(m.session)
            .map_err(|e| e.to_string())
    }
}

impl Message<mesh::MeshEvent> for Agents {
    type Reply = ();

    /// 183 §6.1: a peer connected or went (pairing and unpairing end in one), or the lease
    /// moved (the first event after the mesh starts): re-read the paired set.
    async fn handle(&mut self, ev: mesh::MeshEvent, _: &mut Context<Self, Self::Reply>) {
        match ev {
            mesh::MeshEvent::Peer(_) | mesh::MeshEvent::Lease(_) => {
                self.mesh_default(mesh::paired_count()).await;
            }
            mesh::MeshEvent::Changed { ref reason }
                if reason == "pause_all" || reason == "replica" =>
            {
                self.on_mesh_pause_all().await;
            }
            _ => {}
        }
    }
}

impl Message<SetCommunication> for Agents {
    type Reply = Result<CommunicationState, String>;

    async fn handle(
        &mut self,
        m: SetCommunication,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match m.session {
            None => {
                // Persist first (50 §8): a failed write keeps the old state.
                write_config_atomic(
                    &self.rt.data_dir.join("config.yaml"),
                    "agent",
                    "communication",
                    if m.enabled { "true" } else { "false" },
                )
                .map_err(|e| format!("config.yaml: {e}"))?;
                self.revoking(|p| p.set_global(m.enabled, "command")).await;
                // `set_global` invalidated every generation in both
                // directions: settle what those generations carried
                // (accepted input, waits, exported work) before replying.
                self.revoke(None).await;
            }
            Some(s) => {
                self.mirror(s).await;
                // 183 §4.5 (D4): durable first; the policy only has an opt-out,
                // so "on" is stored as NULL (inherit).
                self.store
                    .set_session_communication(s, (!m.enabled).then_some(false))
                    .await
                    .map_err(comm_err)?;
                self.revoking(|p| p.set_session(s, m.enabled))
                    .await
                    .map_err(|e| e.to_string())?;
                if !m.enabled {
                    self.revoke(Some(s)).await;
                }
            }
        }
        self.communication_changed(m.session).await;
        let state = self
            .communication
            .0
            .read()
            .state(m.session)
            .map_err(|e| e.to_string())?;
        Ok(state)
    }
}

impl Message<SetPeerScope> for Agents {
    type Reply = Result<CommunicationState, String>;

    async fn handle(&mut self, m: SetPeerScope, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.mirror(m.root).await;
        let (changed, alias) = {
            let p = self.communication.0.read();
            let s = p.state(Some(m.root)).map_err(|e| e.to_string())?;
            let alias = match &m.alias {
                None => s.alias,
                Some(a) => {
                    let a: String = a
                        .trim()
                        .chars()
                        .take(crate::communication::ALIAS_MAX)
                        .collect();
                    (!a.is_empty()).then_some(a)
                }
            };
            (s.scope != m.scope, alias)
        };
        // Durable first (the trusted record), then the live barrier.
        self.store
            .set_root_scope(m.root, m.scope, alias.as_deref())
            .await
            .map_err(comm_err)?;
        self.revoking(|p| p.set_scope(m.root, m.scope, Some(alias.unwrap_or_default())))
            .await
            .map_err(|e| e.to_string())?;
        if changed {
            // Cross-root routes admitted under the old scope are gone (50 §8).
            self.expire_waits("scope changed", |w| !w.generation.live());
            self.network_revoked(Some(m.root), "scope changed").await;
        }
        self.communication_changed(Some(m.root)).await;
        self.communication
            .0
            .read()
            .state(Some(m.root))
            .map_err(|e| e.to_string())
    }
}

// 183 P3: E — contacts list as `peer:` rows, their exports as tags (§7.7).
impl Message<ListPeers> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<PeerPage, String>>;

    /// 176 E1: the session list, lineages, mesh names and job counts are
    /// read off the mailbox ([`PeerRead`]); the policy walk comes back to it
    /// ([`PeersRead`]), where every policy mutation happens. 200 (D7): the
    /// full-access listings and the paging run off it again ([`PeerPlan::finish`]).
    async fn handle(&mut self, m: ListPeers, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (store, policy) = (self.store.clone(), self.communication.clone());
        let me = ctx.actor_ref().clone();
        ctx.spawn(async move {
            let read = PeerRead::fetch(&store, &policy, m.session).await?;
            let plan = me.ask(PeersRead { m, read }).await.map_err(|e| match e {
                SendError::HandlerError(e) => e,
                e => e.to_string(),
            })?;
            plan.finish().await
        })
    }
}

/// `ask` (internal, 176 E1): [`ListPeers`] once its [`PeerRead`] is in.
struct PeersRead {
    m: ListPeers,
    read: PeerRead,
}

impl Message<PeersRead> for Agents {
    type Reply = Result<PeerPlan, String>;

    async fn handle(
        &mut self,
        PeersRead { m, read }: PeersRead,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let rows = self.directory_from(m.session, read, m.include_archived)?;
        // 183 F1: contacts' offers older than the TTL are refetched (the next listing shows
        // them); this one answers from what is cached.
        if self.network.offers_due() {
            self.rt
                .publish(crate::communication::network::ContactOffersStale)
                .await;
        }
        // 200 (Contract): the contacts whose cards grant us full access; none for an inbox
        // root (`directory_from` checked the session's own communication).
        let root = self
            .communication
            .0
            .read()
            .root_of(m.session)
            .map_err(|e| e.to_string())?;
        let granting = self.network.granting(root);
        Ok(PeerPlan { m, rows, granting })
    }
}

impl Message<crate::communication::network::access::FullAccessList> for Agents {
    type Reply = kameo::reply::DelegatedReply<
        Result<Vec<crate::communication::network::access::ListedSession>, String>,
    >;

    /// 200 (D7): the rows, their row half, owners, lineages and job counts are read off the
    /// mailbox; the live half and the activity come back to it ([`FullAccessRead`]).
    async fn handle(
        &mut self,
        m: crate::communication::network::access::FullAccessList,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (store, policy) = (self.store.clone(), self.communication.clone());
        let me = ctx.actor_ref().clone();
        ctx.spawn(async move {
            let read = FullAccessRead::fetch(&store, &policy).await?;
            me.ask(FullAccessListed { m, read })
                .await
                .map_err(|e| match e {
                    SendError::HandlerError(e) => e,
                    e => e.to_string(),
                })
        })
    }
}

impl FullAccessRead {
    async fn fetch(store: &Store, policy: &SharedPolicy) -> Result<Self, String> {
        use crate::communication::network::access::row_eligibility;
        use crate::store::contacts::Owner;
        let mut rows = Vec::new();
        for r in store.list_sessions().await.map_err(|e| e.to_string())? {
            if matches!(store.owner_strict(r.id).await, Ok(Owner::Here))
                && row_eligibility(store, r.id).await
            {
                rows.push(r);
            }
        }
        let mut lineages = Vec::new();
        for r in &rows {
            if policy.0.read().root_of(r.id).is_err() {
                lineages.push((r.id, store.lineage(r.id).await));
            }
        }
        let ids: Vec<SessionId> = rows.iter().map(|r| r.id).collect();
        let details = view::job_waiting_details(&ids).await;
        let counts = view::counts_from_details(&details);
        Ok(Self {
            counts,
            details,
            rows,
            lineages,
        })
    }
}

/// `ask` (internal): [`FullAccessList`] once its [`FullAccessRead`] is in.
struct FullAccessListed {
    m: crate::communication::network::access::FullAccessList,
    read: FullAccessRead,
}

impl Message<FullAccessListed> for Agents {
    type Reply = Result<Vec<crate::communication::network::access::ListedSession>, String>;

    async fn handle(
        &mut self,
        FullAccessListed { m, read }: FullAccessListed,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        use crate::communication::network::access::{self, ListedSession};
        let FullAccessRead {
            rows,
            lineages,
            counts,
            details,
        } = read;
        for (id, lineage) in lineages {
            self.apply_lineage(id, lineage);
        }
        let mut activity =
            self.view()
                .activity_of_rows_with_details(rows.iter(), &counts, &details);
        let now = Instant::now();
        let listed = rows
            .iter()
            .filter_map(|r| {
                let e = self.full_access_live(r);
                if !e.visible {
                    return None;
                }
                let kind = self.row_kind(r);
                Some(ListedSession {
                    session: r.id,
                    title: Some(r.title.clone()).filter(|t| !t.is_empty()),
                    kind,
                    state: self.row_state(r.id),
                    send: e.sendable,
                    reply: kind != PeerKind::Acp && r.observed.is_none(),
                    activity: activity
                        .remove(&r.id)
                        .map(|a| peer_activity(a, self.activity.stalled_secs(r.id, now))),
                })
            })
            .filter(|s| access::member_admits(&m.req, s, &m.machine))
            .collect();
        Ok(access::member_page(listed, m.req.after, m.req.limit))
    }
}

impl Message<GetPeerMessage> for Agents {
    type Reply = Result<PeerRecord, String>;

    async fn handle(
        &mut self,
        m: GetPeerMessage,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut r = self
            .store
            .peer_record(m.session, m.id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "unknown message".to_string())?;
        self.network.name_peers(&mut r);
        Ok(r)
    }
}

impl Message<ListPeerMessages> for Agents {
    type Reply = Result<PeerMessagePage, String>;

    async fn handle(
        &mut self,
        m: ListPeerMessages,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let limit = m
            .limit
            .filter(|l| *l > 0)
            .unwrap_or(DISCOVER_DEFAULT_LIMIT)
            .min(DISCOVER_MAX_LIMIT);
        let after: Option<Uuid> = match &m.cursor {
            Some(c) => Some(c.parse().map_err(|_| "unknown cursor".to_string())?),
            None => None,
        };
        let (received, sent) = self.pending_requests(m.session);
        if m.pending_only {
            // Bounded by the wait caps: load each live request's own record.
            let mut messages = Vec::with_capacity(received.len() + sent.len());
            for id in received.iter().chain(&sent) {
                if let Some(r) = self
                    .store
                    .peer_record(m.session, *id)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    messages.push(r);
                }
            }
            messages.sort_by_key(|m| std::cmp::Reverse(m.created_at));
            for r in &mut messages {
                self.network.name_peers(r);
            }
            return Ok(PeerMessagePage {
                awaiting_answer: received,
                awaiting_reply: sent,
                messages,
                cursor: None,
            });
        }
        let mut messages = self
            .store
            .peer_records(m.session, after, limit)
            .await
            .map_err(|e| e.to_string())?;
        for r in &mut messages {
            self.network.name_peers(r);
        }
        let cursor = (messages.len() == usize::from(limit))
            .then(|| messages.last().map(|r| r.receipt.id.to_string()))
            .flatten();
        let on_page = |set: &[Uuid]| -> Vec<Uuid> {
            messages
                .iter()
                .map(|r| r.receipt.id)
                .filter(|id| set.contains(id))
                .collect()
        };
        Ok(PeerMessagePage {
            awaiting_answer: on_page(&received),
            awaiting_reply: on_page(&sent),
            messages,
            cursor,
        })
    }
}

impl Message<AnswerPeerRequest> for Agents {
    type Reply = Result<PeerReceipt, String>;

    async fn handle(
        &mut self,
        m: AnswerPeerRequest,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // The durable record decides which side the human acts for.
        let request = self
            .store
            .peer_record(m.session, m.reply_to)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no such pending request for this session".to_string())?;
        let me = format!("session:{}", m.session);
        if request.from == me {
            // The blocked sender's own request: resolve its wait as the owner,
            // no peer identity forged, the recipient's copy untouched.
            let awaiting_reply = self
                .waits
                .get(&m.reply_to)
                .is_some_and(|w| w.session == m.session)
                || self.activity.blocking_waits.values().any(|w| {
                    w.caller == m.session
                        && w.conditions
                            .contains(&crate::activity::PeerMessageCondition::Replied(m.reply_to))
                });
            if !awaiting_reply {
                return Err("this session is not awaiting a reply to that message".into());
            }
            let text = self.redact(&m.text).into_owned();
            if text.len() > PEER_TEXT_MAX {
                return Err(format!("answer exceeds {PEER_TEXT_MAX} bytes"));
            }
            let original = self
                .store
                .owner_answer(m.reply_to, m.session, &text)
                .await
                .map_err(comm_err)?;
            self.rt
                .publish(AgentEvent::MessageDelivered {
                    session: m.session,
                    from: "you".into(),
                    text,
                    contact: false,
                })
                .await;
            self.settle_wait_and_emit(&original).await;
            if let Some(target) = PeerAddress::local(&request.receipt.to)
                && let Some(reply_text) = original.reply.as_deref()
            {
                self.settle_reply_waits(
                    m.session,
                    target,
                    m.reply_to,
                    original.id,
                    reply_text,
                    false,
                );
            }
            self.peer_changed(&original).await;
            return Ok(original);
        }
        if request.receipt.to != me {
            return Err("no such pending request for this session".into());
        }
        let sender = PeerAddress::local(&request.from);
        let text = self.redact(&m.text).into_owned();
        if text.len() > PEER_TEXT_MAX {
            return Err(format!("answer exceeds {PEER_TEXT_MAX} bytes"));
        }
        let Some(sender) = sender else {
            // A remote requester (`peer:<binding>`): the answer travels on
            // its task channel, addressed by the binding's live alias.
            let binding: Uuid = request
                .from
                .strip_prefix("peer:")
                .and_then(|b| b.parse().ok())
                .ok_or_else(|| "unknown message".to_string())?;
            let alias = self
                .store
                .peer_binding_by_id(binding)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "the requesting peer's binding was revoked".to_string())?
                .alias;
            let receipt = self
                .network_send(m.session, &alias, &text, None, Some(m.reply_to), false)
                .await?;
            // Provenance: the human answered for this session.
            let _ = self.store.owner_answer(m.reply_to, m.session, &text).await;
            return Ok(receipt);
        };
        let routed = self.communication.0.write().route(m.session, sender);
        let generation = routed.map_err(|e| self.route_error(m.session, sender, e))?;
        let (from_key, to_key) = (format!("session:{}", m.session), request.from.clone());
        let reply = self
            .store
            .accept_exchange(&AcceptExchange {
                sender: &from_key,
                recipient: &to_key,
                sender_session: Some(m.session),
                recipient_session: Some(sender),
                request_id: None,
                reply_to: Some(m.reply_to),
                request_scope: request.request_scope,
                generation: generation.revision() as i64,
                body: &text,
            })
            .await
            .map_err(comm_err)?;
        // Provenance: the reply travels as `session:<recipient>`, its author is the human.
        let original = self
            .store
            .owner_answer(m.reply_to, m.session, &text)
            .await
            .map_err(comm_err)?;
        self.rt
            .publish(AgentEvent::MessageDelivered {
                session: m.session,
                from: "you".into(),
                text: text.clone(),
                contact: false,
            })
            .await;
        let wait_settled = self.settle_wait_and_emit(&original).await;
        let mut taken = wait_settled;
        if let Some(reply_text) = original.reply.as_deref() {
            taken |= self.settle_reply_waits(
                sender,
                m.session,
                m.reply_to,
                reply.id,
                reply_text,
                !wait_settled,
            );
        }
        if taken {
            let settled = self
                .store
                .consume_exchange_direct(reply.id, sender, generation.revision() as i64)
                .await
                .map_err(comm_err)?
                .unwrap_or(reply);
            self.peer_changed(&settled).await;
            self.peer_changed(&original).await;
            return Ok(settled);
        }
        // Nobody waits any more: the answer is delivered once as correlated input.
        self.peer_changed(&reply).await;
        let record = self
            .store
            .peer_record(sender, reply.id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "unknown message".to_string())?;
        self.enqueued.insert(reply.id);
        if let Err(reason) = self.enqueue_peer(record, generation, false, false).await {
            self.enqueued.remove(&reply.id);
            let failed = self
                .store
                .fail_exchange(reply.id, &reason)
                .await
                .unwrap_or(reply);
            self.peer_changed(&failed).await;
            return Err(reason);
        }
        Ok(reply)
    }
}

impl Message<PeerContext> for Agents {
    type Reply = String;

    async fn handle(&mut self, m: PeerContext, _: &mut Context<Self, Self::Reply>) -> String {
        self.peer_context(m.session)
    }
}
