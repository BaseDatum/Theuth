impl Agents {
    /// Route `text` (plus image `files`) into `sid` (created when unknown);
    /// errors surface as `AgentEvent::Error` and as the `Err`. A rejected
    /// attachment drops the whole input (17 §3.1). The input's ticket is
    /// admitted here, before the actor `tell`, so a yield decision handled
    /// after this sees it (47 §4.3). `delivery` says how it lands on a busy
    /// session (62 §0.3). `channel` is the 172 origin of a channel's input.
    ///
    /// A boxed future, not an `async fn`: an `async fn` body (and everything it awaits) is compiled
    /// again in every crate that polls it; through this box other crates share one compiled copy.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn input(
        &mut self,
        sid: SessionId,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        origin: InputOrigin,
        delivery: Delivery,
        input_origin: Option<crate::InputOrigin>,
    ) -> futures::future::BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            // 245: a session `RestartWithProfiles` replaced is never woken: its input goes to the
            // session that replaced it.
            let sid = self.successor_of(sid).await.unwrap_or(sid);
            // 233 §6.2: refuse turn writes on a session whose (root) project is archived.
            self.check_session_project_active(sid).await?;
            // Messaging an archived subagent child unarchives it automatically.
            if let Ok(Some(row)) = self.store_for(sid).session(sid).await
                && row.parent.is_some()
                && row.kind != SessionKind::Stream
                && row.archived
            {
                self.unarchive_child_on_message(sid, row.project).await;
            }
            // Master kill switch (`pause_all`): holds automation (board/desk wakes,
            // schedules, channels, Automatic wakes, non-owner External inputs), NOT
            // structured owner-origin inputs (`InputOrigin::Owner`). An owner-origin
            // input marks its session tree owner-driven so the owner can drive a new
            // or existing chat (including typing directly into a desk) while paused.
            let allow_paused = if self.rt.is_paused_all() {
                let defer = matches!(delivery, Delivery::NextTurn);
                if origin == InputOrigin::Owner {
                    let tree_root = self
                        .rt
                        .pause_all_gate()
                        .owner_driven_tree(sid)
                        .unwrap_or(sid);
                    self.rt.pause_all_gate().mark_owner_driven(sid, tree_root);
                    true
                } else {
                    let ticket = self.ledger.admit(sid, origin, id);
                    self.hold_while_paused(
                        sid,
                        Held::Routed {
                            id,
                            text,
                            files,
                            channel,
                            ticket,
                            scope: None,
                            defer,
                            origin: input_origin,
                        },
                    );
                    return Ok(());
                }
            } else {
                false
            };
            // 179 D6: a person writing to a paused agent's session is told so
            // (no hold that a restart could lose, no silent wait).
            if matches!(origin, InputOrigin::Owner | InputOrigin::External)
                && let Some(root) = self.paused_root(sid).await
            {
                let agent = self.agent_of_desk(root).await;
                return Err(format!("{agent} is paused — un-pause it to send"));
            }
            let ticket = self.ledger.admit(sid, origin, id);
            let defer = matches!(delivery, Delivery::NextTurn);
            // 145 §0.3: a harness input for an idle talk session waits for the
            // spoken window; a human input takes what was parked along as steers.
            if origin == InputOrigin::Automatic && self.parks(sid) {
                self.park(sid, text, files, ticket, None, input_origin)
                    .await;
                return Ok(());
            }
            // A human reaches a queued child (01 §2.6): its brief runs now,
            // permit-free, then this text, then whatever was held for it.
            let held = self.promote(sid).await;
            let r = self
                .route(
                    sid,
                    id,
                    text,
                    files,
                    channel,
                    ticket,
                    None,
                    defer,
                    allow_paused,
                    input_origin,
                )
                .await;
            if origin == InputOrigin::External
                && r.is_ok()
                && let Some(d) = self.child_delivery.get_mut(&sid)
            {
                d.reset_for_new_input(ticket.id);
            }
            self.replay(sid, held).await;
            if matches!(origin, InputOrigin::Owner | InputOrigin::External) {
                self.release_parked(sid).await;
            }
            r
        })
    }

    /// [`Agents::input`] with a ticket admitted earlier (a queued child's first
    /// turn). `scope` is the A2A request scope the input belongs to (an owned
    /// child's assignment, the result of the task's own work); `None` is a
    /// private input (50 §6.3). `defer` holds a busy session's input until
    /// its turn ends (62 §0.3). A routing failure — a rejected attachment, no
    /// actor, or a `tell` into a closed mailbox — releases the ticket: no
    /// runner ever held it.
    ///
    /// A boxed future, not an `async fn`: an `async fn` body (and everything it awaits) is compiled
    /// again in every crate that polls it; through this box other crates share one compiled copy.
    #[allow(clippy::too_many_arguments)]
    fn route(
        &mut self,
        sid: SessionId,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        ticket: InputTicket,
        scope: Option<Uuid>,
        defer: bool,
        allow_paused: bool,
        origin: Option<crate::InputOrigin>,
    ) -> futures::future::BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            // 245: an input held for a session `RestartWithProfiles` then replaced (a paused tree,
            // a parked talk input) goes to the session that replaced it, admission and all.
            let (sid, ticket) = match self.successor_of(sid).await {
                Some(next) => (next, self.ledger.transfer(sid, next, ticket)),
                None => (sid, ticket),
            };
            // The child's brief waits for a permit: nothing reaches its session
            // before the brief (01 §2.6); 176 A1: an ACP child mid park probe
            // may stop before reading it. Replayed by `replay`, flags intact.
            if let Some(held) = self
                .queued
                .get_mut(&sid)
                .map(|q| &mut q.held)
                .or_else(|| self.parking.get_mut(&sid))
            {
                held.push(Held::Routed {
                    id,
                    text,
                    files,
                    channel,
                    ticket,
                    scope,
                    defer,
                    origin,
                });
                return Ok(());
            }
            // Master kill switch (`pause_all`): never start a turn or prompt an ACP
            // harness while paused unless this is an owner-origin or in-tree input
            // for an owner-driven session; otherwise hold durably until resume.
            let allowed_while_paused = allow_paused && self.rt.is_owner_driven(sid);
            if self.rt.is_paused_all() && !allowed_while_paused {
                self.hold_while_paused(
                    sid,
                    Held::Routed {
                        id,
                        text,
                        files,
                        channel,
                        ticket,
                        scope,
                        defer,
                        origin,
                    },
                );
                return Ok(());
            }
            // 179 D6: a paused agent's tree starts no turn; the input waits,
            // flags intact, for `ResumeTree` (the caller's receipt stands).
            if let Some(root) = self.paused_root(sid).await {
                self.hold(
                    root,
                    sid,
                    Held::Routed {
                        id,
                        text,
                        files,
                        channel,
                        ticket,
                        scope,
                        defer,
                        origin,
                    },
                );
                return Ok(());
            }
            // 139 D16: a session mid-release-drain takes nothing — the fence is
            // about to move. Refused before any row is written (no error row
            // in the transcript); the RPC layer maps the prefix to
            // `SESSION_DRAINING` (-32012).
            if let Some(reason) = self.draining_sessions.get(&sid).copied() {
                self.ledger.release(sid, ticket);
                self.network_input_dropped(ticket).await;
                self.recheck_suppressed_for(sid).await;
                return Err(transfer::draining_error(reason));
            }
            let routed = match check_files(&files).await {
                Ok(()) => self.session(Some(sid), None, None, (None, None)).await,
                Err(e) => Err(anyhow::anyhow!(e)),
            };
            let sent = match routed {
                Ok((_, actor)) => {
                    // 146 D9: the harness owes work from this hand-off on
                    // (journaled before the tell: a crash in between reads as
                    // an owed prompt, which the respawn re-prompts).
                    #[cfg(not(target_os = "ios"))]
                    if let LiveActor::Acp(_) = &actor {
                        self.acp_journal_open(sid, "input", &text, None).await;
                    }
                    actor
                        .tell_input(
                            UserInput {
                                id,
                                text,
                                files,
                                channel,
                                ticket: Some(ticket),
                                scope,
                                defer,
                                origin,
                            },
                            allowed_while_paused,
                        )
                        .await
                }
                Err(e) => Err(e),
            };
            match sent {
                Ok(()) => {
                    // Human and harness inputs alike (`inject` routes through here): 62 §0.5.
                    self.last_input.insert(sid, Utc::now());
                    Ok(())
                }
                Err(e) => {
                    self.ledger.release(sid, ticket);
                    self.network_input_dropped(ticket).await;
                    self.recheck_suppressed_for(sid).await;
                    tracing::error!(session = %sid, "session: {e:#}");
                    let message = format!("{e:#}");
                    self.error(sid, message.clone()).await;
                    Err(message)
                }
            }
        })
    }

    /// [`SendInput`] / [`Steer`] from a human: routed as a fresh external
    /// request (47 §4.5). A pending peer wait is never answered implicitly;
    /// the owner answers a request by id with [`AnswerPeerRequest`] (50 §5.3).
    /// 233 §6.2: refuse turn writes on a session whose (root) project is archived.
    async fn check_session_project_active(&self, session: SessionId) -> Result<(), String> {
        let store = self.store_for(session);
        let root = store.root_of(session).await.unwrap_or(session);
        let project = store
            .session(root)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.project);
        tools::project_gate::check_not_archived(project.as_deref())
    }

    /// An `id` seen within [`SEEN_TTL`] is a retry: the remembered session is
    /// returned and nothing is routed. A routing failure is `Err` so the
    /// caller keeps the text.
    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    async fn human_input(
        &mut self,
        session: Option<SessionId>,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        delivery: Delivery,
        input_origin: Option<crate::InputOrigin>,
    ) -> Result<SessionId, String> {
        self.human_input_with_origin(
            session,
            id,
            text,
            files,
            channel,
            delivery,
            InputOrigin::External,
            input_origin,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn human_input_with_origin(
        &mut self,
        session: Option<SessionId>,
        id: Option<InputId>,
        text: String,
        files: Vec<PathBuf>,
        channel: Option<ChannelOrigin>,
        delivery: Delivery,
        origin: InputOrigin,
        input_origin: Option<crate::InputOrigin>,
    ) -> Result<SessionId, String> {
        let sid = session.unwrap_or_default();
        self.check_session_project_active(sid).await?;
        if let Some(id) = id {
            self.seen.retain(|_, (_, t)| t.elapsed() < SEEN_TTL);
            if let Some((sid, _)) = self.seen.get(&id) {
                return Ok(*sid);
            }
        }
        let is_owner_input = channel.is_none();
        let text = crate::attach::expand_media_feedback(&text).await;
        let (text, announced_terminals) = if is_owner_input {
            self.prepare_attached_terminals(sid, &text)
        } else {
            (text, Vec::new())
        };
        // A failure was published as `AgentEvent::Error` on `sid` already; it
        // is not remembered, so the retry routes.
        self.input(
            sid,
            id,
            text,
            files,
            channel,
            origin,
            delivery,
            input_origin,
        )
        .await?;
        if !announced_terminals.is_empty() {
            self.commit_announced_terminals(sid, &announced_terminals);
            // Unified terminals parity: ensure root uncapped sessions (including
            // external ACP harnesses, which do not run `loop_::take_input`)
            // subscribe to `<job_idle>`/`<job_result>` wake-ups for any
            // `[attached terminal …]` markers on owner-authored user inputs.
            if is_owner_input
                && self.sessions.get(&sid).is_none_or(|l| l.parent.is_none())
                && !self.remote_parent.contains_key(&sid)
                && !self.caps.contains_key(&sid)
                && let Ok(Some(jobs)) = ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
                && jobs.is_alive()
            {
                let ids = announced_terminals.clone();
                tokio::spawn(async move {
                    for id in ids {
                        if let Err(e) = jobs
                            .ask(tools::AttachWatcher {
                                id: id.clone(),
                                engine: None,
                                session: sid,
                                session_engine: None,
                                arm_idle: true,
                            })
                            .await
                        {
                            tracing::debug!(
                                session = %sid,
                                terminal = %id,
                                "supervisor attached terminal watcher registration skipped: {e}"
                            );
                        }
                    }
                });
            }
        }
        if let Some(id) = id {
            self.seen.insert(id, (sid, Instant::now()));
        }
        Ok(sid)
    }

    fn local_terminal_engine(&self) -> Option<String> {
        mesh::self_id().filter(|s| !s.is_empty()).or_else(|| {
            let eng = self.store.engine();
            (!eng.is_empty()).then(|| eng.to_owned())
        })
    }

    fn record_attached_terminal(
        &mut self,
        session: SessionId,
        terminal: crate::attach::AttachedTerminal,
    ) {
        if terminal.id.trim().is_empty() {
            return;
        }
        let local = self.local_terminal_engine();
        let (new_eng, new_shell) =
            crate::attach::canonical_terminal_key(&terminal.id, local.as_deref());
        let list = self.attached_terminals.entry(session).or_default();
        if let Some(existing) = list.iter_mut().find(|t| {
            crate::attach::canonical_terminal_key(&t.terminal.id, local.as_deref())
                == (new_eng, new_shell)
        }) {
            if existing.terminal.title.is_empty() && !terminal.title.is_empty() {
                existing.terminal.title = terminal.title;
            }
            if existing.terminal.node.is_none() && terminal.node.is_some() {
                existing.terminal.node = terminal.node;
            }
            return;
        }
        list.push(TrackedTerminal {
            terminal,
            announced: false,
        });
    }

    fn forget_attached_terminal(&mut self, id: &str) {
        if id.trim().is_empty() {
            return;
        }
        let local = self.local_terminal_engine();
        let (eng, shell) = crate::attach::canonical_terminal_key(id, local.as_deref());
        self.attached_terminals.retain(|_, list| {
            list.retain(|t| {
                crate::attach::canonical_terminal_key(&t.terminal.id, local.as_deref())
                    != (eng, shell)
            });
            !list.is_empty()
        });
    }

    fn prepare_attached_terminals(&self, session: SessionId, text: &str) -> (String, Vec<String>) {
        let local = self.local_terminal_engine();
        let pending: Vec<crate::attach::AttachedTerminal> = self
            .attached_terminals
            .get(&session)
            .map(|list| {
                list.iter()
                    .filter(|t| !t.announced)
                    .map(|t| t.terminal.clone())
                    .collect()
            })
            .unwrap_or_default();
        let injected = if pending.is_empty() {
            text.to_owned()
        } else {
            crate::attach::prepend_attached_terminals(text, &pending, local.as_deref())
        };
        let present = crate::attach::terminal_ids(&injected);
        (injected, present)
    }

    fn commit_announced_terminals(&mut self, session: SessionId, ids: &[String]) {
        let local = self.local_terminal_engine();
        let list = self.attached_terminals.entry(session).or_default();
        for id in ids {
            if id.trim().is_empty() {
                continue;
            }
            let (eng, shell) = crate::attach::canonical_terminal_key(id, local.as_deref());
            if let Some(existing) = list.iter_mut().find(|t| {
                crate::attach::canonical_terminal_key(&t.terminal.id, local.as_deref())
                    == (eng, shell)
            }) {
                existing.announced = true;
            } else {
                list.push(TrackedTerminal {
                    terminal: crate::attach::AttachedTerminal {
                        id: id.clone(),
                        title: String::new(),
                        node: None,
                    },
                    announced: true,
                });
            }
        }
    }

}

impl Agents {
    /// Inject `text` (already wrapped) into `to` and announce it. Harness-made,
    /// so `Automatic`: it never opens a new reminder budget (47 §4.5). A result
    /// of work an exported task started carries that task's `scope`, and is
    /// the scope's work from admission (50 §6.3). 139 Revision 2: a session
    /// owned by another engine never gets an actor here on account of a
    /// harness message — the body is queued in the engine-local
    /// `harness_outbox` and the shipper sends it to the owner over
    /// `Msg::Harness` (re-resolving the owner at every attempt); the owner
    /// runs this same function ([`HarnessDeliver`]).
    async fn inject(
        &mut self,
        to: SessionId,
        from: &str,
        text: String,
        wrapped: String,
        scope: Option<Uuid>,
    ) {
        self.inject_as(to, from, text, wrapped, Vec::new(), scope, true)
            .await;
    }

    async fn inject_with_files(
        &mut self,
        to: SessionId,
        from: &str,
        text: String,
        wrapped: String,
        files: Vec<PathBuf>,
        scope: Option<Uuid>,
    ) {
        self.inject_as(to, from, text, wrapped, files, scope, true)
            .await;
    }

    /// [`Self::inject`] with 171 §9.3's wake rule: `wake: false` parks the result in the
    /// session actor until its next turn opens for any reason ([`QuietInput`]), holding no
    /// ledger ticket meanwhile; a session owned elsewhere gets the [`QUIET_KIND`] marker on
    /// its `harness_outbox` row so the owner parks it too. An ACP runner has no quiet
    /// input: the result wakes it as before.
    #[allow(clippy::too_many_arguments)]
    async fn inject_as(
        &mut self,
        to: SessionId,
        from: &str,
        text: String,
        mut wrapped: String,
        files: Vec<PathBuf>,
        scope: Option<Uuid>,
        wake: bool,
    ) {
        if let Some(owner) = self.remote_owner(to).await {
            let me = self.store.engine();
            // 184 §6.3: a cell result ran here whatever the session did.
            let note = if from.starts_with("cell ") {
                format!("(ran on {me})")
            } else {
                format!("(produced on {me} after the session moved to {owner})")
            };
            // Inside the closing tag, so the model and the UI read one element.
            let cut = wrapped.rfind("\n</").unwrap_or(wrapped.len());
            let wrapped = format!("{}\n{note}{}", &wrapped[..cut], &wrapped[cut..]);
            let row = store::harness::HarnessRow {
                id: Uuid::new_v4().to_string(),
                session: to.to_string(),
                kind: if wake {
                    from.to_owned()
                } else {
                    format!("{QUIET_KIND}{from}")
                },
                origin: me.to_owned(),
                text: format!("{text}\n{note}"),
                wrapped,
                scope: scope.map(|s| s.to_string()),
                at: chrono::Utc::now().timestamp_millis(),
                attempts: 0,
                last_error: None,
            };
            match self.store.harness_enqueue(&row).await {
                Ok(()) => {
                    tracing::info!(session = %to, %owner, id = %row.id, "139: {from}: queued for the owner")
                }
                Err(e) => {
                    tracing::warn!(session = %to, %owner, "139: {from}: not queued for the owner: {e:#}")
                }
            }
            return;
        }
        // Master kill switch (`pause_all`): hold automatic wake-ups outside an
        // owner-driven tree (and ALWAYS hold reminders and cross-tree notices).
        // Within an owner-driven tree, job/cell results and same-tree child
        // notices flow directly.
        let allow_paused = self.inject_allowed_while_paused(to, from);
        if self.rt.is_paused_all() && !allow_paused {
            if !wake && scope.is_none() {
                self.hold_while_paused(
                    to,
                    Held::Quiet {
                        text: wrapped,
                        files,
                        from: from.to_string(),
                        raw_text: text,
                    },
                );
                return;
            }
            let ticket = self.ledger.admit(to, InputOrigin::Automatic, None);
            if let Some(scope) = scope
                && !self.network_input_queued(scope, ticket).await
            {
                self.ledger.release(to, ticket);
                tracing::info!(session = %to, "{from}: result dropped, its request scope is closed");
                return;
            }
            self.hold_while_paused(
                to,
                Held::Routed {
                    id: None,
                    text: wrapped,
                    files,
                    channel: None,
                    ticket,
                    scope,
                    defer: false,
                    origin: Some(crate::InputOrigin::Harness),
                },
            );
            return;
        }
        if !wake && scope.is_none() {
            match self.quiet(to, wrapped).await {
                Ok(()) => {
                    self.rt
                        .publish(AgentEvent::MessageDelivered {
                            session: to,
                            from: from.to_string(),
                            text,
                            contact: false,
                        })
                        .await;
                    return;
                }
                Err(w) => wrapped = w,
            }
        }
        let ticket = self.ledger.admit(to, InputOrigin::Automatic, None);
        if let Some(scope) = scope
            && !self.network_input_queued(scope, ticket).await
        {
            // The task was cancelled or settled meanwhile: a late result of
            // its work starts no turn (50 §8). Nothing is owed for it.
            self.ledger.release(to, ticket);
            tracing::info!(session = %to, "{from}: result dropped, its request scope is closed");
            return;
        }
        // 145 §0.3: an idle talk session hears results when its window opens.
        if self.parks(to) {
            self.park(
                to,
                wrapped,
                files,
                ticket,
                scope,
                Some(crate::InputOrigin::Harness),
            )
            .await;
        } else {
            // A failure is already an `AgentEvent::Error` on `to`.
            let _ = self
                .route(
                    to,
                    None,
                    wrapped,
                    files,
                    None,
                    ticket,
                    scope,
                    false,
                    allow_paused,
                    Some(crate::InputOrigin::Harness),
                )
                .await;
        }
        self.rt
            .publish(AgentEvent::MessageDelivered {
                session: to,
                from: from.to_string(),
                text,
                contact: false,
            })
            .await;
    }

    /// Whether an `inject_as` wake into `to` from `from` may pass while `pause_all` is ON.
    /// Reminders are always held; session notices pass only within the same owner-driven tree;
    /// job/cell results pass only for an owner-driven session.
    fn inject_allowed_while_paused(&self, to: SessionId, from: &str) -> bool {
        if !self.rt.is_owner_driven(to) {
            return false;
        }
        if from.starts_with("reminder ") {
            return false;
        }
        if let Some(sender) = PeerAddress::local(from) {
            return self.rt.pause_all_gate().same_owner_driven_tree(sender, to);
        }
        from.starts_with("job ") || from.starts_with("cell ")
    }

    /// Hand `wrapped` to `sid`'s native session actor as a [`QuietInput`]; `Err` gives it
    /// back when no native actor can take it (a queued child, a draining session, a paused
    /// agent's tree — 179: `route` holds it —, an ACP runner, a closed mailbox) and the
    /// caller routes it as a waking input instead.
    async fn quiet(&mut self, sid: SessionId, wrapped: String) -> Result<(), String> {
        if self.queued.contains_key(&sid)
            || self.draining_sessions.contains_key(&sid)
            || self.paused_root(sid).await.is_some()
        {
            return Err(wrapped);
        }
        let Ok((_, LiveActor::Native(actor))) =
            self.session(Some(sid), None, None, (None, None)).await
        else {
            return Err(wrapped);
        };
        actor
            .tell(QuietInput(wrapped))
            .await
            .map_err(|e| e.msg().map_or_else(String::new, |QuietInput(w)| w))
    }

    /// 238 D4 / Round-3 fix A: deliver a passive sibling or stream-end note to `sid`.
    /// Uses `ask(PassiveNote)` so an idle target commits the row to `messages` before
    /// `DeliverNote` returns, while a running target queues it onto `shared.steer`
    /// without blocking on the active turn.
    async fn deliver_note(&mut self, sid: SessionId, text: String) -> Result<(), String> {
        if self.queued.contains_key(&sid)
            || self.draining_sessions.contains_key(&sid)
            || self.paused_root(sid).await.is_some()
        {
            return Err(text);
        }
        let Ok((_, LiveActor::Native(actor))) =
            self.session(Some(sid), None, None, (None, None)).await
        else {
            return Err(text);
        };
        actor
            .ask(PassiveNote(text))
            .await
            .map_err(|_| String::new())
    }

    /// 145 §0.3: an `Automatic` input for `sid` waits for the spoken window —
    /// a live talk and no running turn (the ledger's idle, the supervisor's
    /// view of the busy test `defer` uses). A session without a talk, or a
    /// busy one, routes as before.
    fn parks(&self, sid: SessionId) -> bool {
        self.talk.contains_key(&sid) && self.ledger.is_idle(sid)
    }

    /// Park an admitted input ([`Self::parks`] held). Open window: items
    /// landing within [`TALK_COALESCE_MS`] of the latest join one turn.
    /// Closed: parked until it opens, an `External` input, `live: None` or
    /// the [`TALK_PARK_CAP_MS`] cap, counted from the first item; each
    /// parked item publishes [`AgentEvent::InputsParked`].
    async fn park(
        &mut self,
        sid: SessionId,
        text: String,
        files: Vec<PathBuf>,
        ticket: InputTicket,
        scope: Option<Uuid>,
        origin: Option<crate::InputOrigin>,
    ) {
        let Some(t) = self.talk.get_mut(&sid) else {
            return;
        };
        t.parked.push(ParkedInput {
            text,
            files,
            ticket,
            scope,
            origin,
        });
        let count = u32::try_from(t.parked.len()).unwrap_or(u32::MAX);
        let open = t.live.open;
        if open {
            t.arm(sid, TALK_COALESCE_MS);
        } else if t.timer.is_none() {
            t.arm(sid, TALK_PARK_CAP_MS);
        }
        if !open {
            self.rt
                .publish(AgentEvent::InputsParked {
                    session: sid,
                    count,
                })
                .await;
        }
    }

    /// Route everything `sid` parked as one input per request scope (texts
    /// joined by a blank line, files concatenated), on the first item's
    /// ticket; the other tickets are released — their input rides the merged
    /// one. Disarms the timer. No-op without a talk or parked items.
    async fn release_parked(&mut self, sid: SessionId) {
        let Some(t) = self.talk.get_mut(&sid) else {
            return;
        };
        let parked = t.take();
        self.route_parked(sid, parked).await;
    }

    async fn route_parked(&mut self, sid: SessionId, parked: Vec<ParkedInput>) {
        // Scopes stay apart (50 §6.3), in first-appearance order.
        let mut groups: Vec<(Option<Uuid>, Vec<ParkedInput>)> = Vec::new();
        for p in parked {
            match groups.iter_mut().find(|(s, _)| *s == p.scope) {
                Some((_, g)) => g.push(p),
                None => groups.push((p.scope, vec![p])),
            }
        }
        for (scope, group) in groups {
            let mut items = group.into_iter();
            let Some(first) = items.next() else { continue };
            let (mut text, mut files) = (first.text, first.files);
            for p in items {
                text.push_str("\n\n");
                text.push_str(&p.text);
                files.extend(p.files);
                self.ledger.release(sid, p.ticket);
                self.network_input_dropped(p.ticket).await;
            }
            let owner_driven = self.rt.is_owner_driven(sid);
            if self.rt.is_paused_all() && !owner_driven {
                self.hold_while_paused(
                    sid,
                    Held::Routed {
                        id: None,
                        text,
                        files,
                        channel: None,
                        ticket: first.ticket,
                        scope,
                        defer: false,
                        origin: first.origin,
                    },
                );
                continue;
            }
            // A failure is already an `AgentEvent::Error` on `sid`.
            let _ = self
                .route(
                    sid,
                    None,
                    text,
                    files,
                    None,
                    first.ticket,
                    scope,
                    false,
                    owner_driven,
                    first.origin,
                )
                .await;
        }
    }

    /// Resolve `to` relative to `from` (50 §5.1): `session:<uuid>` must be a
    /// stored row (never created), `parent` and a direct child's name are
    /// conveniences, `peer:<name>` is a configured remote, `agent:<name>` is a roster
    /// agent's desk session. Unknown and
    /// malformed are one answer, so a guessed UUID learns nothing.
    async fn resolve(&mut self, from: SessionId, to: &str) -> Result<Target, String> {
        // 200 (Contract): `peer:<contact>/session:<x>` with no UUID says so.
        let unknown = || {
            crate::communication::network::access::bad_session_id(to)
                .unwrap_or_else(|| format!("unknown peer `{to}`"))
        };
        match PeerAddress::parse(to).ok_or_else(unknown)? {
            PeerAddress::Remote(name) => Ok(Target::Remote(name)),
            // Gap 5a: `agent:<name>` is that roster agent's desk session on this engine;
            // the route that follows still checks both scopes (an isolated desk is refused).
            PeerAddress::Agent(name) => {
                let desk = self
                    .store
                    .desk_session(&name)
                    .await
                    .map_err(|e| e.to_string())?;
                let Some(desk) = desk else {
                    // A rostered agent without a session row is not an unknown peer.
                    return Err(if self.is_rostered(&name) {
                        format!(
                            "agent:{name} has no live desk session on this engine (no desk has been opened for it yet)"
                        )
                    } else {
                        unknown()
                    });
                };
                let desk = self.successor_of(desk).await.unwrap_or(desk);
                self.mirror(desk).await;
                Ok(Target::Local(desk))
            }
            PeerAddress::Session(id) => {
                match self.store.session(id).await.map_err(|e| e.to_string())? {
                    // 125 §4.2: the hidden advisor child is never a peer.
                    Some(row) if row.kind == SessionKind::Advisor => {
                        Err(format!("`{to}` is not a peer"))
                    }
                    // 141 §5.4: nor is a watch-only harness subagent.
                    Some(row) if row.kind == SessionKind::Observed || row.observed.is_some() => {
                        Err(format!("`{to}`: {OBSERVED_PEER}"))
                    }
                    Some(_) => {
                        // 245: a restarted session's address reaches its successor.
                        let id = self.successor_of(id).await.unwrap_or(id);
                        self.mirror(id).await;
                        Ok(Target::Local(id))
                    }
                    None => Err(unknown()),
                }
            }
            PeerAddress::Relative(name)
                if name == "parent" && self.remote_parent.contains_key(&from) =>
            {
                Ok(Target::Uplink)
            }
            PeerAddress::Relative(name) if name == "parent" => {
                let parent = match self.sessions.get(&from).and_then(|l| l.parent.as_ref()) {
                    Some((p, _)) => Some(*p),
                    None => self
                        .store
                        .session(from)
                        .await
                        .map_err(|e| e.to_string())?
                        .and_then(|r| r.parent),
                };
                parent.map(Target::Local).ok_or_else(unknown)
            }
            PeerAddress::Relative(name) => {
                if let Some(child) = self
                    .store
                    .child_by_name(from, &name)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    return Ok(Target::Local(child));
                }
                // 183 §6.6: else an owner-scope root by its alias (`ops@xeus`, a desk on
                // any engine of the mesh); the route still checks both scopes. Only a root
                // its `@engine` owner wrote counts: any member can mint an alias.
                let (_, suffix) = name.rsplit_once('@').ok_or_else(unknown)?;
                let (me, names) = peer_mesh::engine_names().await;
                let root = self
                    .store
                    .root_by_alias(&name)
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .find(|(_, owner)| {
                        let here = owner.is_empty()
                            || mesh::self_id().is_some_and(|s| s == owner.as_str());
                        let owner_name = if here {
                            me.clone()
                        } else {
                            peer_mesh::engine_name(&names, owner)
                        };
                        suffix == owner || suffix == owner_name
                    })
                    .map(|(id, _)| id)
                    .ok_or_else(unknown)?;
                self.mirror(root).await;
                Ok(Target::Local(root))
            }
        }
    }

    /// [`Self::resolve`] per address, each to the canonical form
    /// (`session:<uuid>` | `peer:<name>`) or its refusal, in `to` order.
    async fn resolve_all(&mut self, from: SessionId, to: &[String]) -> Vec<Result<String, String>> {
        let mut out = Vec::with_capacity(to.len());
        for a in to {
            out.push(self.resolve(from, a).await.map(|t| match t {
                Target::Local(id) => format!("session:{id}"),
                Target::Remote(name) => format!("peer:{name}"),
                Target::Uplink => "parent".to_owned(),
            }));
        }
        out
    }

    /// A refused route as the sender reads it: its own disablement is named;
    /// another tree's existence, scope or opt-out is not disclosed (50 §2.3).
    fn route_error(&self, from: SessionId, to: SessionId, e: PolicyError) -> String {
        let same_tree = {
            let p = self.communication.0.read();
            p.root_of(from).ok() == p.root_of(to).ok()
        };
        match e {
            PolicyError::Disabled { session, .. } if session == from => {
                format!("send_message: {}: {e}", tools::communication::DISABLED)
            }
            PolicyError::Disabled { .. } if same_tree => {
                format!("send_message: {}: {e}", tools::communication::DISABLED)
            }
            PolicyError::SelfRoute(_) => "cannot message yourself".into(),
            PolicyError::NetworkDisabled => e.to_string(),
            _ => format!("unknown peer `session:{to}`"),
        }
    }

}

impl Agents {
    /// [`Withdraw`]: pull one queued (or held) input back out; its text.
    async fn withdraw_input(&mut self, session: SessionId, id: InputId) -> Result<String, String> {
        let Some(actor) = self.live(session) else {
            return Err("not queued".into());
        };
        // `SendError::HandlerError` displays as the inner `String`.
        let r = match actor {
            LiveActor::Native(a) => a.ask(WithdrawInput(id)).await.map_err(|e| e.to_string()),
            #[cfg(not(target_os = "ios"))]
            LiveActor::Acp(a) => a.ask(WithdrawInput(id)).await.map_err(|e| e.to_string()),
        };
        if r.is_ok() {
            // The queued input left the loop with its ticket: nothing is owed.
            let removed = self.ledger.withdrawn(session, id);
            if let Some(d) = self.child_delivery.get_mut(&session) {
                for ticket_id in removed {
                    d.clear_new_task_ticket(ticket_id);
                }
            }
            self.recheck_suppressed_for(session).await;
        }
        r
    }

    /// The ids of `session`'s held inputs ([`Cancel::hold_queue`]), in queue order.
    async fn held_ids(&self, session: SessionId) -> Vec<InputId> {
        let listed = match self.live(session) {
            Some(LiveActor::Native(a)) => a.ask(QueuedInputs).await.unwrap_or_default(),
            #[cfg(not(target_os = "ios"))]
            Some(LiveActor::Acp(a)) => a.ask(QueuedInputs).await.unwrap_or_default(),
            None => Vec::new(),
        };
        listed.into_iter().filter(|q| q.held).map(|q| q.id).collect()
    }
}

impl Agents {
    /// A human input reaches a queued child (01 §2.6): the permit wait is
    /// abandoned and the brief runs now, permit-free, as a human-opened
    /// turn. Returns the inputs held for the child, for [`Self::replay`]
    /// after the human's text.
    async fn promote(&mut self, child: SessionId) -> Vec<Held> {
        let Some(q) = self.queued.remove(&child) else {
            return Vec::new();
        };
        q.abort.abort();
        tracing::info!(child = %child, pool = q.pool.name(), root = %short_id(q.root), waited = q.since.elapsed().as_secs(), "queued child promoted by human input");
        self.start_child_turn(child, None, q.text, q.ticket, None)
            .await;
        q.held
    }

    /// Route the inputs held for a once-queued child, in arrival order and
    /// with their original flags, after its brief.
    async fn replay(&mut self, child: SessionId, held: Vec<Held>) {
        let owner_child = self.rt.is_owner_driven(child);
        for h in held {
            if self.rt.is_paused_all() && !owner_child {
                self.hold_while_paused(child, h);
                continue;
            }
            match h {
                Held::Routed {
                    id,
                    text,
                    files,
                    channel,
                    ticket,
                    scope,
                    defer,
                    origin,
                } => {
                    let _ = self
                        .route(
                            child,
                            id,
                            text,
                            files,
                            channel,
                            ticket,
                            scope,
                            defer,
                            owner_child,
                            origin,
                        )
                        .await;
                }
                Held::Quiet {
                    text,
                    files,
                    from,
                    raw_text,
                } => {
                    // 179 D6: if the recipient's tree is still individually paused after a global
                    // `pause_all` release, move the item into that agent's own hold.
                    if let Some(root) = self.paused_root(child).await {
                        self.hold(
                            root,
                            child,
                            Held::Quiet {
                                text,
                                files,
                                from,
                                raw_text,
                            },
                        );
                        continue;
                    }
                    match self.quiet(child, text).await {
                        Ok(()) => {
                            self.rt
                                .publish(AgentEvent::MessageDelivered {
                                    session: child,
                                    from,
                                    text: raw_text,
                                    contact: false,
                                })
                                .await;
                        }
                        Err(wrapped) => {
                            let ticket = self.ledger.admit(child, InputOrigin::Automatic, None);
                            let _ = self
                                .route(
                                    child,
                                    None,
                                    wrapped,
                                    files,
                                    None,
                                    ticket,
                                    None,
                                    false,
                                    owner_child,
                                    Some(crate::InputOrigin::Harness),
                                )
                                .await;
                            self.rt
                                .publish(AgentEvent::MessageDelivered {
                                    session: child,
                                    from,
                                    text: raw_text,
                                    contact: false,
                                })
                                .await;
                        }
                    }
                }
                Held::Peer(input) => {
                    // 179 D6: if the recipient's tree is still individually paused after a global
                    // `pause_all` release, move the peer exchange into that agent's own hold
                    // (same hold `enqueue_peer` would have used).
                    if let Some(root) = self.paused_root(child).await {
                        self.hold(root, child, Held::Peer(input));
                        continue;
                    }
                    let peer_allowed = owner_child
                        && PeerAddress::local(&input.record.from).is_some_and(|from| {
                            self.rt.pause_all_gate().same_owner_driven_tree(from, child)
                        });
                    if self.rt.is_paused_all() && !peer_allowed {
                        self.hold_while_paused(child, Held::Peer(input));
                        continue;
                    }
                    // 245: never the restarted session's runner: the exchange follows its
                    // successor (`peer_intake_failed` re-addresses it).
                    if self.successor_of(child).await.is_some() {
                        self.peer_intake_failed(PeerIntakeFailed {
                            session: child,
                            id: input.record.receipt.id,
                            ticket: input.ticket,
                            reason: "session restarted".into(),
                        })
                        .await;
                        continue;
                    }
                    match self.actor(child).await {
                        Ok(actor) => self.offer_peer(actor, child, *input, peer_allowed),
                        Err(reason) => {
                            self.peer_intake_failed(PeerIntakeFailed {
                                session: child,
                                id: input.record.receipt.id,
                                ticket: input.ticket,
                                reason,
                            })
                            .await;
                        }
                    }
                }
            }
        }
    }

    /// A queued child is stopped, closed, deleted or archived — or its
    /// parent is — before its permit came (01 §2.6): the wait is aborted,
    /// the brief's ticket released, its owning scope's `child:<id>` work
    /// settled as [`Self::claim_child_turn`] does, and every held input
    /// dropped. The child hears why as an `AgentEvent::Error`.
    async fn drop_queued(&mut self, child: SessionId) {
        self.drop_queued_quiet(child, &[]).await;
    }

    async fn drop_queued_quiet(&mut self, child: SessionId, quiet: &[SessionId]) {
        let Some(q) = self.queued.remove(&child) else {
            return;
        };
        q.abort.abort();
        tracing::info!(child = %child, pool = q.pool.name(), root = %short_id(q.root), waited = q.since.elapsed().as_secs(), "queued child dropped");
        self.ledger.release(child, q.ticket);
        if let Some(OwnedChild { scope, .. }) = self.owned_children.remove(&child) {
            self.network_settle_work(scope, &format!("child:{child}"))
                .await;
        }
        const WHY: &str = "spawn cancelled before it started";
        // 178 W8: nothing will come from it — the parent's wait goes, said once.
        child_waits::child_gone(
            self,
            &[child],
            "was dropped: its spawn was cancelled before it started",
            quiet,
        )
        .await;
        for h in q.held {
            match h {
                Held::Routed { ticket, .. } => {
                    self.ledger.release(child, ticket);
                    self.network_input_dropped(ticket).await;
                }
                Held::Quiet { .. } => {}
                Held::Peer(input) => {
                    self.peer_intake_failed(PeerIntakeFailed {
                        session: child,
                        id: input.record.receipt.id,
                        ticket: input.ticket,
                        reason: WHY.into(),
                    })
                    .await;
                }
            }
        }
        self.error(child, WHY.into()).await;
        self.recheck_suppressed_for(child).await;
    }

    /// [`PeerIntakeFailed`]'s body: the runner (or the supervisor, for an
    /// input never offered) did not take the exchange.
    async fn peer_intake_failed(&mut self, m: PeerIntakeFailed) {
        tracing::info!(session = %m.session, id = %m.id, "peer intake failed: {}", m.reason);
        if let Some(d) = self.child_delivery.get_mut(&m.session) {
            d.clear_new_task_ticket(m.ticket.id);
        }
        self.ledger.release(m.session, m.ticket);
        self.network_input_dropped(m.ticket).await;
        if self.follow_restart(m.session, m.id).await {
            self.idle_check(m.session).await;
            self.recheck_suppressed_for(m.session).await;
            return;
        }
        self.enqueued.remove(&m.id);
        self.full_intake_failed(m.id, &m.reason).await;
        match self.store.exchange_receipt(m.id).await {
            Ok(Some(r)) if r.state == PeerMessageState::Accepted => {
                // The runner did not settle the row itself (closed mailbox, refusal).
                match self.store.fail_exchange(m.id, &m.reason).await {
                    Ok(r) => self.peer_changed(&r).await,
                    Err(e) => tracing::error!(id = %m.id, "fail_exchange: {e:#}"),
                }
            }
            Ok(Some(r)) => self.peer_changed(&r).await,
            Ok(None) => {}
            Err(e) => tracing::error!(id = %m.id, "exchange_receipt: {e:#}"),
        }
        self.idle_check(m.session).await;
        self.recheck_suppressed_for(m.session).await;
    }

    /// 245: whether exchange `id`, refused by `session`'s runner, is the business of the
    /// session `RestartWithProfiles` replaced `session` with: re-addressed there while the
    /// refused offer was in flight, or re-addressed and enqueued there now. Never failed then.
    async fn follow_restart(&mut self, session: SessionId, id: Uuid) -> bool {
        let record = match self.store.exchange_record(id).await {
            Ok(Some(r)) if r.receipt.state == PeerMessageState::Accepted => r,
            _ => return false,
        };
        let Some(next) = self.successor_of(session).await else {
            return false;
        };
        if PeerAddress::local(&record.receipt.to) != Some(session) {
            return true;
        }
        let reply_expected = self.waits.contains_key(&id);
        let moved = match self.readdress_to_successor(&record, session, next, false).await {
            Ok((record, generation)) => {
                self.enqueue_peer(record, generation, false, reply_expected)
                    .await
            }
            Err(e) => Err(e),
        };
        match moved {
            Ok(()) => true,
            Err(e) => {
                tracing::info!(%session, %next, %id, "245: message not carried to the restarted session: {e}");
                false
            }
        }
    }
}

/// How long a routed input id stays a recognised retry (`Agents::seen`).
const SEEN_TTL: Duration = Duration::from_secs(600);

