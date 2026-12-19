impl Agents {
    /// 183 R1 (S1): the row's agent-messaging opt-out (`sessions.communication
    /// = 0`) onto the live policy, both ways. The row is the truth after a
    /// restart or a move, and an opt-in written on another engine must not
    /// leave a stale opt-out here (A→B→A). The setter writes the row first.
    async fn sync_opt_out(&self, id: SessionId) {
        let Ok(Some((_, communication))) = self.store.session_settings(id).await else {
            return;
        };
        let out = communication == Some(false);
        let mut p = self.communication.0.write();
        if p.state(Some(id)).is_ok_and(|s| s.opted_out != out) {
            let _ = p.set_session(id, !out);
        }
    }

}

impl Agents {
    /// Publish [`PeerMessageChanged`] to each local participant of `receipt`, with the exchange's ends and whether
    /// it is a child's final result (208 D6). The sender read runs in a spawned task, never on this actor (176);
    /// the changes of one exchange still publish in call order (each task waits for its predecessor's). A failed
    /// read publishes to the recipient with `from` empty: the event stays a refetch trigger, and the graph ignores
    /// an exchange without both ends rather than guessing one.
    pub(crate) async fn peer_changed(&self, receipt: &PeerReceipt) {
        type Chain = HashMap<Uuid, (u64, tokio::sync::oneshot::Receiver<()>)>;
        static ORDER: std::sync::LazyLock<parking_lot::Mutex<Chain>> =
            std::sync::LazyLock::new(Default::default);
        static TICKET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = receipt.id;
        let ticket = TICKET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (done, rx) = tokio::sync::oneshot::channel();
        let prev = ORDER.lock().insert(id, (ticket, rx)).map(|(_, r)| r);
        let (store, rt, state, to) = (
            self.store.clone(),
            self.rt.clone(),
            receipt.state,
            receipt.to.clone(),
        );
        tokio::spawn(async move {
            if let Some(prev) = prev {
                // A dropped predecessor (panic) resolves too.
                let _ = prev.await;
            }
            let mut parties: Vec<SessionId> = PeerAddress::local(&to).into_iter().collect();
            let (mut from, mut result) = (String::new(), false);
            match store.exchange_sender(id).await {
                Ok(Some((sender, request_id))) => {
                    if let Some(s) = PeerAddress::local(&sender).filter(|s| !parties.contains(s)) {
                        parties.push(s);
                    }
                    result = request_id.starts_with("result:");
                    from = sender;
                }
                Ok(None) => {}
                Err(e) => tracing::error!(%id, "exchange_sender: {e:#}"),
            }
            for session in parties {
                rt.publish(PeerMessageChanged {
                    session,
                    id,
                    state,
                    from: from.clone(),
                    to: to.clone(),
                    result,
                })
                .await;
            }
            let _ = done.send(());
            let mut order = ORDER.lock();
            if order.get(&id).is_some_and(|(t, _)| *t == ticket) {
                order.remove(&id);
            }
        });
    }

    /// Publish the policy change for `session` (`None` = global).
    async fn communication_changed(&self, session: Option<SessionId>) {
        let revision = self.communication.0.read().revision();
        self.rt
            .publish(CommunicationChanged { session, revision })
            .await;
    }

    /// A policy mutation that cancels generations, run behind the intake
    /// barrier (50 §8): runners hold [`PEER_INTAKE`] read across
    /// `generation.live()` + `consume_exchange`, so no consumption that saw a
    /// live generation can commit after the tokens moved, and the registry
    /// refuses new admissions from the shared tokens at once. The caller
    /// then suppresses accepted input, drops queued runner inputs and
    /// expires waits before it replies.
    pub(crate) async fn revoking<R>(&self, f: impl FnOnce(&mut Policy) -> R) -> R {
        let _barrier = PEER_INTAKE.write().await;
        f(&mut self.communication.0.write())
    }

    /// 186 (D9): `session`'s peer-chain count, what a full contact message carries.
    pub(crate) fn chain_of(&self, session: SessionId) -> u32 {
        self.ledger.chain(session)
    }

    /// 186: `id` is handed to a runner now (`false`: already queued in this process).
    pub(crate) fn claim_enqueued(&mut self, id: Uuid) -> bool {
        self.enqueued.insert(id)
    }

    /// 186: the claim of [`Self::claim_enqueued`] failed before any runner took it.
    pub(crate) fn unclaim_enqueued(&mut self, id: Uuid) {
        self.enqueued.remove(&id);
    }

    /// 186 (D9): [`Self::enqueue_peer`] (unscoped) of a message from another engine that
    /// carries its sender's chain count, bounded as a mesh peer's (183 §6.5).
    pub(crate) async fn enqueue_peer_chained(
        &mut self,
        record: PeerRecord,
        generation: Generation,
        chain: u32,
    ) -> Result<(), String> {
        self.inbound_chain = Some((record.receipt.id, chain));
        let r = self.enqueue_peer(record, generation, false, false).await;
        self.inbound_chain = None;
        r
    }

    /// Schedule an accepted exchange into its local recipient (50 §7): the
    /// row exists and is `accepted`; the recipient must be a stored session
    /// (never created here), native when `isolated` (an A2A task scope needs
    /// native request ownership). The 47 ticket is admitted before the
    /// actor `ask`, which runs off this mailbox; a refused ask fails the
    /// exchange and releases the ticket through [`PeerIntakeFailed`].
    pub(crate) async fn enqueue_peer(
        &mut self,
        record: PeerRecord,
        generation: Generation,
        isolated: bool,
        reply_expected: bool,
    ) -> Result<(), String> {
        let to = PeerAddress::local(&record.receipt.to).ok_or("recipient is not local")?;
        // 245: a restarted session is never woken again: what was bound for it (accepted
        // before the restart, or held while it ran) goes to the session that replaced it.
        let (record, generation, to) = match self.successor_of(to).await {
            Some(next) => {
                let (record, generation) = self.readdress_to_successor(&record, to, next, false).await?;
                (record, generation, next)
            }
            None => (record, generation, to),
        };
        if !generation.live() {
            return Err(format!(
                "{}: route revoked before intake",
                tools::communication::DISABLED
            ));
        }
        let row = self
            .store
            .session(to)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown peer `session:{to}`"))?;
        if row.kind == SessionKind::Advisor {
            return Err(format!("`session:{to}` is not a peer"));
        }
        if row.kind == SessionKind::Observed || row.observed.is_some() {
            return Err(format!("`session:{to}`: {OBSERVED_PEER}"));
        }
        if isolated && row.agent.is_some() {
            return Err("an external harness cannot own an A2A task scope".into());
        }
        // Messaging an archived subagent child unarchives it automatically so it
        // returns to the sidebar, children list, and default peer directory.
        if row.parent.is_some() && row.kind != SessionKind::Stream && row.archived {
            self.unarchive_child_on_message(to, row.project.clone())
                .await;
        }
        // The chain bound follows the initiating request across sessions
        // (50 §8): a local sender's chain is inherited; a sender on another
        // engine sends its count with the envelope (183 §6.5).
        let sender = PeerAddress::local(&record.from);
        let carried = self
            .inbound_chain
            .filter(|(id, _)| *id == record.receipt.id)
            .map_or(0, |(_, n)| n);
        let limit = self.peer_chain_limit();
        if self.ledger.chain_exhausted_for(sender, to, carried, limit) {
            return Err(crate::communication::chain_limit_error(limit));
        }
        // Master kill switch (`pause_all`): hold cross-tree / non-owner peer
        // exchanges without waking an actor; within-tree messages and child
        // results inside the SAME owner-driven tree flow directly.
        let in_owner_tree =
            sender.is_some_and(|from| self.rt.pause_all_gate().same_owner_driven_tree(from, to));
        if self.rt.is_paused_all() && !in_owner_tree {
            let scope = record.request_scope;
            let ticket = self.ledger.admit_chained(to, None, sender, carried);
            if let Some(scope) = scope
                && !self.network_input_queued(scope, ticket).await
            {
                self.ledger.release(to, ticket);
                return Err("canceled: the request scope is closed".into());
            }
            self.hold_while_paused(
                to,
                Held::Peer(Box::new(PeerInput {
                    record,
                    generation,
                    ticket,
                    request_scope: scope,
                    isolated,
                    reply_expected,
                })),
            );
            return Ok(());
        }
        // 179 D6: no actor for a paused agent's tree — the accepted exchange
        // waits for `ResumeTree`.
        let actor = match self.paused_root(to).await {
            Some(root) => Err(root),
            None => Ok(self.actor(to).await?),
        };
        let scope = record.request_scope;
        let ticket = self.ledger.admit_chained(to, None, sender, carried);
        if let Some(scope) = scope
            && !self.network_input_queued(scope, ticket).await
        {
            // The scope's work from admission until it enters a turn (50
            // §6.3); a cancelled scope takes no more input.
            self.ledger.release(to, ticket);
            return Err("canceled: the request scope is closed".into());
        }
        // Quiet children (B2): when a child accepts input it did not produce
        // itself (parent follow-up, peer message, owner answer — not a message
        // from itself or its own descendant subtree), reset dedup now and defer
        // clearing suppressed state until the ticket is actually consumed into
        // a real turn (so failed intake / withdrawn input cannot drop a
        // suppressed final).
        let from_own_subtree = sender.is_some_and(|s| self.is_in_subtree(to, s));
        if !from_own_subtree && let Some(d) = self.child_delivery.get_mut(&to) {
            d.reset_for_new_input(ticket.id);
        }
        let input = PeerInput {
            record,
            generation,
            ticket,
            request_scope: scope,
            isolated,
            reply_expected,
        };
        // The recipient's brief waits for a permit (01 §2.6): held, so the
        // brief stays its first input and no bounded turn races the permit.
        if let Some(q) = self.queued.get_mut(&to) {
            q.held.push(Held::Peer(Box::new(input)));
            return Ok(());
        }
        let actor = match actor {
            Ok(actor) => actor,
            Err(root) => {
                self.hold(root, to, Held::Peer(Box::new(input)));
                return Ok(());
            }
        };
        // 146 D9: the harness owes work from this hand-off on.
        #[cfg(not(target_os = "ios"))]
        if let LiveActor::Acp(_) = &actor {
            self.acp_journal_open(to, "peer", &input.record.text, Some(&input.record.from))
                .await;
        }
        // 176 A1: a child mid park probe may stop before reading it.
        if let Some(held) = self.parking.get_mut(&to) {
            held.push(Held::Peer(Box::new(input)));
            return Ok(());
        }
        self.offer_peer(actor, to, input, in_owner_tree);
        Ok(())
    }

    /// 245: re-address `record`, bound for `old`, to `next` (the session `RestartWithProfiles`
    /// replaced `old` with), admitted again under the route as it is now, and return it as
    /// `next`'s record with that route's generation for [`Self::enqueue_peer`]. `consumed`: also
    /// a message `old` already read in a turn the restart cancelled. Only a local sender's
    /// unscoped message follows; an A2A task scope stays bound to `old` and is refused.
    pub(crate) async fn readdress_to_successor(
        &mut self,
        record: &PeerRecord,
        old: SessionId,
        next: SessionId,
        consumed: bool,
    ) -> Result<(PeerRecord, Generation), String> {
        let id = record.receipt.id;
        let from = PeerAddress::local(&record.from)
            .filter(|_| record.request_scope.is_none())
            .ok_or_else(|| {
                format!("session:{old} was restarted as session:{next}; this message cannot follow it")
            })?;
        self.mirror(from).await;
        self.mirror(next).await;
        let generation = self
            .communication
            .0
            .write()
            .route(from, next)
            .map_err(|e| e.to_string())?;
        let moved = self
            .store
            .readdress_exchange(id, old, next, generation.revision() as i64, consumed)
            .await
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| format!("message {id} is no longer pending for session:{old}"))?;
        Ok((moved, generation))
    }

    /// The `ask` half of [`Self::enqueue_peer`], off this mailbox; a refusal
    /// comes back as [`PeerIntakeFailed`].
    fn offer_peer(&self, actor: LiveActor, to: SessionId, input: PeerInput, allow_paused: bool) {
        let id = input.record.receipt.id;
        let ticket = input.ticket;
        let me = ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten();
        tokio::spawn(async move {
            let Err(reason) = actor.ask_peer(input, allow_paused).await else {
                return;
            };
            match me {
                Some(me) => {
                    let _ = me
                        .tell(PeerIntakeFailed {
                            session: to,
                            id,
                            ticket,
                            reason,
                        })
                        .await;
                }
                None => tracing::error!(session = %to, %id, "peer intake refused: {reason}"),
            }
        });
    }

    /// Cancel one request scope in `session` (50 §8): queued input of that
    /// scope never starts, its in-flight turn is signalled, and so is every
    /// child the scope spawned (50 §6.3) — a queued first turn never starts,
    /// a running one stops, and its result is dropped by
    /// [`Self::child_finished`] whenever it lands. The cancelled turns'
    /// exact waits expire (50 §5.3). Unrelated turns, children and waits
    /// are untouched. Task rows transition through the store by their
    /// owner, only once the owned work has stopped.
    pub(crate) async fn cancel_peer_scope(
        &mut self,
        session: SessionId,
        scope: Uuid,
    ) -> Result<(), String> {
        let owner = match self.live(session) {
            Some(LiveActor::Native(a)) => a
                .tell(CancelPeerScope { scope })
                .await
                .map_err(|e| e.to_string()),
            #[cfg(not(target_os = "ios"))]
            Some(LiveActor::Acp(_)) => Err(NOT_NATIVE.into()),
            None => Ok(()),
        };
        let children: Vec<SessionId> = self
            .owned_children
            .iter()
            .filter(|(_, o)| o.scope == scope && !o.cancelled)
            .map(|(id, _)| *id)
            .collect();
        for &child in &children {
            self.owned_children
                .get_mut(&child)
                .expect("listed")
                .cancelled = true;
            // Stop control (47 §4.3): candidates admitted before this are stale.
            self.ledger.bump(child);
            self.drop_queued(child).await;
            match self.live(child) {
                // Its first turn runs under the inherited scope: the same
                // exact signal, in flight or still queued.
                Some(LiveActor::Native(a)) => {
                    let _ = a.tell(CancelPeerScope { scope }).await;
                }
                #[cfg(not(target_os = "ios"))]
                Some(acp @ LiveActor::Acp(_)) => acp.tell_cancel(None).await,
                None => {}
            }
        }
        // Only the scope's own turn awaits under `session`; a private turn
        // running there now keeps its waits.
        let owner_scoped = self.network_turn_scope(session) == Some(scope);
        self.expire_waits("cancelled", |w| {
            (owner_scoped && w.session == session) || children.contains(&w.session)
        });
        owner
    }

}

impl Agents {
    /// Resolve a native `Session` actor to run a title-model approval explanation on:
    /// try `session` → `root_session` → `"theuth"` desk session (matching `polish_target`),
    /// so approvals from ACP children or nil sessions still get explained (design doc 239 §2.2).
    async fn explain_target(
        &mut self,
        session: SessionId,
        root_session: Option<SessionId>,
    ) -> Result<ActorRef<Session>, String> {
        let mut candidates = Vec::with_capacity(3);
        let nil = SessionId(Uuid::nil());
        if session != nil {
            candidates.push(session);
        }
        if let Some(root) = root_session
            && root != nil
            && !candidates.contains(&root)
        {
            candidates.push(root);
        }
        if let Ok(Some(desk)) = self.store.desk_session("theuth").await
            && !candidates.contains(&desk)
        {
            candidates.push(desk);
        }
        for id in candidates {
            if let Some(live) = self.sessions.get(&id)
                && let Ok(actor) = live.actor.native()
            {
                return Ok(actor.clone());
            }
            if let Ok((_, live)) = self.session(Some(id), None, None, (None, None)).await
                && let Ok(actor) = live.native()
            {
                return Ok(actor.clone());
            }
        }
        Err("no session".to_owned())
    }

    async fn explain_context(
        &self,
        session: SessionId,
        root_session: Option<SessionId>,
    ) -> crate::approval_explain::ExplainContext {
        let row = self.store.session(session).await.ok().flatten();
        let cwd = tools::seat::cwd(session)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| row.as_ref().and_then(|r| r.cwd.clone()));
        let session_title = row.map(|r| r.title).filter(|t| !t.is_empty());
        let last_user_message = self
            .last_user_messages
            .get(&session)
            .or_else(|| root_session.and_then(|r| self.last_user_messages.get(&r)))
            .cloned();
        crate::approval_explain::ExplainContext {
            cwd,
            session_title,
            last_user_message,
        }
    }

    async fn spawn_single_explain(
        &mut self,
        req: ApprovalRequested,
        settings: tools::ApprovalUxSettings,
        force: bool,
    ) {
        let rt = self.rt.clone();
        let tracker = self.explain_tracker.clone();
        let ctx = self.explain_context(req.session, req.root_session).await;
        // Skip resolving a model target if this call will be dropped as Off or Obvious.
        let needs_model = (force || settings.explain_mode != tools::ApprovalExplainMode::Off)
            && (force
                || !settings.skip_obvious
                || !tools::is_obvious_approval(&req.tool, &req.args, req.risk));
        let target = if needs_model {
            Some(self.explain_target(req.session, req.root_session).await)
        } else {
            None
        };
        tokio::spawn(async move {
            crate::approval_explain::execute_single_explain(
                req,
                ctx,
                settings,
                force,
                tracker,
                move |system, user, budget, max_tokens, cancel| async move {
                    let actor = match target {
                        Some(Ok(a)) => a,
                        Some(Err(e)) => return Err(e),
                        None => return Err("no session".to_owned()),
                    };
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
    }
}

impl Agents {
    /// Live `agent.peer_chain_limit` (`0` = no limit; values `1..16` treated as 16 with a warn).
    pub(crate) fn peer_chain_limit(&self) -> u32 {
        crate::communication::effective_peer_chain_limit(self.cfg.peer_chain_limit)
    }

    /// Persist `agent.peer_chain_limit` (`0` = no limit; `1..16` rejected) and apply live.
    /// A failed config write is an error and changes nothing.
    pub(crate) fn set_peer_chain_limit(&mut self, limit: u32) -> Result<u32, String> {
        let limit = crate::communication::validate_peer_chain_limit(limit)?;
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_config_value(&path, "agent", "peer_chain_limit", &limit.to_string())
            .map_err(|e| format!("config.yaml: {e}"))?;
        Arc::make_mut(&mut self.cfg).peer_chain_limit = limit;
        Ok(limit)
    }
}

impl Agents {
    /// `send_message{to: "parent"}` from a root a remote theuth opened (67
    /// §8): out over the node conn its parent holds, as a [`PeerUplink`] the
    /// ACP relay carries. The exchange is recorded on the parent (its
    /// `Deliver` from the child's row); here only the sender's own switch is
    /// checked, and a reply cannot be awaited — the parent's answer arrives
    /// as an ordinary prompt.
    async fn uplink(&mut self, m: &Deliver, body: String) -> Result<Delivered, String> {
        self.communication
            .0
            .read()
            .enabled(m.from)
            .map_err(|e| format!("send_message: {}: {e}", tools::communication::DISABLED))?;
        if m.await_reply {
            return Err(
                "await_reply is not available for a remote parent; its answer arrives as a <message>"
                    .into(),
            );
        }
        let id = Uuid::now_v7();
        self.rt
            .publish(PeerUplink {
                session: m.from,
                id,
                reply_to: m.reply_to,
                text: body,
            })
            .await;
        Ok(Delivered {
            receipt: PeerReceipt {
                id,
                to: "parent".to_owned(),
                state: PeerMessageState::Accepted,
                reply_to: m.reply_to,
                reply: None,
                task_id: None,
                error: None,
                answered_by: None,
            },
            reply: None,
        })
    }
}

impl Agents {
    /// 183 §6.1 (D3, D6): with `agent.communication` absent (source `default` or `mesh`) the
    /// ceiling is on exactly while this engine has a paired machine (`paired`, `None` = no
    /// mesh yet) or, Z3-R2, a contact (a lone engine with contacts can message them). An
    /// explicit value (`config`, `env`, `command`) is never touched.
    pub(crate) async fn mesh_default(&mut self, paired: Option<usize>) {
        let paired = paired.or(self.network.last_paired());
        let Some(n) = paired else { return };
        self.network.set_last_paired(n);
        let Ok(s) = self.communication.0.read().state(None) else {
            return;
        };
        let contacts = self.network.contact_count();
        let on = n > 0 || contacts > 0;
        if !matches!(s.source.as_str(), "default" | "mesh") || s.global == on {
            return;
        }
        tracing::info!(
            "agent.communication unset: {} ({n} paired machine(s), {contacts} contact(s))",
            if on {
                "on in this mesh"
            } else {
                "off, no paired machine or contact"
            }
        );
        self.revoking(|p| p.set_global(on, if on { "mesh" } else { "default" }))
            .await;
        // As `SetCommunication`: settle what the invalidated generations carried.
        self.revoke(None).await;
        self.communication_changed(None).await;
    }
}

impl Agents {
    /// [`PeerRead::fetch`] then [`Self::directory_from`] in one go.
    #[cfg(test)]
    async fn directory(&mut self, session: SessionId) -> Result<Vec<PeerInfo>, String> {
        let read = PeerRead::fetch(&self.store, &self.communication, session).await?;
        self.directory_from(session, read, false)
    }

    /// The full permitted directory for `session` (50 §5.1) in stable order:
    /// same-tree sessions (parent, children, siblings, ancestors,
    /// descendants), then other `owner` roots and their trees when this
    /// root is `owner`, then configured remotes. Each local candidate passes
    /// [`Policy::route`]; nothing dormant is woken and no network is probed.
    /// Every row is mirrored first, so `route` never fails on a dangling link.
    /// Archived sessions are excluded unless `include_archived` is `true`.
    fn directory_from(
        &mut self,
        session: SessionId,
        read: PeerRead,
        include_archived: bool,
    ) -> Result<Vec<PeerInfo>, String> {
        let PeerRead {
            rows,
            lineages,
            engines,
            counts,
            details,
        } = read;
        for (id, lineage) in lineages {
            self.apply_lineage(id, lineage);
        }
        let root = {
            let p = self.communication.0.read();
            p.enabled(session).map_err(|e| e.to_string())?;
            p.root_of(session).map_err(|e| e.to_string())?
        };
        let me_parent = rows.iter().find(|r| r.id == session).and_then(|r| r.parent);
        // 69 P: engine display names, asked once; rows owned elsewhere are
        // `remote` (no activity here — their owner would know), ours carry
        // this engine's name for symmetry.
        let (me_name, names) = engines;
        // 183 §6.6: which owners are connected now, for `reachable` on remote rows.
        let connected = mesh::connected_ids().unwrap_or_default();
        // Rows keep their session id for the activity lookup, which runs once
        // the policy guard is released.
        let mut same = Vec::new();
        let mut other = Vec::new();
        {
            let mut p = self.communication.0.write();
            for r in &rows {
                if (!include_archived && r.archived)
                    || r.id == session
                    || p.route(session, r.id).is_err()
                {
                    continue;
                }
                let Ok(their_root) = p.root_of(r.id) else {
                    continue;
                };
                let relationship = if their_root != root {
                    PeerRelationship::Root
                } else if Some(r.id) == me_parent {
                    PeerRelationship::Parent
                } else if r.parent == Some(session) {
                    PeerRelationship::Child
                } else if r.parent.is_some() && r.parent == me_parent {
                    PeerRelationship::Sibling
                } else if descends(&rows, r.id, session) {
                    PeerRelationship::Descendant
                } else if descends(&rows, session, r.id) {
                    PeerRelationship::Ancestor
                } else {
                    // Same tree, another branch: reachable like a descendant.
                    PeerRelationship::Descendant
                };
                let name = if their_root == root {
                    r.name
                        .clone()
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| short(r.id))
                } else if r.id == their_root {
                    p.state(Some(their_root))
                        .ok()
                        .and_then(|s| s.alias)
                        .unwrap_or_else(|| short(r.id))
                } else {
                    r.name
                        .clone()
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| short(r.id))
                };
                let kind = self.row_kind(r);
                let remote = !r.here && !r.owner.is_empty();
                let state = if remote {
                    PeerState::Remote
                } else {
                    self.row_state(r.id)
                };
                let title = (!r.title.trim().is_empty()).then(|| r.title.clone());
                let project = r.project.clone().filter(|s| !s.trim().is_empty());
                let parent = r.parent.map(|id| format!("session:{id}"));
                let row_root = (their_root != r.id).then(|| format!("session:{their_root}"));
                let info = PeerInfo {
                    address: format!("session:{}", r.id),
                    name,
                    kind,
                    relationship,
                    state,
                    // 141 D10: a watch-only child is listed, never messaged.
                    send: r.observed.is_none(),
                    // An external harness cannot call theuth peer tools (50
                    // §6.4); a node child can, back over its conn (67 §8).
                    reply: kind != PeerKind::Acp && r.observed.is_none(),
                    stream: false,
                    activity: None,
                    title,
                    tags: r.tags.clone(),
                    engine: Some(if remote {
                        peer_mesh::engine_name(&names, &r.owner)
                    } else {
                        me_name.clone()
                    }),
                    // 183 §6.6: whether the owner is connected now.
                    reachable: remote.then(|| connected.contains(&r.owner)),
                    project,
                    parent,
                    root: row_root,
                };
                if their_root == root {
                    same.push((r.id, info));
                } else {
                    other.push((r.id, info));
                }
            }
        }
        same.extend(other);
        // Remote rows have no activity here: their owner's engine would know.
        let mut activity = self.view().activity_of_rows_with_details(
            rows.iter().filter(|r| r.here || r.owner.is_empty()),
            &counts,
            &details,
        );
        let now = Instant::now();
        let mut out: Vec<PeerInfo> = same
            .into_iter()
            .map(|(id, mut info)| {
                if info.state != PeerState::Remote {
                    info.activity = activity
                        .remove(&id)
                        .map(|a| peer_activity(a, self.activity.stalled_secs(id, now)));
                }
                info
            })
            .collect();
        // 67 §8: the session on another engine that opened this root, first —
        // it is the only peer `parent` names here, and nothing else lists it.
        if let Some(p) = self.remote_parent.get(&session) {
            out.insert(0, remote_parent_row(p));
        }
        out.extend(self.network.remote_peers(root));
        Ok(out)
    }

    /// A row's backend as a directory shows it.
    fn row_kind(&self, r: &SessionSummary) -> PeerKind {
        match &r.agent {
            None => PeerKind::Native,
            // `"<node>"` is a theuth there and answers back over its
            // conn (67 §8); `"<harness>@<node>"` is that harness, which
            // has no peer tools, like a local one.
            Some(a)
                if crate::peers::parse_agent(a).is_ok_and(|(h, e)| {
                    h.is_none() && self.nodes.read().is_ok_and(|n| n.contains_key(e))
                }) =>
            {
                PeerKind::Node
            }
            Some(_) => PeerKind::Acp,
        }
    }

    /// The coarse liveness of a session this engine owns.
    fn row_state(&self, id: SessionId) -> PeerState {
        if self.approvals.contains_key(&id) || self.running.contains(&id) {
            PeerState::Running
        } else if self.waits.values().any(|w| w.session == id) {
            PeerState::Awaiting
        } else if self.live(id).is_some() {
            PeerState::Idle
        } else {
            PeerState::Stored
        }
    }

    /// 200 (D5, the live half) of `row`, a session this engine owns whose lineage is
    /// mirrored: `Policy::reachable_from_owner` and no contact's inbox on it or its root;
    /// `sendable` when ordinary unscoped peer intake takes it (not observed, its tree not
    /// paused). The row half is the caller's.
    pub(crate) fn full_access_live(
        &self,
        row: &SessionSummary,
    ) -> crate::communication::network::access::Eligibility {
        let (visible, root) = {
            let p = self.communication.0.read();
            let root = p.root_of(row.id).ok();
            (p.reachable_from_owner(row.id), root)
        };
        let inbox = |s: SessionId| self.network.contact_inbox(s);
        let visible = visible && !inbox(row.id) && root.is_some_and(|r| !inbox(r));
        let paused =
            self.paused.contains_key(&row.id) || root.is_some_and(|r| self.paused.contains_key(&r));
        let observed = row.kind == SessionKind::Observed || row.observed.is_some();
        crate::communication::network::access::Eligibility {
            visible,
            sendable: visible && !observed && !paused,
        }
    }
}

impl Agents {
    /// Identity lines of a subagent (design doc 07 §10), or of a root a
    /// remote theuth opened (67 §8); `""` for any other root session.
    fn peer_context(&self, session: SessionId) -> String {
        // 125 §4.2: the advisor is told nothing about peers and has no `send_message`.
        if self.advisors.contains(&session) {
            return String::new();
        }
        if let Some(p) = self.remote_parent.get(&session) {
            let engine = p.engine.as_deref().unwrap_or("another engine");
            return format!(
                "## Peers\nYou were opened by session {} on engine {engine} (address it as `parent`; send_message to it, its messages reach you as <message> inputs).\nYour final message is delivered to it when your turn ends.",
                p.session
            );
        }
        // 238: a desk stream shares its desk's byte-identical system prompt (no subagent
        // `## Peers` block; stream identity and siblings arrive in the volatile input suffix).
        if self
            .sessions
            .get(&session)
            .is_some_and(|l| l.kind == SessionKind::Stream)
        {
            return String::new();
        }
        match self.sessions.get(&session).and_then(|l| l.parent.as_ref()) {
            Some((parent, name)) => format!(
                "## Peers\nYou are `{name}`, a subagent of session {parent} (address it as `parent`).\nYour final message is delivered to the parent when your turn ends."
            ),
            None => String::new(),
        }
    }

    fn skills_dir(&self) -> std::path::PathBuf {
        skills::dir(&self.rt.data_dir)
    }
}

/// The `parent` row of a root a remote theuth opened (67 §8): addressed as
/// `parent`, answerable, never dormant or woken by listing.
fn remote_parent_row(p: &RemoteParent) -> PeerInfo {
    PeerInfo {
        address: "parent".to_owned(),
        name: match &p.engine {
            Some(e) => format!("parent (session {} on {e})", p.session),
            None => format!("parent (session {})", p.session),
        },
        kind: PeerKind::Parent,
        relationship: PeerRelationship::Parent,
        state: PeerState::Idle,
        send: true,
        reply: true,
        stream: false,
        activity: None,
        title: None,
        tags: Vec::new(),
        engine: p.engine.clone(),
        reachable: None,
        project: None,
        parent: None,
        root: None,
    }
}

/// `s` is a strict descendant of `ancestor` among `rows`.
fn descends(rows: &[SessionSummary], mut s: SessionId, ancestor: SessionId) -> bool {
    for _ in 0..rows.len() {
        match rows.iter().find(|r| r.id == s).and_then(|r| r.parent) {
            Some(p) if p == ancestor => return true,
            Some(p) => s = p,
            None => return false,
        }
    }
    false
}

