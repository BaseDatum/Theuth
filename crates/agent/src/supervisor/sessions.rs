//! Session create/load/list/rename/delete, history rendering and session context.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;

impl Message<NewRootSession> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        m: NewRootSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let id = self.new_root(m.cwd.as_deref(), m.scope, None, None).await?;
        let memory = self.resolve_chat_memory(None, Retention::Durable);
        self.apply_durable_memory(id, memory).await?;
        Ok(id)
    }
}

impl Message<DurableStore> for Agents {
    type Reply = Store;

    async fn handle(&mut self, _: DurableStore, _: &mut Context<Self, Self::Reply>) -> Store {
        self.store.clone()
    }
}

impl Message<crate::StoreFor> for Agents {
    type Reply = Store;

    async fn handle(&mut self, m: crate::StoreFor, _: &mut Context<Self, Self::Reply>) -> Store {
        self.store_for(m.0).clone()
    }
}

impl Message<UnloadSession> for Agents {
    type Reply = bool;

    async fn handle(&mut self, m: UnloadSession, _: &mut Context<Self, Self::Reply>) -> bool {
        self.unload_session(m.session).await
    }
}

impl Message<TeardownEnvSession> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: TeardownEnvSession, _: &mut Context<Self, Self::Reply>) {
        if let Some(jobs) = ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
            .ok()
            .flatten()
        {
            let _ = jobs.ask(tools::KillEnvJobs { session: m.session }).await;
        }
        if let Some(mcp) = ActorRef::<tools::Mcp>::lookup(tools::MCP_ACTOR)
            .ok()
            .flatten()
        {
            let _ = mcp
                .ask(tools::CloseSessionEnvMcp { session: m.session })
                .await;
        }
        #[cfg(not(target_os = "ios"))]
        if matches!(
            self.sessions.get(&m.session).map(|l| &l.actor),
            Some(LiveActor::Acp(_))
        ) {
            self.unload_session(m.session).await;
        }
    }
}

impl Message<ActorStopped> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ActorStopped, _: &mut Context<Self, Self::Reply>) {
        // Only act if this exact stopped actor is still the live entry for
        // `m.session` — if `unload_session` / `session_drained` already removed
        // it (and released its ledger state) or a newer actor replaced it,
        // ignore. Keep the `self.sessions` entry so any in-flight `TurnFinished`
        // on the event bus can still resolve its parent link.
        let Some(parent) = self
            .sessions
            .get(&m.session)
            .filter(|l| l.actor.id() == m.actor_id)
            .map(|l| l.parent.as_ref().map(|(p, _)| *p))
        else {
            return;
        };
        self.release_stopped_actor_ledger(m.session, false).await;
        if self.ledger.is_idle(m.session) {
            self.running.remove(&m.session);
            self.running_turn_seq.remove(&m.session);
            if let Some(timer) = self.child_turns.remove(&m.session).and_then(|ct| ct.timer) {
                timer.abort();
            }
            self.recheck_suppressed_for(m.session).await;
            if let Some(p) = parent {
                self.recheck_suppressed_for(p).await;
            }
        }
    }
}

impl Message<ListSessions> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<SessionSummary>>;

    /// The durable session list with each row's live `running` flag; 176
    /// E1: read off the mailbox, `running` as of this handler.
    async fn handle(
        &mut self,
        _: ListSessions,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (store, running) = (self.store.clone(), self.running.clone());
        ctx.spawn(async move {
            let mut rows = store.list_sessions().await.unwrap_or_else(|e| {
                tracing::error!("list sessions: {e:#}");
                Vec::new()
            });
            for r in &mut rows {
                r.running = running.contains(&r.id);
            }
            let connected = mesh::connected_ids();
            if let Err(e) = store
                .mark_remote_running(&mut rows, connected.as_deref())
                .await
            {
                tracing::warn!("list sessions: remote running: {e:#}");
            }
            rows
        })
    }
}

impl Message<Ancestors> for Agents {
    type Reply = Vec<AncestorInfo>;

    async fn handle(
        &mut self,
        m: Ancestors,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<AncestorInfo> {
        let mut chain = Vec::new();
        let mut id = m.session;
        loop {
            let parent = self.sessions.get(&id).and_then(|l| l.parent.clone());
            chain.push(AncestorInfo {
                id,
                title: None,
                name: parent.as_ref().map(|(_, n)| n.clone()),
            });
            match parent {
                Some((p, _)) if chain.len() < 32 => id = p,
                _ => break,
            }
        }
        // Titles live in sqlite only; one read for the root, the conversation the user knows.
        if let Some(root) = chain.last_mut() {
            root.title = self
                .store_for(root.id)
                .session(root.id)
                .await
                .ok()
                .flatten()
                .map(|s| s.title)
                .filter(|t| !t.trim().is_empty());
        }
        chain
    }
}

impl Message<ReadSession> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<SessionRead, String>>;

    /// 176 E1: the transcript is read and rendered off the mailbox.
    async fn handle(
        &mut self,
        m: ReadSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // 51 §4.2 / 66 §9: a private tree's sessions are readable only from
        // inside that tree; everything durable is readable from anywhere.
        let target_root = self.private_member.get(&m.session);
        if target_root.is_some() && target_root != self.private_member.get(&m.caller) {
            return ctx.reply(Err(format!(
                "session {} is private to another tree",
                m.session
            )));
        }
        let store = self.store_for(m.session).clone();
        let retention = self.retention_of(m.session);
        ctx.spawn(async move { read_session(&store, m.session, retention).await })
    }
}

/// [`ReadSession`]'s reads once the caller may see `session`.
async fn read_session(
    store: &Store,
    session: SessionId,
    retention: Retention,
) -> Result<SessionRead, String> {
    let mut summary = store
        .session(session)
        .await
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| format!("session {session} not found"))?;
    // 125 §4.2: an advisor's transcript is readable by nobody else.
    if summary.kind == SessionKind::Advisor {
        return Err(format!("session {session} is not a peer"));
    }
    summary.retention = retention;
    let h = store
        .context_history(session)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let advisories = store.advisories(session).await.unwrap_or_default();
    let moved = store.moved(session).await.unwrap_or_default();
    let mut out = render_with(&h.messages, &h.entries, &h.thinking, &advisories, &moved);
    // Peer provenance (50 §9), as `load_session` marks it.
    if let Ok(peers) = store.peer_origins(session).await {
        mark_peers(&mut out, &peers);
    }
    // 172: channel provenance, as `load_session` marks it.
    if let Ok(channels) = store.channels(session).await {
        mark_channels(&mut out, &channels);
    }
    let spaces = crate::space_tools::spaces_for_project(store, summary.project.as_deref()).await;
    Ok(SessionRead {
        summary,
        history: out.into_iter().map(|(_, e)| e).collect(),
        spaces,
    })
}

impl Message<LoadSession> for Agents {
    type Reply = kameo::reply::DelegatedReply<Loaded>;

    /// 176 E1: the store reads and the session actor's asks run off the
    /// mailbox; only the lineage mirror and the communication state come
    /// back to it ([`Mirrored`]).
    async fn handle(
        &mut self,
        m: LoadSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let session = m.session;
        let store = self.store_for(session).clone();
        let durable = self.store.clone();
        let live = self.live(session).cloned();
        let root = self.resources_for(session).root.clone();
        let retention = self.retention_of(session);
        let known = self.communication.0.read().root_of(session).is_ok();
        let endless = self.endless.clone();
        let me = ctx.actor_ref().clone();
        ctx.spawn(async move {
            let mut loaded = load_session(m, &store, &durable, live, &root, retention).await;
            // The store's estimate prices the epochs frame: the whole raw
            // history of an endless session that never compacted.
            if loaded.context_estimate.is_some()
                && let Some(view) = endless_view_tokens(&endless, session).await
            {
                loaded.context_estimate = Some(view);
            }
            let lineage = if known {
                None
            } else {
                Some(durable.lineage(session).await)
            };
            loaded.communication = me.ask(Mirrored { session, lineage }).await.ok().flatten();
            loaded
        })
    }
}

/// `ask` (internal, 176 E1) → `Option<CommunicationState>`: apply a lineage
/// read off the mailbox (`None`: it was already known) and read `session`'s
/// switches, as [`Agents::mirror`] then `GetCommunication` would.
struct Mirrored {
    session: SessionId,
    lineage: Option<anyhow::Result<store::communication::Lineage>>,
}

impl Message<Mirrored> for Agents {
    type Reply = Option<CommunicationState>;

    async fn handle(&mut self, m: Mirrored, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if let Some(lineage) = m.lineage {
            self.apply_lineage(m.session, lineage);
        }
        self.communication.0.read().state(Some(m.session)).ok()
    }
}

/// [`LoadSession`]'s reads over the handler's snapshot; `communication` is
/// left `None` for the mailbox to fill.
///
/// A boxed future, not an `async fn`: an `async fn` body (and everything it awaits) is compiled
/// again in every crate that polls it; through this box other crates share one compiled copy.
fn load_session<'a>(
    m: LoadSession,
    store: &'a Store,
    durable: &'a Store,
    live: Option<LiveActor>,
    root: &'a Path,
    retention: Retention,
) -> futures::future::BoxFuture<'a, Loaded> {
    Box::pin(async move {
        // Raw rows and their context metadata in one consistent read (48 §5):
        // through the session actor when it is live (it owns admission and
        // fills editable/reason), from the store when no actor exists (idle
        // by construction) or the session runs on an external harness.
        let row = store.session(m.session).await.unwrap_or_else(|e| {
            tracing::error!(session = %m.session, "load session: {e:#}");
            None
        });
        let external = row.as_ref().is_some_and(|r| r.agent.is_some());
        let native = live.as_ref().and_then(|a| a.native().ok());
        // `Err(reason)` = the actor refused a settled read (busy); the store
        // still answers so the reply is honest but not installable.
        let (read, refused) = match native {
            Some(a) => match a
                .ask(ContextHistoryNow {
                    settled_only: m.settled_only,
                })
                .await
            {
                Ok(h) => (Ok(h), None),
                Err(SendError::HandlerError(busy)) => {
                    (store.context_history(m.session).await, Some(busy))
                }
                Err(e) => (Err(anyhow::anyhow!("{e}")), None),
            },
            None => (store.context_history(m.session).await, None),
        };
        let (running, resumed, queued) = match &live {
            Some(actor) => (
                actor.is_running().await,
                actor.resumed_turn().await,
                match actor {
                    LiveActor::Native(a) => a.ask(QueuedInputs).await.unwrap_or_default(),
                    #[cfg(not(target_os = "ios"))]
                    LiveActor::Acp(a) => a.ask(QueuedInputs).await.unwrap_or_default(),
                },
            ),
            None => (false, None, Vec::new()),
        };
        // 109 W5 §10.3: the open turn's state and its partial, computed before
        // history replay so closed-turn dangling calls can be repaired in place.
        let (resume, partial) = Agents::resume_state(durable, m.session, running, resumed).await;
        // ponytail: every row is read and rendered per page; a seq-ranged
        // query is the upgrade if a measured session makes this slow.
        let (history, first_seq, more, skills, context) = match read {
            Ok(h) => {
                let ContextHistory {
                    revision,
                    messages,
                    epochs,
                    entries,
                    thinking,
                    heads,
                    snapshot,
                } = h;
                // The frame is the latest epoch's tail (07 §8.4); its skills
                // are the badge (04 §2.4), read off the effective rows.
                let from = epochs.last().map_or(0, |e| e.tail_from);
                let at = messages.partition_point(|(seq, _)| *seq < from);
                let tail = &messages[at..];
                let removed = |seq: &i64| entries.get(seq).is_some_and(|e| e.removed);
                let skills = if tail.iter().any(|(seq, _)| removed(seq)) {
                    let kept: Vec<_> = tail.iter().filter(|(s, _)| !removed(s)).cloned().collect();
                    skills::in_frame(&kept)
                } else {
                    skills::in_frame(tail)
                }
                .into_iter()
                .collect();
                // A boundary sits right after the last entry completed at or
                // before `at_seq`, i.e. before the first entry past it.
                let mut dividers = epochs.iter().peekable();
                let mut out = Vec::new();
                // 125 §5.4: Advisory rows render as typed cards (`role: "advisory"`).
                let advisories = store.advisories(m.session).await.unwrap_or_default();
                let moved = store.moved(m.session).await.unwrap_or_default();
                for (seq, entry) in render_with(&messages, &entries, &thinking, &advisories, &moved)
                {
                    while let Some(e) = dividers.next_if(|e| e.at_seq < seq) {
                        out.push((e.at_seq, compacted(e, heads.get(&e.n).cloned())));
                    }
                    out.push((seq, entry));
                }
                out.extend(dividers.map(|e| (e.at_seq, compacted(e, heads.get(&e.n).cloned()))));
                // 172: the channel that delivered each user row (`messages.channel`).
                match store.channels(m.session).await {
                    Ok(channels) => mark_channels(&mut out, &channels),
                    Err(e) => tracing::error!(session = %m.session, "channels: {e:#}"),
                }
                // Load-time repair: when no turn is running and no crashed/suspended
                // turn is awaiting resume, any tool call still lacking a response
                // belongs to a closed turn and must settle in place at its original
                // seq rather than floating to the tail as a spinning card.
                if !running && resume.is_none() {
                    let mut repaired = false;
                    for (_, entry) in &mut out {
                        if let HistoryEntry::Tool { result, .. } = entry
                            && result.is_none()
                        {
                            *result = Some((ORPHANED_TOOL.to_owned(), true));
                            repaired = true;
                        }
                    }
                    if repaired {
                        out.sort_by_key(|(seq, _)| *seq);
                    }
                }
                // Durable failures sit behind their anchor's whole seq group
                // (tool siblings, a divider), so paging keeps them with it.
                match store.errors(m.session).await {
                    Ok(errors) if !errors.is_empty() => {
                        out.extend(errors.into_iter().map(|(at, text)| {
                            (
                                at,
                                HistoryEntry::Error {
                                    text,
                                    context: None,
                                },
                            )
                        }));
                        // Unfinished calls trail the transcript, regardless of
                        // their older call seq (they have no completion seq).
                        out.sort_by_key(|(seq, entry)| {
                            (
                                matches!(entry, HistoryEntry::Tool { result: None, .. }),
                                *seq,
                            )
                        });
                    }
                    Ok(_) => {}
                    Err(e) => tracing::error!(session = %m.session, "errors: {e:#}"),
                }
                // Typed provenance for replay (50 §9): this engine's consumption
                // records, else the replicated `messages.peer`, by history row.
                match store.peer_origins(m.session).await {
                    Ok(peers) => mark_peers(&mut out, &peers),
                    Err(e) => tracing::error!(session = %m.session, "peer_origins: {e:#}"),
                }
                let (mut history, first_seq, more) = page(out, m.before, m.limit);
                match store.inner_calls(m.session).await {
                    Ok(mut inner) if !inner.is_empty() => {
                        attach_inner(&mut history, &mut inner, running);
                    }
                    Ok(_) => {}
                    Err(e) => tracing::error!(session = %m.session, "inner_calls: {e:#}"),
                }
                // Design 246: attach lightweight persisted MCP App view refs for history replay.
                match store.mcp_app_refs_for_session(m.session).await {
                    Ok(refs) if !refs.is_empty() => {
                        for entry in &mut history {
                            if let HistoryEntry::Tool {
                                call_id, mcp_app, ..
                            } = entry
                                && let Some(r) = refs.get(call_id)
                            {
                                *mcp_app = Some(r.clone());
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => tracing::error!(session = %m.session, "mcp_app_refs: {e:#}"),
                }
                // Previews land under the tree's root (51 §4.5): the data
                // dir for durable, the scratch dir for private.
                materialize(&mut history, &messages, &epochs, root);
                let (editable, reason, settled) = match (&refused, native.is_some(), external) {
                    (Some(busy), _, _) => (false, Some(busy.clone()), false),
                    (None, _, true) => (false, Some(NOT_NATIVE.to_owned()), !running),
                    // The actor filled these from its own idle state.
                    (None, true, false) => (snapshot.editable, snapshot.reason, snapshot.editable),
                    // No actor: nothing runs; a removal resumes one.
                    (None, false, false) => (true, None, true),
                };
                let context = (
                    revision,
                    editable,
                    reason,
                    (!external).then_some(snapshot.estimated_tokens),
                    settled,
                );
                (history, first_seq, more, skills, context)
            }
            Err(e) => {
                tracing::error!(session = %m.session, "load session: {e:#}");
                let reason = Some(format!("load session: {e:#}"));
                (
                    Vec::new(),
                    None,
                    false,
                    Vec::new(),
                    (String::new(), false, reason, None, false),
                )
            }
        };
        let undone = store.hidden_turns(m.session).await.unwrap_or_else(|e| {
            tracing::error!(session = %m.session, "hidden_turns: {e:#}");
            0
        });
        let mesh_id = row.as_ref().and_then(|r| r.mesh_id.clone());
        let (
            model,
            effort,
            agent,
            harness_model,
            context_size,
            name,
            parent,
            project,
            kind,
            observed,
        ) = row
            .map(|r| {
                (
                    r.model,
                    r.effort,
                    r.agent,
                    r.harness_model,
                    r.context_size,
                    r.name,
                    r.parent,
                    r.project,
                    r.kind,
                    r.observed,
                )
            })
            .unwrap_or_default();
        // 75 §3: the harness's manifest, only where a harness exists.
        let harness_commands = if external {
            store.harness_commands(m.session).await.unwrap_or_else(|e| {
                tracing::error!(session = %m.session, "harness_commands: {e:#}");
                Vec::new()
            })
        } else {
            Vec::new()
        };
        let (context_revision, context_editable, context_reason, context_estimate, settled) =
            context;
        // 47 §5.1: the committed plan, independent of paging and of a running
        // turn; a failed read is `None` (unavailable), never an empty plan.
        let todos = store
            .todos(m.session)
            .await
            .map_err(|e| tracing::error!(session = %m.session, "todos: {e:#}"))
            .ok();
        let mut history = history;
        history.extend(partial);
        Loaded {
            history,
            running,
            model,
            effort,
            queued,
            undone,
            agent,
            harness_model,
            harness_commands,
            context_size,
            name,
            parent,
            skills,
            first_seq,
            more,
            context_revision,
            context_editable,
            context_reason,
            context_estimate,
            settled,
            todos,
            communication: None,
            project,
            mesh_id,
            retention,
            resume,
            kind,
            observed,
        }
    })
}

impl Message<RenameSession> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RenameSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.rename(m.session, &m.title, false).await
    }
}

impl Message<UserRenameSession> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: UserRenameSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.rename(m.session, &m.title, true).await
    }
}

impl Message<ArchiveSession> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: ArchiveSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.archive_session(m.session, m.archived).await?;
        let project = self
            .store_for(m.session)
            .session(m.session)
            .await
            .ok()
            .flatten()
            .and_then(|row| row.project);
        self.rt
            .publish(AgentEvent::SessionMetadataChanged {
                session: m.session,
                project,
            })
            .await;
        Ok(())
    }
}

impl Message<DeleteSession> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: DeleteSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        // A private member never takes the durable path (51 §4.4): the
        // whole tree closes, running turns included.
        if let Some(&root) = self.private_member.get(&m.session) {
            self.close_private(root, ctx.actor_ref().clone()).await;
            return Ok(());
        }
        if self.closing.contains(&m.session) {
            return Err("session closed".into());
        }
        let tree = self
            .store
            .descendants(m.session)
            .await
            .map_err(|e| e.to_string())?;
        let ids: Vec<SessionId> = std::iter::once(m.session)
            .chain(tree.into_iter().map(|(_, s)| s.id))
            .collect();
        if ids.iter().any(|id| self.running.contains(id)) {
            return Err("a turn is running; stop it first".into());
        }
        // Peers first (50 §7): exports and routes revoked, waits resolved,
        // accepted intake suppressed; then the rows (which drop the
        // exchanges/tasks) and the actors.
        self.mirror(m.session).await;
        self.revoking(|p| p.forget(m.session)).await;
        self.revoke(Some(m.session)).await;
        self.expire_waits("session deleted", |w| {
            ids.contains(&w.session) || PeerAddress::local(&w.to).is_some_and(|t| ids.contains(&t))
        });
        self.expire_blocking_waits("session deleted", |w| {
            ids.contains(&w.caller) || ids.contains(&w.target)
        });
        self.activity
            .consumed_by_call
            .retain(|(caller, _), _| !ids.contains(caller));
        for id in &ids {
            crate::peers::clear_enclosing_calls_for_session(*id);
            crate::invoke::clear_records_for_session(*id);
        }
        // 178 W8: before the rows go — a parent outside the tree is told once.
        child_waits::child_gone(self, &ids, "was deleted", &ids).await;
        let suppressed_ancestors: Vec<SessionId> = if self.has_suppressed_candidates() {
            self.ancestor_chain(m.session)
                .into_iter()
                .filter(|s| !ids.contains(s))
                .collect()
        } else {
            Vec::new()
        };
        let deleted_parent = self
            .sessions
            .get(&m.session)
            .and_then(|l| l.parent.as_ref().map(|(p, _)| *p))
            .or_else(|| {
                self.display_activity
                    .known_parents
                    .get(&m.session)
                    .map(|(p, _)| *p)
            });
        for id in &ids {
            self.drop_queued(*id).await;
            self.ledger.forget(*id);
            self.streams.forget_session(*id);
            self.display_activity.forget_session(*id);
            self.bound.retain(|(s, _), _| s != id);
            self.delivered.retain(|(s, _), _| s != id);
            self.turn_text.retain(|(s, _), _| s != id);
            self.child_errors.retain(|(s, _), _| s != id);
            self.owned_children.remove(id);
            self.caps.remove(id);
            self.requested_models.remove(id);
            self.child_delivery.remove(id);
            self.remote_parent.remove(id);
            self.desk_models.remove(id);
            self.desk_efforts.remove(id);
            self.stream_owners.remove(id);
            self.stream_owners.retain(|_, desk| desk != id);
            self.desk_suggestions.remove(id);
            self.desk_fallbacks.remove(id);
            #[cfg(not(target_os = "ios"))]
            self.acp_fallbacks.remove(id);
            self.sync_child_defaults();
            self.parked.remove(id);
            self.parking.remove(id);
            self.attached_terminals.remove(id);
            if let Some(live) = self.sessions.remove(id) {
                live.actor.kill().await;
            }
            self.endless.detach(*id);
            // R3-1: a durable session's zoom scratch (a private one's goes
            // with its tree's scratch root).
            crate::loop_::endless_tools::forget(&self.rt.data_dir.join("zoom"), *id);
            // 232 §17.4 L8: tear down session env dir, guard proxy, timers, and allow patterns.
            crate::env_hooks::notify_session_ended(*id).await;
        }
        if !suppressed_ancestors.is_empty() {
            self.recheck_suppressed_candidates(&suppressed_ancestors)
                .await;
        }
        if let Ok(Some(jobs)) = ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
            && jobs.is_alive()
        {
            let _ = jobs.tell(tools::DetachWatchers(ids.clone())).await;
        }
        self.communication_changed(Some(m.session)).await;
        let removed = self
            .store
            .delete_session(m.session)
            .await
            .map_err(|e| e.to_string())?;
        // Before the reply, as `RenameSession`: no search after a completed
        // delete may still list the rows.
        self.search.invalidate();
        for session in removed {
            self.rt
                .publish(AgentEvent::SessionDeleted { session })
                .await;
        }
        if let Some(parent) = deleted_parent
            && !ids.contains(&parent)
        {
            self.emit_activity_changed(parent).await;
        }
        Ok(())
    }
}

impl Message<SearchSessionPage> for Agents {
    type Reply =
        kameo::reply::DelegatedReply<Result<::search::SearchPage<search::SearchHit>, String>>;

    async fn handle(
        &mut self,
        m: SearchSessionPage,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        // Off the mailbox: a cold cache answers `indexing` and builds in its
        // own task; matching runs on a blocking thread.
        let (cache, store) = (self.search.clone(), self.store.clone());
        tokio::spawn(async move {
            tx.send(cache.page(&store, m.query, m.limit).await);
        });
        reply
    }
}

impl Message<SearchRefresh> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: SearchRefresh, _: &mut Context<Self, Self::Reply>) {
        self.search.invalidate();
    }
}

impl Message<NewSession> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(&mut self, m: NewSession, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (id, _) = self
            .session(None, None, None, (None, None))
            .await
            .map_err(|e| format!("{e:#}"))?;
        if let Some(cwd) = &m.cwd {
            self.store
                .set_cwd(id, cwd)
                .await
                .map_err(|e| format!("{e:#}"))?;
        }
        if m.unattended {
            self.store
                .set_unattended(id)
                .await
                .map_err(|e| format!("{e:#}"))?;
        }
        Ok(id)
    }
}

/// 172: put each user row's stored channel origin (`Store::channels`) on its
/// [`HistoryEntry::User`] entry.
pub(crate) fn mark_channels(
    out: &mut [(i64, HistoryEntry)],
    channels: &BTreeMap<i64, ChannelOrigin>,
) {
    for (seq, entry) in out {
        if let HistoryEntry::User { channel, .. } = entry
            && let Some(c) = channels.get(seq)
        {
            *channel = Some(c.clone());
        }
    }
}

/// 50 §9: put each user row's peer provenance (`Store::peer_origins`) on its
/// [`HistoryEntry::User`] entry.
fn mark_peers(out: &mut [(i64, HistoryEntry)], peers: &BTreeMap<i64, PeerOrigin>) {
    for (seq, entry) in out {
        if let HistoryEntry::User { peer, .. } = entry
            && let Some(o) = peers.get(seq)
        {
            *peer = Some(o.clone());
        }
    }
}

/// Collapse stored messages into UI entries tagged with the seq of the
/// message that completed them; a tool call and its response become one
/// `Tool` entry (tagged with the response's seq). Calls without a response
/// yet — the round running when the session was loaded — come last, in
/// call order, with `result: None`. `User`/`Assistant` entries carry the seq
/// of the turn opener they belong to (design doc 29 §4.3). `entries` is the
/// per-row context metadata (48 §3.3): a text entry gets its own row's, a
/// tool card its response row's, narrowed to that response's images; a
/// call still running has no stored response and so no target. `thinking`
/// is the per-row thinking time (91) the `Reasoning` entry carries.
/// `advisories` is the session's Advisory metadata (125 §5.4,
/// `Store::advisories`): such a user row becomes [`HistoryEntry::Advisory`]
/// and, like a vision note, never opens a turn.
pub(crate) fn render_with(
    messages: &[(i64, ChatMessage)],
    entries: &BTreeMap<i64, ContextEntry>,
    thinking: &BTreeMap<i64, u64>,
    advisories: &BTreeMap<i64, crate::Advisory>,
    moved: &BTreeMap<i64, crate::SessionMoved>,
) -> Vec<(i64, HistoryEntry)> {
    let mut out = Vec::new();
    // ponytail: linear scan; one round's calls, never more than a handful.
    // (call row seq, call part index, call)
    let mut pending: Vec<(i64, u32, &genai::chat::ToolCall)> = Vec::new();
    let mut current_turn: Option<i64> = None;
    // 52 §6: a typed vision note neither opens a turn nor hides the next
    // real user message's handle; the store decides from the metadata.
    let openers = store::turn_openers(messages, |s| {
        entries.get(&s).is_some_and(|e| e.vision.is_some())
            || advisories.contains_key(&s)
            || moved.contains_key(&s)
    });
    for (seq, m) in messages {
        let opens = openers.contains(seq);
        if opens {
            current_turn = Some(*seq);
        }
        let context = entries.get(seq);
        match m.role {
            ChatRole::User if advisories.contains_key(seq) => out.push((
                *seq,
                HistoryEntry::Advisory {
                    advisory: advisories[seq].clone(),
                    context: context.cloned(),
                },
            )),
            ChatRole::User if moved.contains_key(seq) => out.push((
                *seq,
                HistoryEntry::Moved {
                    moved: moved[seq].clone(),
                    context: context.cloned(),
                },
            )),
            ChatRole::User => out.push((
                *seq,
                HistoryEntry::User {
                    // 74 §3, §5: the stamp is the model's; the row's `at` is the human's clock.
                    // Inlined/pointer attachment parts render as `ContextAttachment` chips, not in the bubble.
                    text: clock::strip_owned(user_text_of(&m.content)),
                    turn: opens.then_some(*seq),
                    context: context.cloned(),
                    peer: None,
                    // 52 §6: the consultation card renders from the typed metadata.
                    vision: context.and_then(|c| c.vision.clone()),
                    // 172: set from `Store::channels` by `mark_channels`.
                    channel: None,
                },
            )),
            ChatRole::Assistant => {
                // 70 THINKING-TRACES: the thinking blocks precede the reply they led to.
                let reasoning = m.content.reasoning_contents().concat();
                if !reasoning.trim().is_empty() {
                    out.push((
                        *seq,
                        HistoryEntry::Reasoning {
                            text: reasoning,
                            turn: current_turn,
                            context: context.cloned(),
                            thinking_ms: thinking.get(seq).copied(),
                        },
                    ));
                }
                let text = text_of(&m.content);
                if !text.is_empty() {
                    out.push((
                        *seq,
                        HistoryEntry::Assistant {
                            text,
                            turn: current_turn,
                            // 197 §5.1: sources ride on the cards, fences here.
                            context: context.map(|c| ContextEntry {
                                sources: Vec::new(),
                                ..c.clone()
                            }),
                        },
                    ));
                }
                pending.extend(
                    m.content.iter().enumerate().filter_map(|(i, p)| {
                        Some((*seq, u32::try_from(i).ok()?, p.as_tool_call()?))
                    }),
                );
            }
            ChatRole::Tool => {
                let responses = m
                    .content
                    .iter()
                    .enumerate()
                    .filter_map(|(i, p)| p.as_tool_response().map(|r| (i, r)));
                for (part, r) in responses {
                    let call = pending
                        .iter()
                        .position(|(_, _, c)| c.call_id == r.call_id)
                        .map(|i| pending.remove(i));
                    let (name, args) = call.map_or(("?", &serde_json::Value::Null), |(_, _, c)| {
                        (c.fn_name.as_str(), &c.fn_arguments)
                    });
                    // 197 §5/§8: a `show`/`app`/`page_preview` card's source
                    // piece lives on its call row, which renders no entry of
                    // its own; the card carries it.
                    let sources: Vec<ContextPiece> = call
                        .and_then(|(s, at, _)| Some((entries.get(&s)?, at)))
                        .map(|(e, at)| {
                            e.sources
                                .iter()
                                .filter(|p| matches!(p.target, ContextTarget::Source { part, .. } if part == at))
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    // 23 §5: same `[image: …]` lines the live `ToolCallFinished` showed;
                    // a part named by full path is a file the tool produced.
                    let mut text = r.content.clone();
                    let mut files = Vec::new();
                    for b in &r.images {
                        text.push('\n');
                        crate::loop_::binary_tag(&mut text, b);
                        if let Some(p) =
                            b.name.as_deref().map(Path::new).filter(|p| p.is_absolute())
                        {
                            files.push(p.to_path_buf());
                        }
                    }
                    let is_error = text.starts_with("ERROR: ");
                    // Same row target for every sibling card; only this response's images.
                    let context = context.map(|c| ContextEntry {
                        attachments: c
                            .attachments
                            .iter()
                            .filter(|a| {
                                matches!(a.target, ContextTarget::Binary { part: p, .. } if p as usize == part)
                            })
                            .cloned()
                            .collect(),
                        sources,
                        ..c.clone()
                    });
                    out.push((
                        *seq,
                        HistoryEntry::Tool {
                            call_id: r.call_id.clone(),
                            name: name.to_string(),
                            args: args.clone(),
                            result: Some((text, is_error)),
                            files,
                            context,
                            mcp_app: None,
                        },
                    ));
                }
            }
            ChatRole::System => {}
        }
    }
    let last_opener = openers.last().copied();
    let mut orphaned_past = false;
    for (seq, _, c) in pending {
        // Any unresponded tool call from before the latest turn opener belongs
        // to an already-closed turn (e.g. a transient store error dropped its
        // `ChatRole::Tool` row): settle it at its original seq so it never
        // floats after newer replies as a forever-running card.
        let past_turn = last_opener.is_some_and(|op| seq < op);
        if past_turn {
            orphaned_past = true;
        }
        out.push((
            seq,
            HistoryEntry::Tool {
                call_id: c.call_id.clone(),
                name: c.fn_name.clone(),
                args: c.fn_arguments.clone(),
                result: past_turn.then(|| (ORPHANED_TOOL.to_owned(), true)),
                files: Vec::new(),
                context: None,
                mcp_app: None,
            },
        ));
    }
    if orphaned_past {
        out.sort_by_key(|(seq, entry)| {
            (
                matches!(entry, HistoryEntry::Tool { result: None, .. }),
                *seq,
            )
        });
    }
    out
}

/// [`render_with`] without Advisory metadata (test fixtures).
#[cfg(test)]
pub(crate) fn render(
    messages: &[(i64, ChatMessage)],
    entries: &BTreeMap<i64, ContextEntry>,
    thinking: &BTreeMap<i64, u64>,
) -> Vec<(i64, HistoryEntry)> {
    render_with(
        messages,
        entries,
        thinking,
        &BTreeMap::new(),
        &BTreeMap::new(),
    )
}

/// The UI divider for one epoch: the head text without its
/// `<context_summary …>` wrapper (design doc 07 §8.4), carrying the head's
/// context membership (`ContextTarget::Head`, snap images as attachments).
fn compacted(e: &Epoch, context: Option<ContextEntry>) -> HistoryEntry {
    let text = text_of(&e.head.content);
    let style = crate::compact::style_of_head(&text);
    let summary = text
        .strip_prefix("<context_summary")
        .and_then(|s| s.split_once('>'))
        .and_then(|(_, s)| s.strip_suffix("</context_summary>"))
        .map_or(text.as_str(), str::trim)
        .to_owned();
    HistoryEntry::Compacted {
        epoch: e.n,
        summary,
        style,
        context,
    }
}

impl Message<SetSessionProject> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetSessionProject,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let project = project::normalize_project(m.project.as_deref())?;
        tools::project_gate::check_not_archived(project.as_deref())?;
        let root = self
            .store_for(m.session)
            .set_project(m.session, project.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        // Committed above; the caller's next list must see it (RenameSession).
        self.search.invalidate();
        self.rt
            .publish(AgentEvent::SessionMetadataChanged {
                session: root,
                project,
            })
            .await;
        Ok(())
    }
}

impl Message<ListProjectStyles> for Agents {
    type Reply = Result<Vec<crate::ProjectStyle>, String>;

    async fn handle(
        &mut self,
        _: ListProjectStyles,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.store
            .list_project_styles()
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<SetProjectStyle> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetProjectStyle,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // Same label rule as `SetSessionProject`, so a style row always names
        // a label a session can carry. Styles live in the durable store only,
        // like the session list the sidebar groups (`ListSessions`).
        let name = project::normalize_project(Some(&m.name))?.unwrap_or_default();
        self.store
            .set_project_style(&name, m.icon.as_deref(), m.color.as_deref())
            .await
            .map_err(|e| e.to_string())
    }
}

/// Constant-time equality over the full length of both strings.
fn secret_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

impl Message<OwnerCreateSession> for Agents {
    type Reply = Result<SessionOpen, String>;

    async fn handle(
        &mut self,
        OwnerCreateSession(m): OwnerCreateSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let is_owner_root = m.options.parent_session.is_none();
        let open = Message::<CreateSession>::handle(self, m, ctx).await?;
        if self.rt.is_paused_all() && is_owner_root {
            self.rt
                .pause_all_gate()
                .mark_owner_driven(open.session, open.session);
        }
        Ok(open)
    }
}

impl Message<CreateSession> for Agents {
    type Reply = Result<SessionOpen, String>;

    async fn handle(
        &mut self,
        m: CreateSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.self_ref.get_or_insert_with(|| ctx.actor_ref().clone());
        self.create_session(m, ctx.actor_ref().clone()).await
    }
}

impl Agents {
    /// [`CreateSession`]'s body. A boxed future, not an `async fn`: an `async fn` body (and
    /// everything it awaits) is compiled again in every crate that polls it; through this box the
    /// crates that ask [`CreateSession`] share one compiled copy.
    fn create_session(
        &mut self,
        m: CreateSession,
        me: ActorRef<Self>,
    ) -> futures::future::BoxFuture<'_, Result<SessionOpen, String>> {
        Box::pin(async move {
            let mut project = project::normalize_project(m.options.project.as_deref())?;
            if project.is_none()
                && let Some(nb) = m.options.notebook.as_deref().filter(|n| !n.is_empty())
                && let Ok(out) = crate::notebooks::invoke(
                    SessionId::new(),
                    "notebook_get",
                    serde_json::json!({ "id": nb }),
                )
                .await
                && let Some(p) = out
                    .structured
                    .as_ref()
                    .and_then(|v| v["notebook"]["project"].as_str())
            {
                project = project::normalize_project(Some(p))?;
            }
            tools::project_gate::check_not_archived(project.as_deref())?;
            if let Some((model, effort)) = &m.options.advisor {
                if m.options.retention != Retention::Durable || m.options.harness.is_some() {
                    return Err("an advisor needs a durable native chat".into());
                }
                let resolved = self.catalog.resolve(model, &*self.configured)?;
                if let (Some(model), Some(effort)) = (resolved.model, effort) {
                    model.validate_effort(effort)?;
                }
            }
            // 67 §8: `agent: "<harness>@<engine>"` landed here — the root is a
            // child of our own `acp/agents.yaml` entry, `model` goes to it through
            // its model option (unresolved: it is the harness's id, not ours) and
            // the durable path below is not taken.
            if let Some(_harness) = &m.options.harness {
                #[cfg(target_os = "ios")]
                return Err("external harnesses are not supported on iOS".into());
                #[cfg(not(target_os = "ios"))]
                {
                    let harness = _harness;
                    if m.options.retention != Retention::Durable {
                        return Err("an external harness cannot open a private session".into());
                    }
                    if m.options.memory == Some(MemoryMode::Endless) {
                        return Err("endless memory is not supported for external harnesses".into());
                    }
                    if m.options.memory == Some(MemoryMode::Log) {
                        return Err("log memory is not supported for external harnesses".into());
                    }
                    // Ours only: a node's harness never chains on to another node.
                    let entries = acp::load(&self.rt.data_dir).map_err(|e| format!("{e:#}"))?;
                    if !entries.contains_key(harness) {
                        return Err(acp::unknown(harness, &entries));
                    }
                    let cwd = m.options.cwd.as_deref().map(PathBuf::from);
                    let effort = m
                        .options
                        .effort
                        .as_deref()
                        .filter(|e| *e != "default" && !e.is_empty());
                    let id = SessionId::new();
                    self.acp_session(
                        id,
                        None,
                        None,
                        harness.clone(),
                        cwd,
                        (m.options.model.as_deref(), effort),
                        None,
                        m.options.skills.clone(),
                        Some(AcpInitialRoot {
                            project,
                            notebook: m.options.notebook.clone(),
                            mesh_id: m.options.mesh_id.clone(),
                            system: m.options.system,
                            workspace: m.options.workspace.clone(),
                            environments: m.options.environments.clone(),
                        }),
                    )
                    .await
                    .map_err(|e| format!("{e:#}"))?;
                    // 67 §8: a remote parent opening a harness root records it
                    // like `create_durable` does for a native one (peer row,
                    // `parent` addressing, restart reload).
                    if let Some(session) = m.options.parent_session.clone() {
                        let remote = RemoteParent {
                            session,
                            engine: m.options.parent_engine.clone(),
                        };
                        self.store
                            .set_remote_parent(id, &remote.session, remote.engine.as_deref())
                            .await
                            .map_err(|e| e.to_string())?;
                        self.remote_parent.insert(id, remote);
                    }
                    self.store
                        .set_root_scope(id, PeerScope::Owner, None)
                        .await
                        .map_err(comm_err)?;
                    self.communication
                        .0
                        .write()
                        .set_scope(id, PeerScope::Owner, None)
                        .map_err(|e| e.to_string())?;
                    self.communication_changed(Some(id)).await;
                    return Ok(SessionOpen {
                        session: id,
                        root: id,
                        retention: Retention::Durable,
                        lease_secret: None,
                    });
                }
            }
            // 245 Ruling 5: resolve and validate profile loadout BEFORE creating any session row.
            // Owner chats default to Everything when no profile is chosen, and accept chosen
            // profiles like any other session; only the root `theuth` desk is pinned to Everything.
            let now_ms = chrono::Utc::now().timestamp_millis();
            let initial_subject = if m.options.parent_session.is_none() && !m.options.system {
                tools::SessionSubject::OwnerChat
            } else {
                tools::SessionSubject::Scoped
            };
            let mut initial_loadout = tools::profiles::resolve_for_subject(
                &self.rt.data_dir,
                initial_subject,
                m.options.profiles.as_deref(),
                &m.options.tools_extra,
                &m.options.never,
                now_ms,
            )?;
            // A session under a parent gets the parent's tools or fewer, unless an owner override
            // lets its subagents exceed it.
            if let Some(parent_str) = m.options.parent_session.as_deref()
                && let Ok(parent_id) = parent_str.parse::<SessionId>()
                && self
                    .subagent_exceed_state(Some(parent_id))
                    .await
                    .reason()
                    .is_none()
            {
                let parent_loadout = self.effective_loadout_of(parent_id).await;
                initial_loadout = parent_loadout.intersect(&initial_loadout, now_ms);
            }
            // Session-only model (`meetings/02-live.md` §0.2): resolved now so a typo
            // fails the create, not the first turn; the default and config.yaml stay.
            let model = match &m.options.model {
                Some(id) => Some(self.catalog.resolve(id, &*self.configured)?.id),
                None => None,
            };
            // Session-only effort, checked against that model like `SetEffort`.
            let effort = m.options.effort.as_deref().filter(|e| *e != "default");
            if let Some(e) = effort {
                let target = model.as_deref().unwrap_or(&self.default_model);
                let known = self.catalog.resolve(target, &*self.configured).ok();
                match known.and_then(|r| r.model) {
                    Some(model) => model.validate_effort(e)?,
                    None if effort_of(e).is_none() => return Err(format!("unknown effort {e}")),
                    None => {}
                }
            }
            // 137 D1 / per-kind defaults: explicit pick, else `memory_default.chat`
            // (with private / index-off fallback to `Epochs`).
            let memory = self.resolve_chat_memory(m.options.memory, m.options.retention);
            if m.options.retention == Retention::Durable {
                if memory == MemoryMode::Log && !self.cfg.log.index {
                    return Err("log index is off".into());
                }
                let id = self
                    .create_durable(
                        m.options.cwd.as_deref().map(Path::new),
                        project.as_deref(),
                        model.as_deref(),
                        effort,
                        m.options.cap,
                        m.options
                            .parent_session
                            .clone()
                            .map(|session| RemoteParent {
                                session,
                                engine: m.options.parent_engine.clone(),
                            }),
                    )
                    .await?;
                // 144 §8: the notebook binding is root metadata like `project`.
                if let Some(nb) = m.options.notebook.as_deref().filter(|n| !n.is_empty()) {
                    self.store
                        .set_notebook(id, Some(nb))
                        .await
                        .map_err(|e| e.to_string())?;
                }
                if let Some(mesh_id) = m.options.mesh_id.as_deref().filter(|s| !s.is_empty()) {
                    self.store
                        .set_mesh_id(id, Some(mesh_id))
                        .await
                        .map_err(|e| e.to_string())?;
                }
                if m.options.system {
                    self.store
                        .set_kind(id, SessionKind::System)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                // 232 §21.1 / §21.4 / B9 & 233 §7.2: record lens provenance (non-system only) and
                // resolve initial environments (explicit > project default ∪ workspace default >
                // machine; system sessions resolve by project only; fail closed on errors).
                let env_workspace = if m.options.system {
                    None
                } else {
                    crate::env_hooks::set_session_created_lens(id, m.options.workspace.clone());
                    m.options.workspace.as_deref()
                };
                apply_initial_session_environments(
                    &self.store,
                    id,
                    m.options.environments.as_deref(),
                    project.as_deref(),
                    env_workspace,
                )
                .await?;
                // The actor is attached by now: `set_mode` sets the column and
                // starts the (empty) tree, so the first turn is already endless.
                self.apply_durable_memory(id, memory).await?;
                // 245 Ruling 4: freeze and install the session's initial loadout once at start.
                self.install_frozen_loadout(id, initial_loadout).await;
                if let Some((model, effort)) = m.options.advisor {
                    self.advisor_on(id, model, effort)
                        .await
                        .map_err(|e| format!("advisor: {e}"))?;
                }
                return Ok(SessionOpen {
                    session: id,
                    root: id,
                    retention: Retention::Durable,
                    lease_secret: None,
                });
            }
            // 235 B3: private `:memory:` stores never get an on-disk log index.
            if memory == MemoryMode::Log {
                return Err(
                    "log mode needs the on-disk index; private sessions cannot use it".into(),
                );
            }
            let view = m
                .options
                .view
                .filter(|v| !v.trim().is_empty())
                .ok_or("a private session needs a view")?;
            let (peer, peer_closed) = m.peer.ok_or("a private session needs an RPC peer")?;
            // 51 §8.2: every enabled owner must be able to clean up before any
            // private byte exists.
            if let Some(reg) = Self::registry()? {
                // A handler `Err` (missing owners) is lifted into `HandlerError`.
                match reg.ask(ParticipantsReady).await {
                    Ok(()) => {}
                    Err(SendError::HandlerError(missing)) => {
                        return Err(format!("private mode unavailable: {missing}"));
                    }
                    // Test-only race guard: `registry()` found ANOTHER test's live
                    // registry (one global name per test binary) and it stopped
                    // before this ask — the same "no registry" rule `registry()`
                    // applies under cfg(test) when none is found.
                    Err(_) if cfg!(test) => {}
                    Err(e) => return Err(format!("private mode unavailable: {e}")),
                }
            }
            let store = Store::open_memory().await.map_err(|e| format!("{e:#}"))?;
            let root = SessionId::new();
            let model = model.unwrap_or_else(|| self.resolve_model(&self.default_model).0.id);
            store
                .create_session(root, &model, None, None, project.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            if let Some(e) = &self.default_effort {
                store
                    .set_effort(root, Some(e))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            if let Some(cwd) = &m.options.cwd {
                store
                    .set_cwd(root, Path::new(cwd))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            if let Some(mesh_id) = m.options.mesh_id.as_deref().filter(|s| !s.is_empty()) {
                store
                    .set_mesh_id(root, Some(mesh_id))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            if m.options.system {
                store
                    .set_kind(root, SessionKind::System)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            // Before the actor attaches (below): it reads the mode, frozen loadout, and initial
            // environments from this private store (defaults resolve against the durable store, joint review #5).
            if memory == MemoryMode::Endless {
                store
                    .set_session_memory(root, memory)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            store
                .save_session_loadout(root, &initial_loadout)
                .await
                .map_err(|e| e.to_string())?;
            let env_workspace = if m.options.system {
                None
            } else {
                crate::env_hooks::set_session_created_lens(root, m.options.workspace.clone());
                m.options.workspace.as_deref()
            };
            if let Err(e) = resolve_and_persist_initial_session_environments(
                &self.store,
                &store,
                root,
                m.options.environments.as_deref(),
                project.as_deref(),
                env_workspace,
            )
            .await
            {
                crate::env_hooks::notify_session_ended(root).await;
                return Err(e);
            }
            let secret = PrivateOwner::mint_secret();
            if let Err(e) = self
                .open_private(
                    root,
                    Arc::new(store),
                    (view, peer, peer_closed, secret.clone()),
                    me.clone(),
                )
                .await
            {
                crate::env_hooks::notify_session_ended(root).await;
                return Err(e);
            }
            // The loop actor over the private store, so the first input never
            // races the tree's registration above (and `inherit_approvals` restores
            // the persisted environments from `self.store_for(root)`).
            if let Err(e) = self.session(Some(root), None, None, (None, None)).await {
                self.close_private(root, me).await;
                return Err(format!("{e:#}"));
            }
            Ok(SessionOpen {
                session: root,
                root,
                retention: Retention::Private,
                lease_secret: Some(secret),
            })
        })
    }
}

impl Message<crate::IsOwnerChat> for Agents {
    type Reply = bool;

    async fn handle(
        &mut self,
        m: crate::IsOwnerChat,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.is_owner_chat_session(m.0).await
    }
}

/// 245: Install a frozen [`tools::SessionLoadout`] on `session`. When `only_if_absent` is true
/// and `session` already has a persisted frozen loadout, the existing frozen loadout is kept
/// unchanged (Ruling 4). When `session` has a parent, the loadout is intersected with the
/// parent's frozen loadout so a subagent never exceeds its parent (Ruling 6).
#[derive(Clone, Debug)]
pub struct InstallSessionLoadout {
    /// Target session.
    pub session: SessionId,
    /// Loadout to freeze on `session`.
    pub loadout: tools::SessionLoadout,
    /// Keep any already-persisted frozen loadout if true.
    pub only_if_absent: bool,
}

/// 245: Read `session`'s effective frozen loadout and logged on-request load events.
#[derive(Clone, Copy, Debug)]
pub struct GetSessionLoadout {
    /// Target session.
    pub session: SessionId,
}

/// 245: End `session` and start a fresh session with the requested profile list (Ruling 4).
/// Refused on root `theuth` desks and owner chats (Ruling 5).
#[derive(Clone, Debug)]
pub struct RestartWithProfiles {
    /// Current session to end.
    pub session: SessionId,
    /// Profile names to stack for the new session.
    pub profiles: Vec<String>,
    /// Optional extra groups/tools added on top of `profiles`.
    pub tools_extra: Vec<String>,
    /// Optional groups/tools unconditionally disabled.
    pub never: Vec<String>,
}

/// 245: Engine configuration snapshot used by `profiles_list` to assemble representative
/// requests and measure token counts.
#[derive(Clone, Debug, kameo::Reply)]
pub struct ProfileMeasureConfig {
    /// Default model id used for `tokens::estimate`.
    pub model: String,
    /// Whether `agent.runtime_only` is enabled.
    pub runtime_only: bool,
    /// Whether `agent.status_tool` is enabled.
    pub status_tool: bool,
    /// Whether a Python runtime pool is attached.
    pub has_pool: bool,
}

/// `ask` → [`ProfileMeasureConfig`].
#[derive(Clone, Copy, Debug)]
pub struct GetProfileMeasureConfig;

/// Session metadata needed by `session_effective_tools` and `set_session_tool_override`.
#[derive(Clone, Debug, kameo::Reply)]
pub struct SessionEffectiveContext {
    /// Frozen profile loadout for the session (resolved from registry or SQLite).
    pub loadout: tools::SessionLoadout,
    /// Persisted `sessions.hidden_tools` entries (used if the session is cold in `ToolRegistry`).
    pub persisted_hidden: Vec<String>,
    /// True when the session already has at least one persisted message.
    pub has_messages: bool,
    /// Model and prompt flags for exact token measurement.
    pub measure_cfg: ProfileMeasureConfig,
    /// The session is a subagent no owner override lets exceed its parent: a per-session
    /// tool override may not turn on more than the parent has.
    pub bound_to_parent: bool,
}

/// `ask` → `Result<SessionEffectiveContext, String>`: load session loadout, persisted hides,
/// message presence, and measure config for `session`.
#[derive(Clone, Copy, Debug)]
pub struct GetSessionEffectiveContext {
    /// Target session id.
    pub session: SessionId,
}

/// 245: Record a session-scoped error in the session's transcript (`errors` table /
/// `HistoryEntry::Error`) and publish [`AgentEvent::Error`] on the runtime bus so the
/// owner sees it in chat and Attention.
#[derive(Clone, Debug)]
pub struct RecordSessionError {
    /// Target session.
    pub session: SessionId,
    /// Human-readable error message.
    pub message: String,
}

impl Message<RecordSessionError> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: RecordSessionError, _: &mut Context<Self, Self::Reply>) {
        self.error(m.session, m.message).await;
    }
}

impl Message<GetProfileMeasureConfig> for Agents {
    type Reply = ProfileMeasureConfig;

    async fn handle(
        &mut self,
        _: GetProfileMeasureConfig,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let model = self.resolve_model(&self.default_model).0.id;
        ProfileMeasureConfig {
            model,
            runtime_only: self.cfg.runtime_only,
            status_tool: self.cfg.status_tool,
            has_pool: self.pool.is_some(),
        }
    }
}

impl Message<GetSessionEffectiveContext> for Agents {
    type Reply = Result<SessionEffectiveContext, String>;

    async fn handle(
        &mut self,
        m: GetSessionEffectiveContext,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.session);
        let row = store
            .session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown session {}", m.session))?;
        let loadout = self.effective_loadout_of(m.session).await;
        let persisted_hidden = store.session_hidden(m.session).await.unwrap_or_default();
        let has_messages = store.has_messages(m.session).await.unwrap_or(false);
        let model = self.resolve_model(&row.model).0.id;
        let bound_to_parent = match row.parent {
            Some(p) => self.subagent_exceed_state(Some(p)).await.reason().is_none(),
            None => false,
        };
        Ok(SessionEffectiveContext {
            bound_to_parent,
            loadout,
            persisted_hidden,
            has_messages,
            measure_cfg: ProfileMeasureConfig {
                model,
                runtime_only: self.cfg.runtime_only,
                status_tool: self.cfg.status_tool,
                has_pool: self.pool.is_some(),
            },
        })
    }
}

impl Message<InstallSessionLoadout> for Agents {
    type Reply = Result<tools::SessionLoadout, String>;

    async fn handle(
        &mut self,
        m: InstallSessionLoadout,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.session);
        let now_ms = chrono::Utc::now().timestamp_millis();
        if m.only_if_absent {
            match store.session_loadout(m.session).await {
                Ok(Some(existing)) => {
                    if let Ok(Some(reg)) = Self::registry() {
                        let _ = reg
                            .ask(tools::SetLoadout {
                                session: m.session,
                                loadout: Some(existing.clone()),
                            })
                            .await;
                    }
                    return Ok(existing);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::error!(
                        session = %m.session,
                        "session loadout corrupt on only_if_absent install, failing closed to base floor: {e:#}"
                    );
                    let mut closed = tools::SessionLoadout::fail_closed(&[], now_ms);
                    closed
                        .never_tools
                        .extend(m.loadout.never_tools.iter().cloned());
                    closed
                        .never_groups
                        .extend(m.loadout.never_groups.iter().cloned());
                    closed.never_mcp.extend(m.loadout.never_mcp.iter().cloned());
                    closed.never_all_mcp |= m.loadout.never_all_mcp;
                    if let Ok(Some(reg)) = Self::registry() {
                        let _ = reg
                            .ask(tools::SetLoadout {
                                session: m.session,
                                loadout: Some(closed.clone()),
                            })
                            .await;
                    }
                    self.error(
                        m.session,
                        format!(
                            "session {} profile loadout is corrupt ({e:#}); failed closed to base tools only",
                            m.session
                        ),
                    )
                    .await;
                    return Ok(closed);
                }
            }
        }
        let effective = match store.session(m.session).await.ok().flatten() {
            Some(row) if row.parent.is_some() => {
                // A subagent gets its parent's tools or fewer, unless an owner override lets
                // it exceed them.
                let parent_id = row.parent.unwrap();
                if self
                    .subagent_exceed_state(Some(parent_id))
                    .await
                    .reason()
                    .is_some()
                {
                    m.loadout
                } else {
                    let parent_loadout = self.effective_loadout_of(parent_id).await;
                    parent_loadout.intersect(&m.loadout, now_ms)
                }
            }
            Some(row) => {
                let is_root_theuth = row.parent.is_none() && row.desk.as_deref() == Some("theuth");
                if is_root_theuth && !m.loadout.is_everything {
                    return Err(
                        "root theuth desk always resolves to Everything; narrower profiles are refused"
                            .into(),
                    );
                }
                m.loadout
            }
            None => m.loadout,
        };
        self.install_frozen_loadout(m.session, effective.clone())
            .await;
        Ok(effective)
    }
}

impl Message<GetSessionLoadout> for Agents {
    type Reply = Result<crate::profiles::SessionLoadoutInfo, String>;

    async fn handle(
        &mut self,
        m: GetSessionLoadout,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.session);
        if store
            .session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .is_none()
        {
            return Err(format!("unknown session {}", m.session));
        }
        let loadout = self.effective_loadout_of(m.session).await;
        let events = store
            .session_loadout_events(m.session)
            .await
            .map_err(|e| e.to_string())?;
        Ok(crate::profiles::SessionLoadoutInfo {
            session: m.session,
            loadout,
            events,
        })
    }
}

impl Message<RestartWithProfiles> for Agents {
    type Reply = Result<crate::profiles::RestartWithProfilesResult, String>;

    async fn handle(
        &mut self,
        m: RestartWithProfiles,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.session).clone();
        let row = store
            .session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("unknown session {}", m.session))?;
        let now_ms = chrono::Utc::now().timestamp_millis();

        // 245 Ruling 5: only the root `theuth` desk (`parent == None && desk == Some("theuth")`)
        // is pinned to Everything. Owner chats default to Everything when unprofiled and accept
        // chosen profiles via `RestartWithProfiles` like any other session.
        let is_root_theuth = row.parent.is_none() && row.desk.as_deref() == Some("theuth");
        let is_owner_chat = self.is_owner_chat_session(m.session).await;
        let subject = if is_root_theuth {
            tools::SessionSubject::RootTheuth
        } else if is_owner_chat {
            tools::SessionSubject::OwnerChat
        } else {
            tools::SessionSubject::Scoped
        };
        let mut resolved = tools::profiles::resolve_for_subject(
            &self.rt.data_dir,
            subject,
            Some(&m.profiles),
            &m.tools_extra,
            &m.never,
            now_ms,
        )?;
        // 245 Ruling 6: a restarted subagent gets its parent's tools or fewer (the request
        // intersected with the parent's effective loadout), unless an owner override lets it
        // exceed them; what the intersection removed is reported.
        let mut dropped = Vec::new();
        let exceed = match row.parent {
            Some(p) => self.subagent_exceed_state(Some(p)).await.reason().is_some(),
            None => false,
        };
        if let Some(parent_id) = row.parent
            && !exceed
        {
            let parent_loadout = self.effective_loadout_of(parent_id).await;
            let bounded = parent_loadout.intersect(&resolved, now_ms);
            dropped = bounded.dropped_from(&resolved);
            resolved = bounded;
        }

        // Capture the old session's security & runtime constraints BEFORE archiving it so
        // `RestartWithProfiles` never widens past the old session's cap, hides, always-ask,
        // approval pin, or active environments.
        let reg = Self::registry().ok().flatten();
        let effective_cap = match &reg {
            Some(r) => r.ask(tools::EffectiveCap(m.session)).await.ok().flatten(),
            None => None,
        };
        let old_approvals_pin = store
            .session_settings(m.session)
            .await
            .ok()
            .flatten()
            .and_then(|(pin, _)| pin);
        let old_hidden = store.session_hidden(m.session).await.unwrap_or_default();
        let old_always_ask = store.session_always_ask(m.session).await;
        let old_environments = store.session_environments(m.session).await;
        // What the old session had already read when the restart came: a message its turn in
        // flight read (that turn dies with the restart), or one read while the restart stops
        // it, goes to the new session along with every message still unread.
        let cut_turn_from = self
            .running
            .contains(&m.session)
            .then(|| self.running_turn_seq.get(&m.session).copied())
            .flatten();
        // Unreadable: only the cut turn's own reads follow (never everything ever read).
        let read_before: Option<HashSet<Uuid>> = store
            .consumed_exchanges(m.session)
            .await
            .inspect_err(
                |e| tracing::warn!(session = %m.session, "restart: consumed exchanges: {e:#}"),
            )
            .ok()
            .map(|read| read.into_iter().map(|(_, r)| r.receipt.id).collect());
        let old_subagents_exceed = store
            .session_subagents_exceed(m.session)
            .await
            .unwrap_or(false);
        // Whether the old session's ceiling stopped at it (an override let it exceed its
        // parent's): kept only while an override still allows that.
        let old_cap_root = match &reg {
            Some(r) if exceed => r.ask(tools::IsCapRoot(m.session)).await.unwrap_or(false),
            _ => false,
        };

        // Start the fresh durable session first, inheriting model, effort, cwd, project,
        // desk/parent, with its constraints and the chosen profiles' loadout in place before
        // anything can reach it.
        let new_id = SessionId::new();
        let parent_spec = row
            .parent
            .map(|p| (p, row.name.as_deref().unwrap_or("restarted")));
        self.session(
            Some(new_id),
            parent_spec,
            None,
            (Some(row.model.as_str()), row.effort.as_deref()),
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
        if let Some(cwd) = row.cwd.as_deref() {
            let _ = self.store.set_cwd(new_id, Path::new(cwd)).await;
        }
        if let Some(project) = row.project.as_deref() {
            let _ = self.store.set_project(new_id, Some(project)).await;
        }
        if let Some(desk) = row.desk.as_deref() {
            // One desk mark per agent (`sessions_desk_owner`): it moves to the new session.
            let _ = self.store.set_desk(m.session, None).await;
            let _ = self.store.set_desk(new_id, Some(desk)).await;
        }
        // Carry over risk cap (`SetCap`), approvals pin, hidden_tools, always_ask, and
        // environments onto `new_id`.
        if old_approvals_pin.is_some()
            && let Err(e) = self
                .store
                .set_session_approvals(new_id, old_approvals_pin)
                .await
        {
            tracing::warn!(session = %new_id, "restart: copy approvals pin: {e:#}");
        }
        if let Some(r) = &reg {
            let _ = r
                .ask(RestoreApprovals {
                    session: new_id,
                    pin: old_approvals_pin,
                })
                .await;
        }
        if !old_hidden.is_empty()
            && let Err(e) = self.store.set_session_hidden(new_id, &old_hidden).await
        {
            tracing::warn!(session = %new_id, "restart: copy hidden_tools: {e:#}");
        }
        if let Some(r) = &reg {
            let _ = r
                .ask(RestoreHidden {
                    session: new_id,
                    tools: old_hidden,
                })
                .await;
        }
        match old_always_ask {
            Ok(names) => {
                if !names.is_empty()
                    && let Err(e) = self.store.set_session_always_ask(new_id, &names).await
                {
                    tracing::warn!(session = %new_id, "restart: copy always_ask: {e:#}");
                }
                if let Some(r) = &reg {
                    let _ = r
                        .ask(RestoreAlwaysAsk {
                            session: new_id,
                            names,
                        })
                        .await;
                }
            }
            Err(e) => {
                tracing::error!(
                    session = %new_id,
                    old = %m.session,
                    "restart: old always_ask unreadable, failing closed: {e:#}"
                );
                if let Some(r) = &reg {
                    let _ = r
                        .ask(tools::registry::AlwaysAskUnreadable { session: new_id })
                        .await;
                }
            }
        }
        match old_environments {
            Ok(envs) => {
                if !envs.is_empty()
                    && let Err(e) = self.store.set_session_environments(new_id, &envs).await
                {
                    tracing::warn!(session = %new_id, "restart: copy environments: {e:#}");
                }
                self.restore_session_environments(new_id, row.parent, reg.as_ref())
                    .await;
            }
            Err(e) => {
                tracing::error!(
                    session = %new_id,
                    old = %m.session,
                    "restart: old environments unreadable: {e:#}"
                );
                self.restore_session_environments(new_id, row.parent, reg.as_ref())
                    .await;
            }
        }
        if let Some(cap) = effective_cap
            && let Some(r) = &reg
        {
            let _ = r
                .ask(tools::SetCap {
                    session: new_id,
                    cap: Some(cap),
                })
                .await;
        }
        if old_cap_root && let Some(r) = &reg {
            let _ = r
                .ask(tools::SetCapRoot {
                    session: new_id,
                    root: true,
                })
                .await;
        }
        if old_subagents_exceed
            && let Err(e) = self.store.set_session_subagents_exceed(new_id, true).await
        {
            tracing::warn!(session = %new_id, "restart: copy subagent exceed switch: {e:#}");
        }
        self.install_frozen_loadout(new_id, resolved.clone()).await;

        // From here addressing is the new session's: the child's name, `session:<old>`, and
        // any input or message still bound for the old session reach `new_id`.
        if let Err(e) = store.set_session_successor(m.session, new_id).await {
            let _ = self.archive_session(new_id, true).await;
            return Err(format!("restart: {e:#}"));
        }

        // End the old session for good: its actor stops before its queue could drain into a
        // fresh turn (what it held is re-addressed below or as its refusals come back), the
        // turn in flight is cancelled, and it is archived.
        self.unload_session_only(m.session).await;
        self.cancel(Cancel {
            session: m.session,
            keep: None,
            scope: CancelScope::Root,
            reason: crate::CancelReason::default(),
            hold_queue: false,
        })
        .await;
        self.archive_session(m.session, true).await?;
        let (old_key, new_key) = (
            format!("session:{}", m.session),
            format!("session:{new_id}"),
        );
        for w in self.waits.values_mut().filter(|w| w.to == old_key) {
            w.to.clone_from(&new_key);
        }
        self.carry_into_successor(m.session, new_id, cut_turn_from, read_before.as_ref())
            .await;

        if let Some(desk) = row.desk.as_deref() {
            self.rt
                .publish(crate::DeskSessionRestarted {
                    desk: desk.to_owned(),
                    old_session: m.session,
                    new_session: new_id,
                })
                .await;
        }

        Ok(crate::profiles::RestartWithProfilesResult {
            old_session: m.session,
            new_session: new_id,
            loadout: resolved,
            dropped,
        })
    }
}

impl Agents {
    /// 245: what `old` still owed its senders when `RestartWithProfiles` replaced it with
    /// `new` goes to `new`, in acceptance order: every message `old` read in the turn the
    /// restart cancelled (opened at seq `cut_turn_from`) or while the restart stopped it (not
    /// in `read_before`), then every message accepted for it and still unread. A message that
    /// cannot follow (an A2A task scope, a remote sender) fails so its sender sees why.
    async fn carry_into_successor(
        &mut self,
        old: SessionId,
        new: SessionId,
        cut_turn_from: Option<i64>,
        read_before: Option<&HashSet<Uuid>>,
    ) {
        let read = self
            .store
            .consumed_exchanges(old)
            .await
            .unwrap_or_else(|e| {
                tracing::error!(%old, "restart: consumed exchanges: {e:#}");
                Vec::new()
            });
        for (seq, record) in read {
            let cut = cut_turn_from.is_some_and(|from| seq >= from)
                || read_before.is_some_and(|before| !before.contains(&record.receipt.id));
            if cut && record.receipt.state == PeerMessageState::Consumed {
                self.carry_one(&record, old, new, true).await;
            }
        }
        let unread = self
            .store
            .pending_exchanges(old, u16::MAX)
            .await
            .unwrap_or_else(|e| {
                tracing::error!(%old, "restart: pending exchanges: {e:#}");
                Vec::new()
            });
        for record in unread {
            self.carry_one(&record, old, new, false).await;
        }
    }

    /// [`Self::carry_into_successor`] for one message; `read`: `old` had consumed it.
    async fn carry_one(&mut self, record: &PeerRecord, old: SessionId, new: SessionId, read: bool) {
        let id = record.receipt.id;
        let reply_expected = self.waits.contains_key(&id);
        let carried = match self.readdress_to_successor(record, old, new, read).await {
            Ok((record, generation)) => {
                self.enqueued.insert(id);
                self.enqueue_peer(record, generation, false, reply_expected)
                    .await
            }
            Err(e) => Err(e),
        };
        let Err(reason) = carried else {
            return;
        };
        tracing::info!(%old, %new, %id, "245: message not carried to the restarted session: {reason}");
        self.enqueued.remove(&id);
        if !read && let Ok(r) = self.store.fail_exchange(id, &reason).await {
            self.peer_changed(&r).await;
        }
    }
}

impl Message<Authorize> for Agents {
    type Reply = Result<Authorized, String>;

    async fn handle(&mut self, m: Authorize, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if let Some(&root) = self.private_member.get(&m.session) {
            let p = self.private.get(&root).ok_or("no such session")?;
            if p.closing {
                return Err("session closing".into());
            }
            if m.peer != Some(p.owner.peer) {
                return Err("unauthorized".into());
            }
            return Ok(Authorized {
                root,
                retention: Retention::Private,
                generation: p.resources.generation,
                resources: p.resources.clone(),
                owner_peer: Some(p.owner.peer),
            });
        }
        if self.closing.contains(&m.session) {
            return Err("session closed".into());
        }
        match self.store.lineage(m.session).await {
            Ok(l) => Ok(Authorized {
                root: l.root(),
                retention: Retention::Durable,
                generation: 0,
                resources: self.durable_resources.clone(),
                owner_peer: None,
            }),
            Err(e) if e.downcast_ref::<CommError>() == Some(&CommError::NotFound) => {
                Err("no such session".into())
            }
            Err(e) => Err(format!("{e:#}")),
        }
    }
}

impl Message<PrivateTrees> for Agents {
    type Reply = Vec<(SessionId, SessionId, u64)>;

    async fn handle(&mut self, _: PrivateTrees, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        // A closing tree stays listed until `PrivateClosed` published its
        // `SessionDeleted`s: a subscriber seeded now must still filter them.
        self.private
            .iter()
            .flat_map(|(root, p)| p.members.iter().map(move |m| (*m, *root, p.owner.peer)))
            .collect()
    }
}

impl Message<ResumePrivate> for Agents {
    type Reply = Result<SessionOpen, String>;

    async fn handle(
        &mut self,
        m: ResumePrivate,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let root = *self
            .private_member
            .get(&m.session)
            .ok_or("no such private session")?;
        let p = self
            .private
            .get_mut(&root)
            .ok_or("no such private session")?;
        if p.closing {
            return Err("session closing".into());
        }
        if p.owner.view != m.view || !secret_eq(&p.owner.secret, &m.lease_secret) {
            return Err("unauthorized".into());
        }
        // One step: new secret, new holder, old watcher gone, new watcher on.
        let secret = PrivateOwner::mint_secret();
        p.owner.secret = secret.clone();
        p.owner.peer = m.peer.0;
        p.owner.peer_closed = m.peer.1;
        p.cancel.cancel();
        p.cancel = CancellationToken::new();
        self.watch_owner(root, ctx.actor_ref().clone());
        Ok(SessionOpen {
            session: m.session,
            root,
            retention: Retention::Private,
            lease_secret: Some(secret),
        })
    }
}

impl Message<LeaveSession> for Agents {
    type Reply = Result<CloseResult, String>;

    async fn handle(
        &mut self,
        m: LeaveSession,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let Some(&root) = self.private_member.get(&m.session) else {
            return Err(if self.closing.contains(&m.session) {
                "session closed".into()
            } else {
                "not a private session".into()
            });
        };
        let p = self.private.get(&root).ok_or("session closed")?;
        if p.closing {
            return Err("session closing".into());
        }
        let holder = m.peer == p.owner.peer
            || m.lease_secret
                .as_deref()
                .is_some_and(|s| secret_eq(s, &p.owner.secret));
        if !holder {
            return Err("unauthorized".into());
        }
        self.close_private(root, ctx.actor_ref().clone()).await;
        Ok(CloseResult {
            revoked: true,
            cleanup: CleanupStatus::Pending,
        })
    }
}

impl Message<PrivateExpired> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PrivateExpired, ctx: &mut Context<Self, Self::Reply>) {
        let still_held = self.private.get(&m.root).is_some_and(|p| {
            !p.closing && p.owner.peer == m.peer && p.owner.generation == m.generation
        });
        if still_held {
            tracing::info!(session = %m.root, "private owner gone; closing");
            self.close_private(m.root, ctx.actor_ref().clone()).await;
        }
    }
}

impl Message<PrivateClosed> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: PrivateClosed, _: &mut Context<Self, Self::Reply>) {
        let Some(p) = self.private.remove(&m.root) else {
            return;
        };
        if !m.ok {
            tracing::warn!(
                session = %m.root,
                "private cleanup incomplete: {}",
                m.detail.as_deref().unwrap_or("unknown")
            );
        }
        // Children first, then the root: the order `DeleteSession` uses.
        for session in p.members.into_iter().rev() {
            self.rt
                .publish(AgentEvent::SessionDeleted { session })
                .await;
        }
    }
}

impl Message<SessionCostQuery> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<Option<crate::cost::SessionCost>, String>>;

    /// 176 E1: read off the mailbox.
    async fn handle(
        &mut self,
        m: SessionCostQuery,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let store = self.store_for(m.0).clone();
        ctx.spawn(async move { store.session_cost(m.0).await.map_err(|e| format!("{e:#}")) })
    }
}

impl Message<SpendReportQuery> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<crate::cost::SpendReport, String>>;

    /// 176 E1: read off the mailbox.
    async fn handle(
        &mut self,
        m: SpendReportQuery,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // The durable store only: private trees (51 §4.5) never reach the HUD's ledger.
        // 160 H5: plus the cube's placed reported money.
        let (costs, now) = (
            self.costs.clone(),
            Utc::now().timestamp_millis().max(0) as u64,
        );
        ctx.spawn(async move {
            costs
                .spend_report(now, m.0)
                .await
                .map_err(|e| format!("{e:#}"))
        })
    }
}
