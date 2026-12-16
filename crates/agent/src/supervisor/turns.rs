//! Input admission, steering, queued input, undo/redo and turn edits.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;


impl Message<SendInput> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(&mut self, m: SendInput, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.self_ref.get_or_insert_with(|| ctx.actor_ref().clone());
        self.human_input_with_origin(
            m.session,
            m.id,
            m.text,
            m.files,
            m.channel,
            m.delivery,
            InputOrigin::External,
            m.origin,
        )
        .await
    }
}

impl Message<OwnerSendInput> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        OwnerSendInput(m): OwnerSendInput,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.self_ref.get_or_insert_with(|| ctx.actor_ref().clone());
        self.human_input_with_origin(
            m.session,
            m.id,
            m.text,
            m.files,
            m.channel,
            m.delivery,
            InputOrigin::Owner,
            m.origin,
        )
        .await
    }
}

impl Message<crate::LateAnswer> for Agents {
    type Reply = Result<(), String>;

    /// 132 D6: the journal's `questions` row names the session and carries the
    /// `AskRequested` payload; the answers become one user message on that
    /// session, routed like a chat prompt. An unknown or payload-less row is a no-op.
    async fn handle(
        &mut self,
        m: crate::LateAnswer,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let row = self
            .store
            .question_get(&m.id.0.to_string())
            .await
            .map_err(|e| format!("store: {e:#}"))?;
        let Some(row) = row else { return Ok(()) };
        let Ok(asked) = serde_json::from_value::<tools::AskRequested>(row.payload) else {
            return Ok(());
        };
        let text = tools::late_answer_text(&asked.questions, &m.answers);
        if text.is_empty() {
            return Ok(());
        }
        self.human_input_with_origin(
            Some(row.session),
            None,
            text,
            Vec::new(),
            None,
            Delivery::default(),
            InputOrigin::Owner,
            Some(crate::InputOrigin::User),
        )
        .await
        .map(|_| ())
    }
}

impl Message<Steer> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Steer, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.human_input_with_origin(
            Some(m.session),
            Some(m.id),
            m.text,
            m.files,
            m.channel,
            m.delivery,
            InputOrigin::External,
            m.origin,
        )
        .await
        .map(|_| ())
    }
}

impl Message<OwnerSteer> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        OwnerSteer(m): OwnerSteer,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.human_input_with_origin(
            Some(m.session),
            Some(m.id),
            m.text,
            m.files,
            m.channel,
            m.delivery,
            InputOrigin::Owner,
            m.origin,
        )
        .await
        .map(|_| ())
    }
}

impl Message<Withdraw> for Agents {
    type Reply = Result<String, String>;

    async fn handle(&mut self, m: Withdraw, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.withdraw_input(m.session, m.id).await
    }
}

impl Message<QueueReleaseHeld> for Agents {
    type Reply = Vec<InputId>;

    async fn handle(
        &mut self,
        m: QueueReleaseHeld,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self.live(m.session) {
            Some(LiveActor::Native(a)) => {
                a.ask(ReleaseHeld { ids: m.ids }).await.unwrap_or_default()
            }
            #[cfg(not(target_os = "ios"))]
            Some(LiveActor::Acp(a)) => a.ask(ReleaseHeld { ids: m.ids }).await.unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

impl Message<QueueDiscardHeld> for Agents {
    type Reply = Vec<InputId>;

    /// Drops the held inputs through [`Self::withdraw_input`], so each leaves exactly as a
    /// withdrawn one does (`InputWithdrawn`, ticket cleared); an id that is not held is never
    /// touched, so this cannot drop a queued input that would still run.
    async fn handle(
        &mut self,
        m: QueueDiscardHeld,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let held = self.held_ids(m.session).await;
        let mut dropped = Vec::new();
        for id in held {
            if m.ids.as_ref().is_some_and(|ids| !ids.contains(&id)) {
                continue;
            }
            if self.withdraw_input(m.session, id).await.is_ok() {
                dropped.push(id);
            }
        }
        dropped
    }
}

impl Message<SetTalk> for Agents {
    type Reply = ();

    /// 145 §0.3–0.4. `open: true` and `live: None` release what was parked;
    /// `open: false` with items held for coalescing re-arms the cap. The
    /// registry learns the session's promotion delay (`None` switches
    /// promotion off).
    async fn handle(&mut self, m: SetTalk, ctx: &mut Context<Self, Self::Reply>) {
        let sid = m.session;
        let after = match m.live {
            Some(live) => {
                let me = ctx.actor_ref().clone();
                let t = self.talk.entry(sid).or_insert_with(|| Talk {
                    live,
                    parked: Vec::new(),
                    timer: None,
                    epoch: 0,
                    me,
                });
                let was_open = t.live.open;
                t.live = live;
                if live.open {
                    self.release_parked(sid).await;
                } else if was_open && !t.parked.is_empty() {
                    t.arm(sid, TALK_PARK_CAP_MS);
                }
                live.promote_after_ms.map(Duration::from_millis)
            }
            None => {
                if let Some(mut t) = self.talk.remove(&sid) {
                    let parked = t.take();
                    self.route_parked(sid, parked).await;
                }
                None
            }
        };
        // No "What's next?" suggestions on spoken turns while the talk lasts.
        let talking = self.talk.contains_key(&sid);
        if let Some(Ok(native)) = self.live(sid).map(LiveActor::native) {
            let _ = native.tell(SetTalking(talking)).await;
        }
        if let Ok(Some(reg)) = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR) {
            let _ = reg
                .tell(SetPromoteAfter {
                    session: sid,
                    after,
                })
                .await;
        }
    }
}

impl Message<ReleaseParked> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ReleaseParked, _: &mut Context<Self, Self::Reply>) {
        if self
            .talk
            .get(&m.session)
            .is_some_and(|t| t.epoch == m.epoch)
        {
            self.release_parked(m.session).await;
        }
    }
}

impl Message<ListQueued> for Agents {
    type Reply = Vec<QueuedInput>;

    async fn handle(&mut self, m: ListQueued, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let mut out = match self.live(m.session) {
            Some(LiveActor::Native(actor)) => actor.ask(QueuedInputs).await.unwrap_or_default(),
            #[cfg(not(target_os = "ios"))]
            Some(LiveActor::Acp(actor)) => actor.ask(QueuedInputs).await.unwrap_or_default(),
            None => Vec::new(),
        };
        out.extend(self.pause_all_queued_views(m.session));
        out
    }
}

impl Message<Undo> for Agents {
    type Reply = Result<String, String>;

    async fn handle(&mut self, m: Undo, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.search.invalidate();
        self.ledger.bump(m.session);
        self.actor(m.session)
            .await?
            .native()?
            .ask(UndoTurn)
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<Redo> for Agents {
    type Reply = Result<String, String>;

    async fn handle(&mut self, m: Redo, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.search.invalidate();
        self.ledger.bump(m.session);
        self.actor(m.session)
            .await?
            .native()?
            .ask(RedoTurn)
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<Regenerate> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Regenerate, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            return Err(runtime::PAUSED_ERROR.into());
        }
        self.check_session_project_active(m.session).await?;
        self.search.invalidate();
        let actor = self.actor(m.session).await?.native()?.clone();
        // A rewind invalidates old candidates; the replayed opener is the
        // human's request again (fresh budget). The loop drops the ticket
        // with a refused restart, so release it on `Err`.
        self.ledger.bump(m.session);
        let ticket = self.ledger.admit(m.session, InputOrigin::External, None);
        let r = actor
            .ask(RestartTurn {
                turn: m.turn,
                input: None,
                ticket: Some(ticket),
            })
            .await
            .map_err(|e| e.to_string());
        if r.is_err() {
            self.ledger.release(m.session, ticket);
            self.recheck_suppressed_for(m.session).await;
        } else if let Some(d) = self.child_delivery.get_mut(&m.session) {
            d.reset_all();
        }
        r
    }
}

impl Message<EditTurn> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: EditTurn, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            return Err(runtime::PAUSED_ERROR.into());
        }
        self.check_session_project_active(m.session).await?;
        check_files(&m.files).await?;
        self.search.invalidate();
        let actor = self.actor(m.session).await?.native()?.clone();
        // As `Regenerate`: rewind, then the edited text is a fresh human request.
        self.ledger.bump(m.session);
        let ticket = self.ledger.admit(m.session, InputOrigin::External, None);
        let r = actor
            .ask(RestartTurn {
                turn: m.turn,
                input: Some((m.text, m.files)),
                ticket: Some(ticket),
            })
            .await
            .map_err(|e| e.to_string());
        if r.is_err() {
            self.ledger.release(m.session, ticket);
            self.recheck_suppressed_for(m.session).await;
        } else if let Some(d) = self.child_delivery.get_mut(&m.session) {
            d.reset_all();
        }
        r
    }
}

/// 220: off the mailbox — the session's side call takes up to its 20 s budget.
impl Message<CellPromote> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<crate::rpc_turns::CellPromotion, String>>;

    async fn handle(
        &mut self,
        m: CellPromote,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let actor = match self
            .actor(m.session)
            .await
            .and_then(|a| a.native().cloned())
        {
            Ok(actor) => actor,
            Err(e) => {
                tx.send(Err(e));
                return reply;
            }
        };
        tokio::spawn(async move {
            tx.send(
                actor
                    .ask(PromoteFence {
                        seq: Some(m.seq),
                        ordinal: m.fence,
                        body: Some(m.body),
                        auto: false,
                        digest: None,
                        reason: "user",
                    })
                    .await
                    .map_err(|e| e.to_string()),
            );
        });
        reply
    }
}

/// `tell` (220): a session rewrote a reply's fence as a cell in place — the RPC's or the
/// automatic nudge. A context edit like [`TrimAssistant`]: cached searches and admitted
/// candidates are stale.
pub(crate) struct CellPromoted {
    pub session: SessionId,
}

impl Message<CellPromoted> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: CellPromoted, _: &mut Context<Self, Self::Reply>) {
        self.search.invalidate();
        self.ledger.bump(m.session);
    }
}

impl Message<TrimAssistant> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: TrimAssistant,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.search.invalidate();
        // A context edit: candidates admitted against the full reply are stale.
        self.ledger.bump(m.session);
        self.actor(m.session)
            .await?
            .native()?
            .ask(TrimTurn {
                turn: m.turn,
                keep: m.keep,
            })
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<ForkSession> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        m: ForkSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if let Some(&root) = self.private_member.get(&m.session) {
            return self.fork_private(root, m, ctx.actor_ref().clone()).await;
        }
        let row = self
            .store
            .session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no such session".to_string())?;
        if row.agent.is_some() {
            // The transcript is a translation; the harness owns the state (design doc 29 §3).
            return Err("cannot fork an external harness session".into());
        }
        let id = self
            .store
            .fork(m.session, m.through, m.reply)
            .await
            .map_err(|e| e.to_string())?;
        // 235: copy log-mode markers (within the cut) and previous_mode best-effort
        // so the fork renders the same marker view and `/log off` knows where to return.
        if row.memory == MemoryMode::Log {
            match self.store.last_message_seq(id).await {
                Ok(Some(max_seq)) => {
                    if let Err(e) = self.log_index.copy_for_fork(m.session, id, max_seq).await {
                        tracing::warn!(
                            src = %m.session,
                            fork = %id,
                            "log_index copy_for_fork: {e:#}"
                        );
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(
                        src = %m.session,
                        fork = %id,
                        "log_index fork last_message_seq: {e:#}"
                    );
                }
            }
        }
        // 233 §4.2 #12: if the copied root project is archived, clear it so the
        // fork is immediately usable instead of stranded under the archive guard.
        if let Ok(Some(forked)) = self.store.session(id).await
            && let Some(project) = forked.project.as_deref()
            && tools::project_gate::is_project_archived(project)
        {
            match self.store.set_project(id, None).await {
                Ok(_) => {
                    tracing::info!(
                        session = %id,
                        source = %m.session,
                        archived_project = %project,
                        "cleared archived project on forked session"
                    );
                }
                Err(e) => {
                    tracing::error!(session = %id, "clear archived project on fork: {e:#}");
                }
            }
        }
        // A fork is a new root (50 §2.1): the source root's scope, no alias,
        // opted out when the source is effectively off; nothing peer-related
        // is copied (exchanges, tasks, waits).
        self.mirror(m.session).await;
        let (scope, opted_out) = {
            let mut p = self.communication.0.write();
            match p.record_fork(m.session, id) {
                Ok(()) => (
                    p.root_of(id)
                        .ok()
                        .and_then(|r| p.state(Some(r)).ok())
                        .map(|s| s.scope),
                    p.state(Some(id)).is_ok_and(|s| s.opted_out),
                ),
                Err(e) => {
                    tracing::error!(session = %id, "record_fork: {e}");
                    (None, false)
                }
            }
        };
        // 183 R1 (S2): the fork's opt-out on its row, as the setter writes
        // it, so a restart (or the row sync in `mirror`) keeps it off.
        if opted_out && let Err(e) = self.store.set_session_communication(id, Some(false)).await {
            tracing::error!(session = %id, "set_session_communication: {e:#}");
        }
        if let Some(scope) = scope.filter(|s| *s != PeerScope::Isolated)
            && let Err(e) = self.store.set_root_scope(id, scope, None).await
        {
            tracing::error!(session = %id, "set_root_scope: {e:#}");
        }
        self.search.invalidate();
        Ok(id)
    }
}

impl Message<ForkStream> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        m: ForkStream,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if self.private_member.contains_key(&m.desk) {
            return Err("cannot fork stream from private session".into());
        }
        let before_seq = self.running_turn_seq.get(&m.desk).copied();
        let (id, last_seq) = self
            .store
            .fork_stream_before(m.desk, &m.label, before_seq)
            .await
            .map_err(|e| e.to_string())?;
        self.stream_owners.insert(id, m.desk);
        self.sync_child_defaults();
        if let Some(max_seq) = last_seq
            && let Err(e) = self.log_index.copy_for_fork(m.desk, id, max_seq).await
        {
            tracing::warn!(
                desk = %m.desk,
                stream = %id,
                "fork_stream log_index copy_for_fork: {e:#}"
            );
        }
        // 238 D2/D6: register the stream as a communication child of `desk`
        // (NOT `record_fork`) so stream 0 and all streams share one communication
        // root and discover/message each other via `discover_peers` / `send_message`.
        self.mirror(m.desk).await;
        if let Err(e) = self.communication.0.write().record_child(id, m.desk) {
            tracing::error!(session = %id, desk = %m.desk, "fork_stream record_child: {e}");
        }
        self.search.invalidate();
        let model = match self.store.session(m.desk).await {
            Ok(Some(row)) => view::effective_model(&row, self.requested_models.get(&m.desk)),
            _ => String::new(),
        };
        self.rt
            .publish(AgentEvent::StreamForked {
                desk: m.desk,
                stream: id,
                label: m.label,
                fork_seq: last_seq,
                model,
            })
            .await;
        Ok(id)
    }
}

impl Message<DeliverNote> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: DeliverNote, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.deliver_note(m.session, m.text)
            .await
            .map_err(|_| "session unavailable for passive note".to_owned())
    }
}

impl Message<AppendDeskLedger> for Agents {
    type Reply = Result<String, String>;

    async fn handle(
        &mut self,
        m: AppendDeskLedger,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let gen_ = self
            .store
            .endless_generation(m.desk)
            .await
            .ok()
            .flatten()
            .map_or(1, |g| g.n);
        let entry = self
            .store
            .ledger_add(
                m.desk,
                m.section,
                &m.text,
                gen_,
                m.stream.as_deref(),
                m.closed,
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(entry.id)
    }
}

impl Message<Cancel> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: Cancel, _: &mut Context<Self, Self::Reply>) {
        self.cancel(m).await;
    }
}
