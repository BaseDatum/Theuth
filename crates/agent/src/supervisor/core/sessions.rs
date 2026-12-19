impl Agents {
    /// Live actor for `id`, resuming from the store (or creating the row) when
    /// needed. `acp` = `(harness, cwd, cap, skills)` runs a new child on an external
    /// harness (design doc 06 §3.2, 75 §4); a row whose `agent` column is set resumes on one.
    /// `pick` = `(model, effort)` chosen by the spawning parent for a new child
    /// (01 §2.4); `None` entries fall back to the subagent config.
    ///
    /// A boxed future, not an `async fn`: an `async fn` body (and everything it awaits) is compiled
    /// again in every crate that polls it; through this box other crates share one compiled copy.
    pub(crate) fn session<'a>(
        &'a mut self,
        id: Option<SessionId>,
        parent: Option<(SessionId, &'a str)>,
        acp: Option<AcpSpawn>,
        pick: (Option<&'a str>, Option<&'a str>),
    ) -> futures::future::BoxFuture<'a, anyhow::Result<(SessionId, LiveActor)>> {
        Box::pin(async move {
            let id = id.unwrap_or_default();
            if let Some(live) = self.sessions.get(&id).filter(|l| l.actor.is_alive()) {
                return Ok((id, live.actor.clone()));
            }
            // 51 §4.4: a closed private id is never recreated as a durable row.
            if self.closing.contains(&id) {
                anyhow::bail!("session closed");
            }
            // A private member, or a new child of one, lives in its root's tree.
            let private_root = self
                .private_member
                .get(&id)
                .or_else(|| parent.and_then(|p| self.private_member.get(&p.0)))
                .copied();
            let store = private_root
                .and_then(|r| self.private.get(&r))
                .map_or_else(|| self.store.clone(), |p| (*p.store).clone());
            let resources = private_root
                .and_then(|r| self.private.get(&r))
                .map_or_else(|| self.durable_resources.clone(), |p| p.resources.clone());
            let row = store.session(id).await?;
            // 125 §4.1/§4.2: the hidden advisor child is never a peer; the
            // advised session's loop hooks switch on when a link exists.
            let kind = row.as_ref().map(|r| r.kind).unwrap_or_default();
            // 141 §5.4: a watch-only child is the harness's; nothing here drives it.
            if kind == SessionKind::Observed || row.as_ref().is_some_and(|r| r.observed.is_some()) {
                anyhow::bail!("{OBSERVED}");
            }
            let advised = kind.is_conversational() && store.advisor_link(id).await?.is_some();
            if kind == SessionKind::Advisor {
                self.advisors.insert(id);
                self.communication.0.write().record_hidden(id);
            }
            let harness = acp
                .as_ref()
                .map(|a| a.0.clone())
                .or_else(|| row.as_ref().and_then(|r| r.agent.clone()));
            if let Some(_name) = harness {
                #[cfg(target_os = "ios")]
                anyhow::bail!("external ACP harnesses are not supported on iOS");
                #[cfg(not(target_os = "ios"))]
                {
                    if private_root.is_some() {
                        anyhow::bail!("remote agents are unavailable in a private session");
                    }
                    let (cwd, cap, skills) = acp.map_or((None, None, Vec::new()), |a| (a.1, a.2, a.3));
                    let actor = self
                        .acp_session(id, row, parent, _name, cwd, pick, cap, skills, None)
                        .await?;
                    return Ok((id, actor));
                }
            }
            // 136 R-22: the cap set before a restart still meters the resumed turn.
            let budget = store.budget(id).await?;
            let desk = row.as_ref().and_then(|r| r.desk.clone());
            let stream_of = row.as_ref().and_then(|r| r.stream_of);
            if let Some(desk_id) = stream_of {
                self.stream_owners.insert(id, desk_id);
                self.sync_child_defaults();
            }
            let stream_label = if stream_of.is_some() {
                row.as_ref().and_then(|r| r.name.clone())
            } else if desk.is_some() {
                Some("s0".to_owned())
            } else {
                None
            };
            let mut inherited_fallback: Vec<crate::FallbackModel> = Vec::new();
            let (model, effort, state, parent, resumed) = match row {
                Some(row) => {
                    let (epoch, head, history) = store.frame(id).await?;
                    // A row with history belonged to an earlier process whose work
                    // cannot be proven stopped (47 §4.5), see `Agents::ledger`.
                    let resumed = epoch > 0 || !history.is_empty();
                    let mut state = SessionState::resume(epoch, head, history);
                    // 47 §5.2: the structured plan, not a parsed summary.
                    let todos = store.todos(id).await?;
                    state.todos = todos.items;
                    state.todo_version = todos.version;
                    // 109 §4.5: the persisted `last_stop` / `finished_at`, so a
                    // cold session reports its real end after a restart.
                    if let Ok(Some(stop)) = store.last_stop(id).await {
                        self.last_stop.entry(id).or_insert(stop);
                    }
                    (
                        self.resolve_model(&row.model),
                        row.effort,
                        state,
                        row.parent.zip(row.name),
                        resumed,
                    )
                }
                None => {
                    // 01a25c67: a native child of a desk that names no `model` runs on the
                    // desk's model, so it carries the desk's usage-limit `fallback:` list.
                    if pick.0.is_none()
                        && let Some((p, _)) = parent
                        && let Some(l) = self.desk_fallbacks.get(&self.desk_subject(p))
                    {
                        inherited_fallback = l.clone();
                    }
                    let (model, effort) = match parent {
                        // 148 E2 / 194 / F6: single shared resolver used by both
                        // child creation and the prompt/tool description text.
                        Some((p, _)) => {
                            let (model, effort, _) = self.resolve_child_launch(Some(p), pick);
                            (model, effort)
                        }
                        None => {
                            let model =
                                self.resolve_model(pick.0.unwrap_or(self.default_model.as_str()));
                            let effort = pick
                                .1
                                .map(str::to_owned)
                                .or_else(|| self.default_effort.clone())
                                .filter(|e| {
                                    pick.1.is_some()
                                        || model
                                            .0
                                            .model
                                            .as_ref()
                                            .is_none_or(|m| m.validate_effort(e).is_ok())
                                });
                            (model, effort)
                        }
                    };
                    store
                        .create_session(
                            id,
                            &model.0.id,
                            parent.map(|p| p.0),
                            parent.map(|p| p.1),
                            None,
                        )
                        .await?;
                    // `tool_registry`: under `cfg(test)` only this test's live registry, never a
                    // dead one another test's runtime left registered (that failed every new root).
                    if parent.is_none()
                        && desk.is_none()
                        && let Some(reg) = crate::communication::network::tool_registry()
                            .ok()
                            .flatten()
                    {
                        let defaults = reg.ask(DefaultHiddenCategories).await?;
                        if !defaults.is_empty() {
                            store.set_session_hidden(id, &defaults).await?;
                            if private_root.is_some() {
                                // `inherit_approvals` reads the durable store; private roots
                                // persist to their private store, so seed the registry directly.
                                reg.ask(RestoreHidden {
                                    session: id,
                                    tools: defaults,
                                })
                                .await?;
                            }
                        }
                    }
                    if let Some(e) = &effort {
                        store.set_effort(id, Some(e)).await?;
                    }
                    // 01a25fc9-e3ef #4: a spawned child with an explicit `model:` keeps
                    // its explicit marker across restarts.
                    if parent.is_some()
                        && pick.0.is_some()
                        && let Err(e) = store.set_model_explicit(id, true).await
                    {
                        tracing::warn!(session = %id, "set_model_explicit: {e:#}");
                    }
                    (
                        model,
                        effort,
                        SessionState::resume(0, None, Vec::new()),
                        parent.map(|(p, n)| (p, n.to_string())),
                        false,
                    )
                }
            };
            let depth = store.depth(id).await?;
            self.inherit_approvals(id, parent.as_ref().map(|p| p.0))
                .await;
            // A private tree is never mirrored into the peer topology (51 §4.2);
            // `mirror` reads the durable store, so for a member this is a no-op.
            self.mirror(id).await;
            // 50 §8: a peer-opened bounded turn draws from the recipient's own
            // orchestrator tree (01 §2.6) — resolved here for a new child and
            // for a session loaded lazily after a restart alike.
            let root = match &parent {
                Some((p, _)) => store.root_of(*p).await?,
                None => id,
            };
            let permits = self.tree_pools(root).native.clone();
            // 137: register with the endless service — the pump starts when
            // `sessions.memory` is `endless`; a private tree hands over its own
            // store. A native child of a parent running the endless frame gets
            // the R1-D1 note (its opener carries the view, `start_child_turn`).
            // 238: a desk stream shares its desk's exact system prompt (never CHILD_VIEW_NOTE).
            let parent_view = kind != SessionKind::Stream
                && parent
                    .as_ref()
                    .is_some_and(|(p, _)| self.endless.active(*p));
            let forked_log_frame = match stream_of {
                Some(desk_id) => match self.live(desk_id) {
                    Some(LiveActor::Native(desk_actor)) => desk_actor
                        .ask(crate::loop_::LogMemoryNow)
                        .await
                        .ok()
                        .flatten()
                        .filter(|snap| snap.initialized)
                        .map(|snap| (snap.marker_count, snap.marker_blocks, snap.ledger)),
                    _ => None,
                },
                None => None,
            };
            // 01a25fc9-e3ef #1: a desk parallel stream (`stream_of = Some(desk_id)`)
            // inherits its desk's usage-limit fallback list and configured primary.
            let (fallback_list, fallback_primary) = if let Some(l) = self.desk_fallbacks.get(&id) {
                (self.resolve_fallback(id, l), Some(self.desk_primary(id)))
            } else if let Some(desk_id) = stream_of
                && let Some(l) = self.desk_fallbacks.get(&desk_id)
            {
                (
                    self.resolve_fallback(id, l),
                    Some(self.desk_primary(desk_id)),
                )
            } else {
                (
                    self.resolve_fallback(id, &inherited_fallback),
                    Some(model.0.id.clone()),
                )
            };
            let model_explicit = store.model_explicit(id).await.unwrap_or(false);
            let desk_suggestions = self.desk_suggestions.get(&id).copied().unwrap_or_else(|| {
                desk.as_deref()
                    .zip(self.identity.as_ref())
                    .is_some_and(|(agent, src)| src.desk_suggestions(agent))
            });
            let attached = Attached {
                model: model.0.clone(),
                effort: effort.as_deref().and_then(effort_of),
                agent: desk.unwrap_or_else(|| "theuth".to_owned()),
                store: private_root.map(|_| store.clone()),
            };
            if let Err(e) = self.endless.attach(id, attached).await {
                tracing::warn!(session = %id, "endless attach: {e:#}");
            }
            // 183 §7.6, Z3-R2: a contact's inbox is capped and default-deny before its actor
            // exists (after a restart, or a child result waking it), failing closed: limits not
            // installed, no actor.
            self.reinstall_contact_limits(id)
                .await
                .map_err(|e| anyhow::anyhow!(e))?;
            // Unbounded (R2.6): `route` awaits `tell_input` inside a supervisor
            // handler; a full bounded mailbox here would stall the engine.
            let mut session = Session::new(
                id,
                depth,
                model,
                effort.as_deref().and_then(effort_of),
                state,
                self.cfg.clone(),
                self.compact_style.clone(),
                self.title_model.clone(),
                self.vision_model.clone(),
                self.escalate_model.clone(),
                self.subagent_model.clone(),
                store,
                self.client.clone(),
                self.auth.clone(),
                self.rt.clone(),
                self.catalog.clone(),
                self.pool.clone(),
                permits,
                resources,
            )
            .with_kind(kind)
            .with_desk_suggestions(desk_suggestions)
            .with_fallback(fallback_list, fallback_primary)
            .with_fallback_explicit(model_explicit)
            .with_stream(stream_of, stream_label)
            .with_advisor(advised)
            .with_budget(budget)
            .with_polish_model(self.polish_model.clone())
            .with_approval_model(self.approval_model.clone())
            .with_knowledge_harvester_model(self.knowledge_harvester_model.clone())
            .with_role_efforts(self.role_efforts.clone())
            .with_subagent_effort(self.subagent_effort.clone())
            .with_epochs_settings(self.epochs_settings.clone())
            .with_endless(self.endless.clone())
            .with_log(self.log_index.clone())
            .with_parent_view(parent_view)
            .with_limit_gate(self.limit_gate.clone())
            .with_clock(self.clock.clone())
            .with_limits(self.limits.clone());
            if let Some((marker_count, marker_blocks, ledger)) = forked_log_frame {
                session = session.with_forked_log_frame(marker_count, marker_blocks, ledger);
            }
            let direct_owner_turn = Some(session.direct_owner_turn_flag());
            let actor = Session::spawn_with_mailbox(session, runtime::subscriber_mailbox());
            let actor = LiveActor::Native(actor);
            self.ledger
                .register(id, parent.as_ref().map(|p| p.0), resumed);
            if let Some((p, ref n)) = parent {
                self.display_activity.record_parent(id, p, n.clone());
            }
            self.display_activity.clear_stopped(id);
            self.sessions.insert(
                id,
                Live {
                    actor: actor.clone(),
                    parent,
                    kind,
                    direct_owner_turn,
                },
            );
            // A new child of a private tree joins it: the registry learns the
            // superset so its resources and every owner's routing cover it.
            if let Some(root) = private_root
                && !self.private_member.contains_key(&id)
            {
                self.private_member.insert(id, root);
                if let Some(p) = self.private.get_mut(&root) {
                    p.members.push(id);
                }
                self.open_tree(root).await;
            }
            Ok((id, actor))
        })
    }
}

impl Agents {
    /// [`Self::mirror`] given its lineage read, which 176 E1 may have done
    /// off the mailbox: a no-op when `id` became known meanwhile, and a root
    /// already known keeps its live scope (a `SetPeerScope` since the read
    /// is never undone).
    fn apply_lineage(&self, id: SessionId, lineage: anyhow::Result<store::communication::Lineage>) {
        let lineage = match lineage {
            Ok(l) => l,
            // No row: nothing to mirror; every route for `id` fails closed.
            Err(e) if e.downcast_ref::<CommError>() == Some(&CommError::NotFound) => return,
            Err(e) => {
                tracing::error!(session = %id, "lineage: {e:#}");
                return;
            }
        };
        let mut p = self.communication.0.write();
        if p.root_of(id).is_ok() {
            return;
        }
        let root = lineage.root();
        if p.root_of(root).is_err() {
            if let Err(e) = p.record_root(root, lineage.scope) {
                tracing::error!(session = %root, "record_root: {e}");
                return;
            }
            if lineage.alias.is_some() {
                let _ = p.set_scope(root, lineage.scope, lineage.alias.clone());
            }
        }
        // Root first, then each child of the one just recorded.
        for pair in lineage.chain.windows(2).rev() {
            if let Err(e) = p.record_child(pair[0], pair[1]) {
                tracing::error!(session = %pair[0], "record_child: {e}");
                return;
            }
        }
    }

    /// Spawn an [`AcpChild`] for `id` on harness `name` — an `agents.yaml`
    /// entry, else a registered node (32 §6.5) — a new row (model column = the
    /// harness name) or a resume of `row` with its stored ACP session id
    /// (design doc 06 §3.2, §3.6). For a node, `pick` (model, effort) and
    /// `cap` travel in `session/new` `_meta` with the parent's identity (67
    /// §8); a local harness picks its own. A new child on a local harness
    /// gets the `always` skills plus `skills` written into its cwd first
    /// (75 §4); the actor removes them when it stops.
    #[allow(clippy::too_many_arguments)]
    #[cfg(not(target_os = "ios"))]
    async fn acp_session(
        &mut self,
        id: SessionId,
        row: Option<SessionSummary>,
        parent: Option<(SessionId, &str)>,
        name: String,
        cwd: Option<PathBuf>,
        pick: (Option<&str>, Option<&str>),
        cap: Option<Risk>,
        skills: Vec<String>,
        initial_root: Option<AcpInitialRoot>,
    ) -> anyhow::Result<LiveActor> {
        let entries = acp::load(&self.rt.data_dir)?;
        let (harness, engine) = crate::peers::parse_agent(&name).map_err(anyhow::Error::msg)?;
        let node = self
            .nodes
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(engine)
            .map(|(_, d)| d.clone());
        let abs_data_dir = if self.rt.data_dir.is_absolute() {
            self.rt.data_dir.clone()
        } else {
            std::env::current_dir()
                .map(|d| d.join(&self.rt.data_dir))
                .unwrap_or_else(|_| self.rt.data_dir.clone())
        };
        let parent_env = row
            .as_ref()
            .and_then(|r| r.parent)
            .or_else(|| parent.map(|(p, _)| p))
            .map_or_else(String::new, |p| p.to_string());
        enum PendingTransport {
            Process(Box<acp::Entry>),
            Dial(Arc<dyn acp::Dialer>),
        }
        let (
            pending_transport,
            fallback_model,
            meta,
            model,
            effort,
            harness_skills,
            mcp,
            mcp_allow,
            steer,
            plugin_wire,
            remote_engine,
        ) = match (harness, entries.get(engine), node) {
            // A local harness: `model` and `effort` through its options
            // after `session/new` (67 §8, 75 §8).
            (None, Some(entry), _) => {
                let mut entry_cfg = entry.clone();
                let mut claude_plugin_dir = None;
                if entry_cfg.plugin_enabled() {
                    let plugin_root = crate::harness_plugins::plugin_root(&abs_data_dir);
                    let detected = acp::HarnessKind::detect(
                        Some(engine),
                        Some(&entry_cfg.command),
                        &entry_cfg.args,
                        None,
                    );
                    match detected {
                        Some(acp::HarnessKind::Claude) | None => {
                            match crate::harness_plugins::extract_plugin(
                                &abs_data_dir,
                                acp::HarnessKind::Claude.plugin_dir_name(),
                            ) {
                                Ok(dir) => claude_plugin_dir = Some(dir),
                                Err(e) => tracing::warn!(
                                    harness = %engine,
                                    "failed to extract claude-code plugin: {e}"
                                ),
                            }
                        }
                        Some(acp::HarnessKind::Codex) => {
                            if let Err(e) = crate::harness_plugins::extract_plugin(
                                &abs_data_dir,
                                acp::HarnessKind::Codex.plugin_dir_name(),
                            ) {
                                tracing::warn!(harness = %engine, "failed to extract codex plugin: {e}");
                            } else {
                                let existing =
                                    entry_cfg.env.get("CODEX_CONFIG").map(String::as_str);
                                match crate::harness_plugins::build_codex_config(
                                    &plugin_root,
                                    existing,
                                ) {
                                    Ok(json) => {
                                        entry_cfg.env.insert("CODEX_CONFIG".to_owned(), json);
                                    }
                                    Err(e) => tracing::warn!(
                                        harness = %engine,
                                        "failed to build CODEX_CONFIG: {e}"
                                    ),
                                }
                            }
                        }
                        Some(acp::HarnessKind::Omp) => {
                            match crate::harness_plugins::extract_plugin(
                                &abs_data_dir,
                                acp::HarnessKind::Omp.plugin_dir_name(),
                            ) {
                                Ok(dir) => crate::harness_plugins::append_omp_args(
                                    &mut entry_cfg.args,
                                    &dir.join("theuth.ts"),
                                ),
                                Err(e) => tracing::warn!(
                                    harness = %engine,
                                    "failed to extract omp plugin: {e}"
                                ),
                            }
                        }
                        Some(acp::HarnessKind::Antigravity) => {
                            if let Err(e) = crate::harness_plugins::extract_plugin(
                                &abs_data_dir,
                                acp::HarnessKind::Antigravity.plugin_dir_name(),
                            ) {
                                tracing::warn!(
                                    harness = %engine,
                                    "failed to extract antigravity plugin: {e}"
                                );
                            } else if let Some(home) = std::env::home_dir()
                                && let Err(e) = crate::harness_plugins::install_antigravity_plugin(
                                    &plugin_root,
                                    &home,
                                )
                            {
                                tracing::warn!(
                                    harness = %engine,
                                    "failed to install antigravity plugin: {e}"
                                );
                            }
                        }
                    }
                }
                let theuth_bin = std::env::current_exe()
                    .ok()
                    .map(|p| {
                        std::fs::canonicalize(&p)
                            .unwrap_or(p)
                            .to_string_lossy()
                            .into_owned()
                    })
                    .unwrap_or_default();
                entry_cfg
                    .env
                    .insert("THEUTH_SESSION_ID".to_owned(), id.to_string());
                entry_cfg.env.insert(
                    "THEUTH_DATA_DIR".to_owned(),
                    abs_data_dir.to_string_lossy().into_owned(),
                );
                entry_cfg.env.insert("THEUTH_BIN".to_owned(), theuth_bin);
                entry_cfg
                    .env
                    .insert("THEUTH_HARNESS".to_owned(), engine.to_owned());
                entry_cfg.env.insert("THEUTH_PARENT".to_owned(), parent_env);
                (
                    PendingTransport::Process(Box::new(entry_cfg)),
                    entry.model.clone(),
                    None,
                    pick.0.map(str::to_owned),
                    pick.1.map(str::to_owned),
                    Some((
                        entry.skills.unwrap_or(true),
                        entry
                            .skills_dir
                            .clone()
                            .unwrap_or_else(|| acp::DEFAULT_SKILLS_DIR.into()),
                    )),
                    entry.mcp_enabled(),
                    entry.mcp_allow.clone(),
                    entry.steer_for(Some(engine)),
                    Some((engine.to_owned(), claude_plugin_dir)),
                    None,
                )
            }
            // A node: native there, or its own `harness`; either way the
            // instructions ride in `session/new` `_meta`.
            (_, _, Some(dialer)) => {
                let (inherited_project, inherited_envs) = match parent {
                    Some((parent_id, _)) => {
                        let proj = self
                            .store
                            .session(parent_id)
                            .await
                            .ok()
                            .flatten()
                            .and_then(|r| r.project);
                        let envs =
                            self.store
                                .session_environments(parent_id)
                                .await
                                .map_err(|e| {
                                    anyhow::anyhow!(
                                        "load parent session {parent_id} environments: {e:#}"
                                    )
                                })?;
                        (proj, envs)
                    }
                    None => (None, Vec::new()),
                };
                let remote_engine = dialer.engine_id().map(str::to_owned);
                let meta = acp::SessionMeta {
                    model: pick.0.map(str::to_owned),
                    effort: pick.1.map(str::to_owned),
                    tools: cap,
                    parent: parent.map(|p| p.0.to_string()),
                    parent_engine: dialer.caller_id(),
                    harness: harness.map(str::to_owned),
                    project: inherited_project,
                    environments: inherited_envs,
                };
                (
                    PendingTransport::Dial(dialer),
                    // A node's native session reports no model select, and the child's `agent` and `model`
                    // columns hold the node's name: the spawn's own model is the one it runs, recorded as the
                    // `harness_model` unless the node reports one (a harness on it does).
                    pick.0.map(str::to_owned),
                    Some(meta),
                    None,
                    None,
                    None,
                    false,
                    Vec::new(),
                    acp::Steer::default(),
                    None,
                    remote_engine,
                )
            }
            _ => anyhow::bail!(
                "{}",
                crate::peers::unknown(engine, &entries, &node_lines(&self.nodes))
            ),
        };
        let cwd_path = cwd
            .clone()
            .or_else(|| {
                row.as_ref()
                    .and_then(|r| r.cwd.as_deref().map(PathBuf::from))
            })
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        // 75 §4: skills into the cwd before the row exists, so a bad cwd or
        // name is a clean spawn error. A resume (75 §10) writes the row's
        // stored names back — the stopped actor removed them; a directory
        // still there is left alone, and a name no longer in the index is
        // dropped with a warning and a note to the child, not a failure.
        let mut stored_names = Vec::new();
        let mut notes = Vec::new();
        let names: &[String] = match &row {
            Some(_) => {
                let index = crate::skills::index(&crate::skills::dir(&self.rt.data_dir));
                for name in self.store.acp_skills(id).await? {
                    if index.iter().any(|s| s.name == name) {
                        stored_names.push(name);
                    } else {
                        tracing::warn!(session = %id, skill = %name, "stored skill no longer exists, not materialised on resume");
                        notes.push(format!(
                            "skill {name} no longer exists and was not materialised"
                        ));
                    }
                }
                &stored_names
            }
            None => &skills,
        };
        let materialised = match (&row, harness_skills) {
            (_, Some((true, dir))) => crate::skills::materialise(
                &crate::skills::dir(&self.rt.data_dir),
                &cwd_path,
                &dir,
                names,
                &id.to_string(),
            )
            .map_err(anyhow::Error::msg)?,
            (None, Some((false, _))) if !skills.is_empty() => {
                anyhow::bail!("`{engine}` has `skills: false` in agents.yaml")
            }
            (None, None) if !skills.is_empty() => {
                anyhow::bail!("`skills` cannot be written into a node's cwd")
            }
            _ => Default::default(),
        };
        let mcp_servers = if mcp {
            vec![mcp_shim(&self.rt.data_dir, id, &mcp_allow)?]
        } else {
            Vec::new()
        };
        // An existing row belonged to an earlier process (see `Agents::ledger`).
        let resumed = row.is_some();
        let (parent, resume) = match row {
            Some(row) => {
                if row.remote_engine.is_none()
                    && let Some(eng) = remote_engine.as_deref()
                    && let Err(e) = self.store.set_remote_engine(id, eng).await
                {
                    tracing::warn!(session = %id, "set_remote_engine: {e:#}");
                }
                (row.parent.zip(row.name), self.store.acp_session(id).await?)
            }
            None => {
                self.store
                    .create_session(id, &name, parent.map(|p| p.0), parent.map(|p| p.1), None)
                    .await?;
                // 06 §8.4: the resolved cwd is stored, so a resume passes
                // the session's own directory (opencode 2 requires it).
                if let Err(e) = self
                    .store
                    .set_acp(id, &name, Some(&cwd_path), &skills)
                    .await
                {
                    let _ = self.store.delete_session(id).await;
                    return Err(e);
                }
                if let Some(eng) = remote_engine.as_deref()
                    && let Err(e) = self.store.set_remote_engine(id, eng).await
                {
                    let _ = self.store.delete_session(id).await;
                    return Err(e);
                }
                (parent.map(|(p, n)| (p, n.to_string())), None)
            }
        };
        // Apply root metadata + initial environments, restore overlay/guard, and build the wrapped
        // transport BEFORE spawning `AcpChild`; on any failure on a fresh session, tear down env
        // state and delete the DB row so nothing leaks unguarded (joint review #4).
        let setup_res: anyhow::Result<(acp::Transport, bool)> = async {
            if let Some(init) = initial_root {
                tools::seat::set_cwd(id, Some(cwd_path.clone()));
                if init.project.is_some() {
                    self.store.set_project(id, init.project.as_deref()).await?;
                    self.search.invalidate();
                }
                if let Some(nb) = init.notebook.as_deref().filter(|n| !n.is_empty()) {
                    self.store.set_notebook(id, Some(nb)).await?;
                }
                if let Some(mesh_id) = init.mesh_id.as_deref().filter(|s| !s.is_empty()) {
                    self.store.set_mesh_id(id, Some(mesh_id)).await?;
                }
                if init.system {
                    self.store.set_kind(id, SessionKind::System).await?;
                }
                let env_workspace = if init.system {
                    None
                } else {
                    crate::env_hooks::set_session_created_lens(id, init.workspace.clone());
                    init.workspace.as_deref()
                };
                resolve_and_persist_initial_session_environments(
                    &self.store,
                    &self.store,
                    id,
                    init.environments.as_deref(),
                    init.project.as_deref(),
                    env_workspace,
                )
                .await
                .map_err(anyhow::Error::msg)?;
            }
            self.inherit_approvals(id, parent.as_ref().map(|p| p.0))
                .await;
            // 193 B1: the child's tools (its MCP shim's `session_call_tool`) resolve relative paths
            // where the harness runs, keeping the parent's write_root. The registry's `SetParent` is
            // a `tell` and `inherit_approvals` may already have seated the child from its row (an
            // entry `seat::inherit` would not touch), so copy the write_root here, then the cwd.
            if let Some((p, _)) = &parent
                && tools::seat::seat_of(id).write_root.is_none()
            {
                tools::seat::set_write_root(id, tools::seat::seat_of(*p).write_root);
            }
            tools::seat::set_cwd(id, Some(cwd_path.clone()));
            self.mirror(id).await;
            // 232 §6–7 / R6 #3: refuse to spawn any ACP/external harness child if environment
            // restoration or guard setup paused the session (fail closed: never spawn unguarded).
            refuse_if_session_env_paused(id)?;
            // Apply session environment overlay (and SpawnWrap when guarded) after `inherit_approvals`
            // has materialized any inherited or initial environments.
            let mut disable_inner_sandbox = false;
            let transport = match pending_transport {
                PendingTransport::Dial(dialer) => acp::Transport::Dial(dialer),
                PendingTransport::Process(mut entry_cfg) => {
                    // 254 P1: an external harness runs in the user's login environment (its PATH, its SSH
                    // agent): a child started while the engine still reads it waits for it.
                    platform::env::login_env_ready().await;
                    if let Some(ov) = tools::spawn_wrap::fetch_session_overlay(id).await? {
                        let overlay_env = tools::spawn_wrap::resolved_overlay_env(&ov);
                        for (k, v) in overlay_env {
                            entry_cfg.env.insert(k, v);
                        }
                        if ov.guarded {
                            let Some(wrap) = tools::spawn_wrap::spawn_wrap() else {
                                anyhow::bail!(
                                    "environment requires guard: sandboxed, but no guard runtime (SpawnWrap) is installed"
                                );
                            };
                            // 232 §8: disable inner harness sandboxes so theuth's outer OS guard is
                            // the single kernel boundary (avoids macOS nested Seatbelt exit 71).
                            // - Claude Code (`claude-agent-acp`): handled via `_meta.claudeCode.options`
                            //   (`settings: {"sandbox":{"enabled":false}}` + `sandbox: {"enabled":false}`)
                            //   inside `acp::Harness::connect_with_disable_inner_sandbox`.
                            // - Codex (`codex-acp`): handled via ACP mode `agent-full-access` inside
                            //   `connect_with_disable_inner_sandbox`; direct `codex` CLI gets `--sandbox`.
                            disable_inner_sandbox = true;
                            let kind = acp::HarnessKind::detect(
                                Some(engine),
                                Some(&entry_cfg.command),
                                &entry_cfg.args,
                                None,
                            );
                            if kind == Some(acp::HarnessKind::Codex) {
                                let is_codex_acp = entry_cfg.command.contains("codex-acp")
                                    || entry_cfg.args.iter().any(|a| a.contains("codex-acp"));
                                if !is_codex_acp
                                    && !entry_cfg
                                        .args
                                        .iter()
                                        .any(|a| a == "--sandbox" || a.contains("sandbox_mode"))
                                {
                                    entry_cfg.args.push("--sandbox".to_owned());
                                    entry_cfg.args.push("danger-full-access".to_owned());
                                }
                            }
                            let wrapped = wrap
                                .wrap_command(tools::spawn_wrap::SpawnSpec {
                                    session: id,
                                    program: PathBuf::from(&entry_cfg.command),
                                    args: entry_cfg.args.clone(),
                                    cwd: cwd_path.clone(),
                                    env: entry_cfg.env.clone(),
                                    is_pty: false,
                                    requested_envs: ov.env_names.clone(),
                                })
                                .await?;
                            entry_cfg.command = wrapped.program.to_string_lossy().into_owned();
                            entry_cfg.args = wrapped.args;
                            entry_cfg.env = wrapped.env;
                        }
                    }
                    acp::Transport::Process(entry_cfg.config())
                }
            };
            Ok((transport, disable_inner_sandbox))
        }
        .await;
        let (transport, disable_inner_sandbox) = match setup_res {
            Ok(v) => v,
            Err(e) => {
                if !resumed {
                    crate::env_hooks::notify_session_ended(id).await;
                    let _ = self.store.delete_session(id).await;
                }
                return Err(e);
            }
        };
        // 176 A2: a child parked idle is back. Like `relaunch_acp_child`,
        // a cancelled last turn is not to be picked up from the replay.
        if let Some(at) = self.parked.remove(&id) {
            tracing::info!(
                "acp: resumed parked child session={id} after={}s",
                at.elapsed().as_secs()
            );
            if self
                .last_stop
                .get(&id)
                .is_some_and(|(r, _)| r == "cancelled")
            {
                notes.push(crate::acp_child::CANCELLED_NOTE.to_owned());
            }
        }
        // 01a25e20-27c3: an ACP child of a desk inherits its fallback list unless
        // the spawn explicitly named a `model:` (explicit models are never replaced).
        if !resumed && let Some((p, _)) = parent {
            if pick.0.is_some() {
                self.acp_fallbacks.entry(id).or_default().explicit = true;
                if let Err(e) = self.store.set_model_explicit(id, true).await {
                    tracing::warn!(session = %id, "set_model_explicit: {e:#}");
                }
            } else if let Some(l) = self
                .desk_fallbacks
                .get(&p)
                .cloned()
                .or_else(|| self.acp_fallbacks.get(&p).map(|st| st.list.clone()))
                && !l.is_empty()
            {
                self.acp_fallbacks
                    .entry(id)
                    .or_insert_with(|| AcpFallbackState {
                        list: l,
                        next: 0,
                        explicit: false,
                    });
            }
        }
        if self.store.model_explicit(id).await.unwrap_or(false) {
            self.acp_fallbacks.entry(id).or_default().explicit = true;
        }
        // Unbounded (R2.6): the supervisor `tell`s into this mailbox from
        // its own handlers and must never block on a chatty harness.
        let supervisor = self
            .self_ref
            .clone()
            .or_else(|| ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten());
        let child = AcpChild::new(
            id,
            name,
            transport,
            cwd_path,
            resume,
            fallback_model,
            meta,
            model,
            effort,
            self.request_deadline(),
            self.store.clone(),
            self.rt.clone(),
            materialised,
            mcp_servers,
        )
        .with_activity(self.cfg.activity)
        .with_steer(steer)
        .with_clock(self.clock.clone())
        .with_supervisor(supervisor)
        .with_disable_inner_sandbox(disable_inner_sandbox);
        let child = match plugin_wire {
            Some((key, claude_dir)) => child.with_plugin(key, claude_dir),
            None => child,
        };
        let actor = LiveActor::Acp(AcpChild::spawn_with_mailbox(
            child,
            runtime::subscriber_mailbox(),
        ));
        if let LiveActor::Acp(a) = &actor {
            for n in notes {
                let _ = a.tell(crate::acp_child::Note(n)).await;
            }
        }
        self.ledger
            .register(id, parent.as_ref().map(|p| p.0), resumed);
        if let Some((p, ref n)) = parent {
            self.display_activity.record_parent(id, p, n.clone());
        }
        self.display_activity.clear_stopped(id);
        self.sessions.insert(
            id,
            Live {
                actor: actor.clone(),
                parent,
                kind: SessionKind::Chat,
                direct_owner_turn: None,
            },
        );
        Ok(actor)
    }
}

impl Agents {
    /// 232 §21.1 / §15 / B9: subagents inherit the parent session's active environment
    /// set and may only narrow it (never re-resolve or widen), then materialize any
    /// persisted active environments for `id` and refresh the sync policy/MCP caches.
    /// Fails CLOSED on any error by pausing `id` so tools are refused with a clear reason.
    async fn restore_session_environments(
        &self,
        id: SessionId,
        parent: Option<SessionId>,
        reg: Option<&ActorRef<ToolRegistry>>,
    ) {
        let overlay = tools::spawn_wrap::env_overlay();
        restore_session_environments_with(self.store_for(id), id, parent, reg, overlay.as_deref())
            .await;
    }
}

impl Agents {
    /// Resolved per-kind context mode defaults (`agent.memory_default.*` over
    /// legacy `agent.endless.default_*`).
    fn memory_defaults(&self) -> MemoryDefaults {
        self.cfg.memory_default.resolve(&self.cfg.endless)
    }

    /// Degrade a default `Log` mode to `Epochs` for private sessions or when
    /// `agent.log.index` is off.
    fn degrade_default_memory(&self, mode: MemoryMode, retention: Retention) -> MemoryMode {
        if mode == MemoryMode::Log && (retention != Retention::Durable || !self.cfg.log.index) {
            MemoryMode::Epochs
        } else {
            mode
        }
    }

    /// Resolve a chat session's memory mode: an explicit pick stands (callers
    /// validate it against retention and index state); an absent pick uses
    /// `memory_defaults().chat` and degrades `Log` → `Epochs` for private
    /// sessions or when `agent.log.index` is off.
    fn resolve_chat_memory(
        &self,
        explicit: Option<MemoryMode>,
        retention: Retention,
    ) -> MemoryMode {
        match explicit {
            Some(mode) => mode,
            None => self.degrade_default_memory(self.memory_defaults().chat, retention),
        }
    }

    /// Resolve a native subagent's memory mode from `memory_defaults().subagent`
    /// (defaulting to `Epochs` when unset), degrading `Log` → `Epochs` for
    /// private sessions or when `agent.log.index` is off. Subagents never
    /// inherit their parent's mode.
    fn resolve_subagent_memory(&self, retention: Retention) -> MemoryMode {
        let mode = self
            .memory_defaults()
            .subagent
            .unwrap_or(MemoryMode::Epochs);
        self.degrade_default_memory(mode, retention)
    }

    /// Apply a non-epochs memory mode to a newly created durable session.
    async fn apply_durable_memory(&self, id: SessionId, memory: MemoryMode) -> Result<(), String> {
        if memory == MemoryMode::Endless {
            self.endless
                .set_mode(id, memory, 0, UnitFilter::All)
                .await
                .map_err(|e| format!("fractal context: {e:#}"))?;
            tracing::info!(session = %id, "endless: created in endless mode");
        } else if memory == MemoryMode::Log {
            self.store
                .set_session_memory(id, MemoryMode::Log)
                .await
                .map_err(|e| format!("log mode: {e:#}"))?;
            tracing::info!(session = %id, "log: created in log mode");
        }
        Ok(())
    }
    /// A durable root: created, `cwd` recorded, scope declared (50 §2.1).
    /// `model`/`effort` are the root's own (`CreateSessionOptions`); `None` = the default.
    pub(crate) async fn new_root(
        &mut self,
        cwd: Option<&Path>,
        scope: PeerScope,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<SessionId, String> {
        let (id, _) = self
            .session(None, None, None, (model, effort))
            .await
            .map_err(|e| format!("{e:#}"))?;
        if let Some(cwd) = cwd {
            self.store
                .set_cwd(id, cwd)
                .await
                .map_err(|e| format!("{e:#}"))?;
            // 183 §12.5: a chat started in a folder works there, as a take
            // seats it there (§5.5); a path missing here keeps the default.
            if cwd.is_dir() {
                tools::seat::set_cwd(id, Some(cwd.to_path_buf()));
            }
        }
        if scope != PeerScope::Isolated {
            self.store
                .set_root_scope(id, scope, None)
                .await
                .map_err(comm_err)?;
            self.communication
                .0
                .write()
                .set_scope(id, scope, None)
                .map_err(|e| e.to_string())?;
            self.communication_changed(Some(id)).await;
        }
        Ok(id)
    }

    /// The durable half of [`CreateSession`]: a root with its own model and
    /// effort, its project label, and — for a remote parent's `tools` (67 §8)
    /// — a ceiling installed exactly as [`SpawnChild`] installs a subagent's.
    /// This root tops its own chain, so `cap_for` is simply `cap` for it and
    /// its descendants.
    async fn create_durable(
        &mut self,
        cwd: Option<&Path>,
        project: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        cap: Option<Risk>,
        remote: Option<RemoteParent>,
    ) -> Result<SessionId, String> {
        let id = self.new_root(cwd, PeerScope::Owner, model, effort).await?;
        if project.is_some() {
            self.store
                .set_project(id, project)
                .await
                .map_err(|e| e.to_string())?;
            self.search.invalidate();
        }
        if let Some(cap) = cap {
            self.install_cap(id, cap).await;
        }
        if let Some(remote) = remote {
            self.store
                .set_remote_parent(id, &remote.session, remote.engine.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            self.remote_parent.insert(id, remote);
        }
        Ok(id)
    }

    /// Remember `cap` for the board row and put it on the registry before the
    /// session's first `ListTools`; `cap_for` takes the minimum down the tree,
    /// so a capped session cannot spawn a looser one.
    pub(crate) async fn install_cap(&mut self, id: SessionId, cap: Risk) {
        self.caps.insert(id, cap);
        if let Ok(Some(reg)) = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR) {
            let _ = reg
                .tell(SetCap {
                    session: id,
                    cap: Some(cap),
                })
                .await;
        }
    }

    /// A title set by the harness (a contact's inbox, 183 §7.6) stands: the session's first
    /// turn does not seed one from its input, as after a rename.
    pub(crate) async fn mark_titled(&self, id: SessionId) {
        if let Some(Live {
            actor: LiveActor::Native(a),
            ..
        }) = self.sessions.get(&id)
        {
            let _ = a.tell(crate::loop_::Titled).await;
        }
    }
}

impl Agents {
    /// Release orphaned pending tickets (and stale busy state) for a stopped
    /// or unloaded actor before running [`Self::recheck_suppressed_for`].
    pub(super) async fn release_stopped_actor_ledger(
        &mut self,
        session: SessionId,
        clear_delivering: bool,
    ) {
        let orphaned = self.ledger.actor_stopped(session, clear_delivering);
        for ticket in orphaned {
            if let Some(d) = self.child_delivery.get_mut(&session) {
                d.clear_new_task_ticket(ticket.id);
            }
            self.network_input_dropped(ticket).await;
        }
    }

    /// Unload `session`'s own actor without reaping its children (used internally
    /// when [`Self::reap_idle_children`] or [`Self::stop_session_subtree`] tears down
    /// an idle subtree).
    pub(super) async fn unload_session_only(&mut self, session: SessionId) -> bool {
        self.drop_queued(session).await;
        let Some(live) = self.sessions.remove(&session) else {
            return false;
        };
        let parent = live.parent.as_ref().map(|(p, _)| *p);
        live.actor.stop().await;
        let was_running = self.running.remove(&session);
        self.running_turn_seq.remove(&session);
        // 178 F5: its turn is gone with the actor; a kept entry would leave
        // the next turn (here or after a move back) without a timer.
        if let Some(timer) = self.child_turns.remove(&session).and_then(|ct| ct.timer) {
            timer.abort();
        }
        crate::durability::run_clock::stop_session(session);
        self.endless.detach(session);
        self.release_stopped_actor_ledger(session, true).await;
        self.recheck_suppressed_for(session).await;
        if let Some(p) = parent {
            self.recheck_suppressed_for(p).await;
        }
        if was_running {
            self.emit_activity_changed(session).await;
        }
        tracing::info!(%session, was_running, "unloaded session");
        true
    }

    /// As `DeleteSession` stops an actor (68 §4.2): cancel the turn, stop
    /// gracefully (139 D19: the cancel is processed, never dropped), forget
    /// the live entry; rows and peer state stay. Also reaps any idle children
    /// (and their idle descendants) while leaving busy children alone.
    pub(super) async fn unload_session(&mut self, session: SessionId) -> bool {
        let removed = self.unload_session_only(session).await;
        self.reap_idle_children(session).await;
        removed
    }
}

impl Agents {
    /// The stored row for `session`; `Err("unknown session")` — nothing is
    /// created and no harness is launched (48 §0.7).
    async fn stored(&self, session: SessionId) -> Result<SessionSummary, String> {
        self.store_for(session)
            .session(session)
            .await
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "unknown session".to_owned())
    }
}

impl Agents {
    /// [`RenameSession`]; `by_user` (a human's rename, [`UserRenameSession`]) also marks
    /// the session `user_titled` (212 §11), stored and live.
    async fn rename(
        &mut self,
        session: SessionId,
        title: &str,
        by_user: bool,
    ) -> Result<(), String> {
        let title: String = title.trim().chars().take(200).collect();
        if title.is_empty() {
            return Err("empty title".into());
        }
        let store = self.store_for(session);
        store
            .set_title(session, &title)
            .await
            .map_err(|e| e.to_string())?;
        // 212 §11: the title model never overwrites a user's name, nor does `set_status`.
        if by_user {
            store
                .set_user_titled(session)
                .await
                .map_err(|e| e.to_string())?;
        }
        // A rename changes the title only; the event repeats the stored tags.
        let tags = store
            .session(session)
            .await
            .ok()
            .flatten()
            .map(|s| s.tags)
            .unwrap_or_default();
        // Before the reply: the caller's next search must not be served the
        // old title. The `TitleChanged` bump below arrives through the
        // mailbox after we have answered (and is still needed for titles the
        // loop generates); a second bump only costs a rebuild.
        self.search.invalidate();
        // A fresh session's first turn would otherwise overwrite this with the
        // input placeholder (`Session::start_turn`).
        if let Some(Live {
            actor: LiveActor::Native(a),
            ..
        }) = self.sessions.get(&session)
        {
            let _ = a.tell(crate::loop_::Titled).await;
            if by_user {
                let _ = a.tell(crate::loop_::UserTitled).await;
            }
        }
        self.rt
            .publish(AgentEvent::TitleChanged {
                session,
                title,
                tags,
            })
            .await;
        Ok(())
    }
}

impl Agents {
    /// [`ArchiveSession`]'s body, shared with the auto-archive sweep and bulk
    /// subagent archiving.
    async fn archive_session(&mut self, session: SessionId, archived: bool) -> Result<(), String> {
        self.store_for(session)
            .set_archived(session, archived)
            .await
            .map_err(|e| e.to_string())?;
        // An archived child's queued spawn turn never starts (01 §2.6),
        // any idle children of an ended/archived session are reaped, and an
        // idle archived child's actor is unloaded so it leaves live boards.
        if archived {
            self.drop_queued(session).await;
            self.reap_idle_children(session).await;
            if self
                .sessions
                .get(&session)
                .is_some_and(|l| l.parent.is_some() && l.kind != SessionKind::Stream)
                && !self.running.contains(&session)
                && !self.child_turns.contains_key(&session)
                && !self.approvals.contains_key(&session)
                && self.ledger.is_idle(session)
            {
                self.unload_session_only(session).await;
            }
        }
        // Session hits carry the flag (49 §7): the next search rebuilds.
        self.search.invalidate();
        Ok(())
    }

    /// Unarchive an archived child session when a message arrives for it, without
    /// pulling in `drop_queued` (avoiding async recursion from `enqueue_peer`).
    pub(crate) async fn unarchive_child_on_message(
        &mut self,
        session: SessionId,
        project: Option<String>,
    ) {
        if let Err(e) = self.store_for(session).set_archived(session, false).await {
            tracing::warn!(%session, "unarchive child on message: {e:#}");
            return;
        }
        self.search.invalidate();
        self.rt
            .publish(AgentEvent::SessionMetadataChanged { session, project })
            .await;
    }

    /// 245: the session `RestartWithProfiles` last replaced `session` with (restarts chain:
    /// each makes a fresh id, so the walk ends; the bound only guards a damaged table), else
    /// `None`. Addressing follows it so a replaced session is never woken again.
    pub(crate) async fn successor_of(&self, session: SessionId) -> Option<SessionId> {
        let (mut at, mut found) = (session, None);
        for _ in 0..64 {
            match self.store_for(at).session_successor(at).await {
                Ok(Some(next)) => (at, found) = (next, Some(next)),
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!(%session, "session successor: {e:#}");
                    break;
                }
            }
        }
        found
    }
}

impl Agents {
    /// Effective frozen loadout of `session` (live registry first, else persisted SQLite,
    /// else `SessionLoadout::everything` when no row exists).
    ///
    /// A corrupt persisted `loadout_json` row fails CLOSED to [`tools::SessionLoadout::fail_closed`]
    /// (base floor) and records an owner-visible session error, never silently falling open to
    /// `Everything`.
    pub(crate) async fn effective_loadout_of(&self, session: SessionId) -> tools::SessionLoadout {
        if let Ok(Some(reg)) = Self::registry()
            && let Ok(Some(l)) = reg.ask(tools::GetLoadout(session)).await
        {
            return l;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        match self.store_for(session).session_loadout(session).await {
            Ok(Some(l)) => l,
            Ok(None) => tools::SessionLoadout::everything(now_ms),
            Err(e) => {
                tracing::error!(
                    %session,
                    "session loadout corrupt, failing closed to base floor: {e:#}"
                );
                let closed = tools::SessionLoadout::fail_closed(&[], now_ms);
                if let Ok(Some(reg)) = Self::registry() {
                    let _ = reg
                        .ask(tools::SetLoadout {
                            session,
                            loadout: Some(closed.clone()),
                        })
                        .await;
                }
                self.error(
                    session,
                    format!(
                        "session {session} profile loadout is corrupt ({e:#}); failed closed to base tools only"
                    ),
                )
                .await;
                closed
            }
        }
    }

    /// The owner overrides in force for subagents of `parent` (any one lets them exceed it):
    /// the harness-wide switch, `parent`'s own switch, and the roster agent `parent` works
    /// for. An unreadable session switch counts as off.
    pub(crate) async fn subagent_exceed_state(
        &self,
        parent: Option<SessionId>,
    ) -> crate::SubagentExceedState {
        let harness = self.cfg.subagents.exceed_parent;
        let Some(parent) = parent else {
            return crate::SubagentExceedState {
                harness,
                ..Default::default()
            };
        };
        let session = self
            .store_for(parent)
            .session_subagents_exceed(parent)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(%parent, "subagent exceed switch unreadable, treated as off: {e:#}");
                false
            });
        let gate = self.limit_gate.read().clone();
        let agent = match gate {
            Some(gate) => gate.subagents_may_exceed(&self.lineage_of(parent).await),
            None => None,
        };
        crate::SubagentExceedState {
            harness,
            session,
            agent,
        }
    }

    /// Persist `loadout` to SQLite and install it on `ToolRegistry` for `session`.
    pub(crate) async fn install_frozen_loadout(
        &self,
        session: SessionId,
        loadout: tools::SessionLoadout,
    ) {
        if let Err(e) = self
            .store_for(session)
            .save_session_loadout(session, &loadout)
            .await
        {
            tracing::warn!(%session, "save_session_loadout: {e:#}");
        }
        if let Ok(Some(reg)) = Self::registry() {
            let _ = reg
                .ask(tools::SetLoadout {
                    session,
                    loadout: Some(loadout),
                })
                .await;
        }
    }
}

/// `Agents::session`'s `acp` argument: `(harness, cwd, cap, skills)` of a new
/// child on an external harness (06 §3.2, 75 §4).
type AcpSpawn = (String, Option<PathBuf>, Option<Risk>, Vec<String>);
