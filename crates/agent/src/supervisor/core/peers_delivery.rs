impl Agents {
    /// The owner's intake of a forwarded peer message (69 P): the ordinary
    /// [`Self::deliver`] path from the envelope's sender to `session`, under
    /// the envelope's id and this engine's policy. Refused when the row is
    /// not ours (the sender's replica was stale) — never a take.
    pub(crate) async fn peer_deliver(
        &mut self,
        m: PeerDeliver,
    ) -> Result<PeerReceipt, PeerDeliverError> {
        let row = self
            .store
            .session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown peer `session:{}`", m.session))?;
        if !row.here {
            return Err(
                format!("session:{} is owned by {}, not here", m.session, row.owner).into(),
            );
        }
        // 183 §6.5, §6.2, §11.4: a forwarded message must come from the engine that owns its
        // sender, from a machine this one has not switched off, past this engine's ceiling.
        if let Some(fwd) = m.forwarder.as_deref() {
            let owner = self
                .store
                .session(m.envelope.from)
                .await
                .map_err(|e| e.to_string())?
                .map(|r| r.owner);
            let refusal = if owner.as_deref() != Some(fwd) {
                Some(MeshRefusal::NotOwner {
                    engine: engine_label(fwd).await,
                    from: m.envelope.from,
                })
            } else if mesh::messaging_off(fwd) {
                let me = mesh::self_name();
                Some(MeshRefusal::Messaging {
                    from: engine_label(fwd).await,
                    to: me.clone(),
                    on: me,
                })
            } else if !self
                .communication
                .0
                .read()
                .state(None)
                .is_ok_and(|s| s.global)
            {
                Some(MeshRefusal::Off {
                    engine: mesh::self_name(),
                })
            } else {
                None
            };
            match refusal {
                Some(r @ MeshRefusal::NotOwner { .. }) => {
                    return Err(PeerDeliverError::NotOwner(r));
                }
                Some(r) => {
                    return Err(
                        format!("send_message: {}: {r}", tools::communication::DISABLED).into(),
                    );
                }
                None => {}
            }
        }
        // The sender is a replicated row: its lineage must be known to the
        // policy before `route` (as `resolve` does for the recipient).
        self.mirror(m.envelope.from).await;
        let PeerEnvelope {
            id,
            from,
            text,
            reply_to,
            request_id,
            chain,
        } = m.envelope;
        // 183 §6.5: `enqueue_peer` bounds the chain from the sender's count.
        self.inbound_chain = Some((id, chain));
        let d = self
            .deliver(
                Deliver {
                    from,
                    to: format!("session:{}", m.session),
                    text,
                    await_reply: false,
                    reply_to,
                    request_id,
                    admitted: CancellationToken::new(),
                },
                Some(id),
            )
            .await;
        self.inbound_chain = None;
        Ok(d?.receipt)
    }

    /// `(owner engine id)` when `session`'s replicated row is owned by
    /// another engine (69 P); `None` for ours, unowned or unknown — today's
    /// local path.
    pub(crate) async fn remote_owner(&self, session: SessionId) -> Option<String> {
        self.store
            .session(session)
            .await
            .ok()
            .flatten()
            .filter(|row| !row.here && !row.owner.is_empty())
            .map(|row| row.owner)
    }

    /// The mesh transport, fetched once from the replica actor (tests inject it).
    pub(crate) async fn transport(&mut self) -> Option<Arc<dyn replica::Transport>> {
        if self.transport.is_none() {
            self.transport = match replica::actor() {
                Some(r) => r.ask(replica::GetTransport).await.ok().flatten(),
                None => None,
            };
        }
        self.transport.clone()
    }

    /// Hand an accepted exchange to the owner of `to` (69 P): one
    /// `peer_deliver` over `theuth/rpc/1`. The receipt stays `accepted`
    /// when the owner's intake committed (a waiter is registered as for a
    /// local recipient); otherwise it is `failed` with [`peer_mesh::Failure`]'s
    /// text — the sender reads a normal receipt either way.
    /// ponytail: inline (in the mailbox) for the child-result paths; `send_message`'s own
    /// `Deliver` runs the leg off the mailbox (183 §6.3), and these could too given an actor ref.
    async fn forward_peer(
        &mut self,
        owner: String,
        to: SessionId,
        m: &Deliver,
        body: String,
        receipt: PeerReceipt,
        generation: Generation,
    ) -> Result<Delivered, String> {
        let (d, job) = self
            .forward_prepare(owner, to, m, body, receipt, generation)
            .await?;
        let result = job.run().await;
        Ok(self.forward_settled(d, result).await)
    }

    /// 183 §6.3, in the mailbox: the envelope (with the sender's chain, §6.5) and, when
    /// `await_reply`, the waiter registered before the network leg so a fast reply finds it.
    /// 183 §6.2: refused (the exchange `failed`) when this engine switched the owner's
    /// machine off.
    async fn forward_prepare(
        &mut self,
        owner: String,
        to: SessionId,
        m: &Deliver,
        body: String,
        receipt: PeerReceipt,
        generation: Generation,
    ) -> Result<(Delivered, ForwardJob), String> {
        // Nothing here will consume it.
        self.enqueued.remove(&receipt.id);
        let refused = if mesh::messaging_off(&owner) {
            let me = mesh::self_name();
            Some(format!(
                "denied: send_message: {}: {}",
                tools::communication::DISABLED,
                MeshRefusal::Messaging {
                    from: me.clone(),
                    to: engine_label(&owner).await,
                    on: me,
                }
            ))
        } else {
            None
        };
        let reply = match refused {
            Some(why) => Err(why),
            None => if m.await_reply {
                self.wait_and_emit(m.from, receipt.to.clone(), receipt.id, generation)
                    .await
                    .map(Some)
            } else {
                Ok(None)
            },
        };
        let reply = match reply {
            Ok(r) => r,
            Err(why) => {
                if let Ok(failed) = self.store.fail_exchange(receipt.id, &why).await {
                    self.peer_changed(&failed).await;
                }
                return Err(why);
            }
        };
        let envelope = PeerEnvelope {
            id: receipt.id,
            from: m.from,
            text: body,
            reply_to: m.reply_to,
            request_id: m.request_id.clone(),
            chain: self.ledger.chain(m.from),
        };
        let job = ForwardJob {
            transport: self.transport().await,
            owner,
            to,
            envelope,
        };
        Ok((Delivered { receipt, reply }, job))
    }

    /// 183 §6.3, back in the mailbox: a forward that did not commit fails the receipt and
    /// drops its waiter. One that timed out after the owner already answered keeps the reply.
    async fn forward_settled(&mut self, d: Delivered, result: Result<(), String>) -> Delivered {
        let id = d.receipt.id;
        match result {
            Ok(()) => d,
            Err(_) if d.reply.is_some() && !self.waits.contains_key(&id) => d,
            Err(error) => {
                if let Some(w) = self.waits.remove(&id) {
                    self.bound.retain(|_, b| *b != id);
                    self.emit_activity_changed(w.session).await;
                }
                let failed = self
                    .store
                    .fail_exchange(id, &error)
                    .await
                    .unwrap_or(d.receipt);
                self.peer_changed(&failed).await;
                Delivered {
                    receipt: failed,
                    reply: None,
                }
            }
        }
    }

    /// [`Deliver`]'s body, the forward leg included (tests, [`Self::peer_deliver`]).
    /// `id`: the message id when another engine minted it; minted by the store otherwise.
    pub(crate) async fn deliver(
        &mut self,
        m: Deliver,
        id: Option<Uuid>,
    ) -> Result<Delivered, String> {
        match self.deliver_step(m, id).await? {
            Step::Done(d) => Ok(d),
            Step::InFlight(id) => Ok(Delivered {
                receipt: self
                    .store
                    .exchange_receipt(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "unknown message".to_string())?,
                reply: None,
            }),
            Step::Forward(d, job) => {
                let result = job.run().await;
                Ok(self.forward_settled(d, result).await)
            }
        }
    }

    /// Whether the installed roster knows `agent` (false without a roster).
    fn is_rostered(&self, agent: &str) -> bool {
        self.identity.as_ref().is_some_and(|i| i.rostered(agent))
    }

    /// The refusal for `peer:<alias>` when a2a is off and `alias` is no contact: a
    /// local desk of that name is addressed `agent:<alias>` / `session:<id>`
    /// (the id when the desk's session is known), anything else is an unknown
    /// remote peer.
    async fn peer_prefix_hint(&self, alias: &str) -> String {
        let desk = self.store.desk_session(alias).await.ok().flatten();
        let Some(desk) = desk else {
            if self.is_rostered(alias) {
                return format!(
                    "peer:{alias} is for external A2A peers; {alias} is a roster agent with no live desk session yet, so agent:{alias} has nothing to deliver to until its desk opens"
                );
            }
            return format!(
                "peer:{alias}: unknown remote peer (a2a is also off; discover_peers() lists local sessions)"
            );
        };
        let live = self
            .store
            .session(desk)
            .await
            .ok()
            .flatten()
            .is_some_and(|r| !r.archived);
        let by_id = if live {
            format!(" or session:{desk}")
        } else {
            String::new()
        };
        format!("peer:{alias} is for external A2A peers; use agent:{alias}{by_id}")
    }

    /// [`Self::deliver`] up to the network leg, which it returns undone (183 §6.3).
    async fn deliver_step(&mut self, m: Deliver, id: Option<Uuid>) -> Result<Step, String> {
        let revoked = || {
            format!(
                "send_message: {}: {}",
                tools::communication::DISABLED,
                tools::communication::Disabled::Revoked
            )
        };
        if m.admitted.is_cancelled() {
            return Err(revoked());
        }
        let body = self.redact(&m.text).into_owned();
        if body.len() > PEER_TEXT_MAX {
            return Err(format!("message exceeds {PEER_TEXT_MAX} bytes"));
        }
        let to = match self.resolve(m.from, &m.to).await? {
            Target::Uplink => return self.uplink(&m, body).await.map(Step::Done),
            Target::Remote(alias) => {
                let contact = self.network.is_contact(&alias);
                let generation = match self.remote_generation(m.from, contact) {
                    Ok(g) => g,
                    // a2a off and not a contact: say what `peer:<x>` is not, before
                    // the bare "network communication is off" (gap 5b).
                    Err(PolicyError::NetworkDisabled) => {
                        return Err(self.peer_prefix_hint(&alias).await);
                    }
                    Err(e) => return Err(e.to_string()),
                };
                if m.admitted.is_cancelled() {
                    return Err(revoked());
                }
                let receipt = self
                    .network_send(
                        m.from,
                        &alias,
                        &body,
                        m.request_id.as_deref(),
                        m.reply_to,
                        m.await_reply,
                    )
                    .await?;
                let reply = match (m.await_reply, receipt.state) {
                    (true, PeerMessageState::Accepted) => Some(
                        self.wait_and_emit(m.from, receipt.to.clone(), receipt.id, generation)
                            .await?,
                    ),
                    _ => None,
                };
                return Ok(Step::Done(Delivered { receipt, reply }));
            }
            Target::Local(to) => to,
        };
        // The guard drops at the end of this statement; `route_error` reads.
        let routed = self.communication.0.write().route(m.from, to);
        let generation = routed.map_err(|e| self.route_error(m.from, to, e))?;
        // Admission after the route (50 §8 item 2): the tool's own token is
        // what an off→on between approval and dispatch cannot revive.
        if m.admitted.is_cancelled() {
            return Err(revoked());
        }
        if m.await_reply
            && (self.waits.len() >= WAITS_PER_HARNESS
                || self.waits.values().filter(|w| w.session == m.from).count() >= WAITS_PER_SESSION)
        {
            return Err("busy: too many replies awaited; let one resolve first".into());
        }
        // A reply inherits the request scope of what it answers (50 §6.3).
        let scope = match m.reply_to {
            Some(r) => {
                self.store
                    .peer_record(m.from, r)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "unknown message".to_string())?
                    .request_scope
            }
            None => None,
        };
        let (from_key, to_key) = (format!("session:{}", m.from), format!("session:{to}"));
        let accept = AcceptExchange {
            sender: &from_key,
            recipient: &to_key,
            sender_session: Some(m.from),
            recipient_session: Some(to),
            request_id: m.request_id.as_deref(),
            reply_to: m.reply_to,
            request_scope: scope,
            generation: generation.revision() as i64,
            body: &body,
        };
        let receipt = match id {
            Some(id) => self.store.accept_exchange_as(id, &accept).await,
            None => self.store.accept_exchange(&accept).await,
        }
        .map_err(comm_err)?;
        if self.forwarding.contains_key(&receipt.id) {
            return Ok(Step::InFlight(receipt.id));
        }
        if receipt.state != PeerMessageState::Accepted || !self.enqueued.insert(receipt.id) {
            // A retried request_id: the existing outcome, nothing sent again.
            return Ok(Step::Done(Delivered {
                receipt,
                reply: None,
            }));
        }
        self.peer_changed(&receipt).await;
        // An answer to a request its recipient awaits completes that tool
        // call (50 §5.3); the store verified the reversed endpoints.
        if let Some(request) = m.reply_to
            && self
                .waits
                .get(&request)
                .is_some_and(|w| w.session == to && w.to == from_key)
        {
            // A bound turn's explicit reply is the result of that request.
            if let Some(t) = self.ledger.turn_of(m.from)
                && self.bound.get(&(m.from, t)) == Some(&request)
            {
                self.delivered.insert((m.from, t), to);
            }
            let original = self
                .store
                .exchange_receipt(request)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "unknown message".to_string())?;
            if self.settle_wait_and_emit(&original).await {
                // `send_message{await_reply}` already consumed this reply; pass
                // `take_ownership = false` so a cancelled `wait_peer` cannot
                // flip it back to `accepted`.
                self.settle_reply_waits(to, m.from, request, receipt.id, &body, false);
                let settled = self
                    .store
                    .consume_exchange_direct(receipt.id, to, generation.revision() as i64)
                    .await
                    .map_err(comm_err)?
                    .unwrap_or_else(|| receipt.clone());
                self.enqueued.remove(&receipt.id);
                self.peer_changed(&settled).await;
                self.peer_changed(&original).await;
                let reply = if m.await_reply {
                    Some(
                        self.wait_and_emit(m.from, to_key, settled.id, generation)
                            .await?,
                    )
                } else {
                    None
                };
                return Ok(Step::Done(Delivered {
                    receipt: settled,
                    reply,
                }));
            }
        }
        // A caller blocked in `wait_peer(to, until=["replied:<request>"])`
        // takes the matching reply directly, matching `send_message{await_reply}`:
        // mark the reply exchange `consumed` and skip `enqueue_peer` so no
        // duplicate `<message>` wakes the caller a second time.
        //
        // Crash window (after `consume_exchange_direct`, before `call_finished`):
        // `Turn::resume_started` replays the `Risk::ReadOnly` `wait_peer` call
        // at boot, where Step 1 (`latest_reply_from`, `state IN ('accepted', 'consumed')`)
        // returns this reply immediately; if the turn is superseded instead, the
        // row remains readable via `peer_message` or a later `wait_peer`.
        if let Some(request) = m.reply_to
            && self.settle_reply_waits(to, m.from, request, receipt.id, &body, true)
        {
            if let Some(t) = self.ledger.turn_of(m.from)
                && self.bound.get(&(m.from, t)) == Some(&request)
            {
                self.delivered.insert((m.from, t), to);
            }
            let settled = self
                .store
                .consume_exchange_direct(receipt.id, to, generation.revision() as i64)
                .await
                .map_err(comm_err)?
                .unwrap_or_else(|| receipt.clone());
            self.enqueued.remove(&receipt.id);
            self.peer_changed(&settled).await;
            if let Ok(Some(original)) = self.store.exchange_receipt(request).await {
                self.peer_changed(&original).await;
            }
            let reply = if m.await_reply {
                Some(
                    self.wait_and_emit(m.from, to_key, settled.id, generation)
                        .await?,
                )
            } else {
                None
            };
            return Ok(Step::Done(Delivered {
                receipt: settled,
                reply,
            }));
        }
        // 69 P: the recipient lives on another engine — its owner runs the
        // intake; nothing here is woken.
        let is_child_to_parent = self
            .sessions
            .get(&m.from)
            .and_then(|l| l.parent.as_ref())
            .is_some_and(|(p, _)| *p == to);
        if let Some(owner) = self.remote_owner(to).await {
            let dedup_body = (is_child_to_parent && !m.await_reply).then(|| body.clone());
            let (d, job) = self
                .forward_prepare(owner, to, &m, body, receipt, generation)
                .await?;
            if let Some(dedup_body) = dedup_body {
                self.child_delivery
                    .entry(m.from)
                    .or_default()
                    .last_delivered = Some(dedup_body);
            }
            return Ok(Step::Forward(d, job));
        }
        let record = self
            .store
            .peer_record(to, receipt.id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "unknown message".to_string())?;
        if let Err(reason) = self
            .enqueue_peer(record, generation.clone(), false, m.await_reply)
            .await
        {
            self.enqueued.remove(&receipt.id);
            let failed = self
                .store
                .fail_exchange(receipt.id, &reason)
                .await
                .unwrap_or(receipt);
            self.peer_changed(&failed).await;
            return Err(reason);
        }
        if is_child_to_parent && !m.await_reply {
            self.child_delivery
                .entry(m.from)
                .or_default()
                .last_delivered = Some(body);
        }
        let reply = if m.await_reply {
            Some(
                self.wait_and_emit(m.from, to_key, receipt.id, generation)
                    .await?,
            )
        } else {
            None
        };
        Ok(Step::Done(Delivered { receipt, reply }))
    }
}

/// 183 §11.4: a machine as a refusal names it — its mesh name, else a short id.
async fn engine_label(id: &str) -> String {
    peer_mesh::engine_name(&peer_mesh::engine_names().await.1, id)
}

/// The network leg of a forwarded peer message (69 P): one `peer_deliver` over
/// `theuth/rpc/1` and, on failure, the receipt's error text. Runs off the mailbox (183 §6.3).
struct ForwardJob {
    transport: Option<Arc<dyn replica::Transport>>,
    owner: String,
    to: SessionId,
    envelope: PeerEnvelope,
}

impl ForwardJob {
    /// `Err(receipt error)` when the owner's intake did not commit.
    async fn run(self) -> Result<(), String> {
        let outcome = match &self.transport {
            Some(t) => {
                let owner = replica::PeerId(self.owner.clone());
                peer_mesh::forward(t.as_ref(), &owner, self.to, &self.envelope)
                    .await
                    .map(drop)
            }
            None => Err(peer_mesh::Failure::Unreachable {
                owner: self.owner.clone(),
                why: "mesh not running".into(),
            }),
        };
        outcome.map_err(|f| {
            tracing::info!(session = %self.to, id = %self.envelope.id, "peer message not forwarded: {f:?}");
            f.receipt_error()
        })
    }
}

