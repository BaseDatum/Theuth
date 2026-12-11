impl Agents {
    /// Subagents inherit the parent's approval switch, hidden tools and
    /// always-ask entries. 183 §4.5 (D4): the row's approvals pin, hidden
    /// tools, always-ask entries (219 §3.2) and agent-messaging opt-out are
    /// applied here, so a restart, resume or take keeps them before the first
    /// tool call.
    async fn inherit_approvals(&mut self, id: SessionId, parent: Option<SessionId>) {
        let reg = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR)
            .ok()
            .flatten();
        if let Some(parent) = parent
            && let Some(reg) = &reg
        {
            let _ = reg
                .tell(SetParent {
                    session: id,
                    parent,
                })
                .await;
        }
        let store = self.store_for(id).clone();
        let (pin, _) = match store.session_settings(id).await {
            Ok(Some(s)) => s,
            Ok(None) => return,
            Err(e) => {
                tracing::error!(session = %id, "session settings: {e:#}");
                return;
            }
        };
        // `None` too: a pin this registry held from before a move away is stale.
        if let Some(reg) = &reg {
            let _ = reg.ask(RestoreApprovals { session: id, pin }).await;
            // Empty too, for the same reason; a list that does not parse
            // leaves the registry as it is.
            match store.session_hidden(id).await {
                Ok(tools) => {
                    let _ = reg.ask(RestoreHidden { session: id, tools }).await;
                }
                Err(e) => tracing::error!(session = %id, "hidden tools: {e:#}"),
            }
            // 245: restore the session's frozen profile loadout (never re-resolving from disk).
            // Uses `store_for(id)` so private `:memory:` sessions also restore their loadout.
            // Corrupt `loadout_json` fails CLOSED to base floor + owner-visible session error,
            // never silently open to Everything.
            match store.session_loadout(id).await {
                Ok(loadout) => {
                    let _ = reg
                        .ask(tools::SetLoadout {
                            session: id,
                            loadout,
                        })
                        .await;
                }
                Err(e) => {
                    tracing::error!(
                        session = %id,
                        "session loadout corrupt, failing closed to base floor: {e:#}"
                    );
                    let closed = tools::SessionLoadout::fail_closed(
                        &[],
                        chrono::Utc::now().timestamp_millis(),
                    );
                    let _ = reg
                        .ask(tools::SetLoadout {
                            session: id,
                            loadout: Some(closed),
                        })
                        .await;
                    self.error(
                        id,
                        format!(
                            "session profile loadout is corrupt ({e:#}); failed closed to base tools only"
                        ),
                    )
                    .await;
                }
            }
            // 219 §3.2: as the hides, but a list that cannot be read fails
            // closed (`AlwaysAskUnreadable`), never silently open.
            self.restore_always_ask(reg, id).await;
            // An ancestor not spawned here yet (a subagent resumed before its
            // parent) has neither its entries nor its own parent link in the
            // registry: restore both from the stored chain so the child
            // inherits them from its first call. A spawned one did this itself.
            match store.ancestors(id).await {
                Ok(chain) => {
                    for (i, &a) in chain.iter().enumerate() {
                        if self.sessions.contains_key(&a) {
                            continue;
                        }
                        if let Some(&parent) = chain.get(i + 1) {
                            let _ = reg
                                .ask(tools::registry::LinkAncestor { session: a, parent })
                                .await;
                        }
                        self.restore_always_ask(reg, a).await;
                        match store.session_loadout(a).await {
                            Ok(Some(loadout)) => {
                                let _ = reg
                                    .ask(tools::SetLoadout {
                                        session: a,
                                        loadout: Some(loadout),
                                    })
                                    .await;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                tracing::error!(
                                    session = %a,
                                    "ancestor session loadout corrupt, failing closed to base floor: {e:#}"
                                );
                                let closed = tools::SessionLoadout::fail_closed(
                                    &[],
                                    chrono::Utc::now().timestamp_millis(),
                                );
                                let _ = reg
                                    .ask(tools::SetLoadout {
                                        session: a,
                                        loadout: Some(closed),
                                    })
                                    .await;
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::error!(session = %id, "always-ask: parent chain unreadable, every mutating call asks: {e:#}");
                    let _ = reg
                        .ask(tools::registry::AlwaysAskUnreadable { session: id })
                        .await;
                }
            }
        }
        // 183 R1 (S1): the opt-out both ways, as every reader applies it.
        self.mirror(id).await;
        // 183 R2: a restart keeps a chat's chosen folder (tools and the
        // prompt's "Working directory"), as its create and a take seat it;
        // a seat set already (a schedule's `cwd:`, a worktree) wins.
        let session_row = self.store_for(id).session(id).await.ok().flatten();
        if tools::seat::seat_of(id).cwd.is_none()
            && let Some(cwd) = session_row
                .as_ref()
                .and_then(|r| r.cwd.as_ref())
                .map(PathBuf::from)
                .filter(|c| c.is_dir())
        {
            tools::seat::set_cwd(id, Some(cwd));
        }
        // Desk parallel streams (`kind == Stream` / `stream_of.is_some()`) are independent
        // agent sessions rather than subagents, so they keep their own `sessions.environments`
        // instead of being clamped to stream 0's mid-session toggles.
        let env_parent = if session_row
            .as_ref()
            .is_some_and(|r| r.kind == SessionKind::Stream || r.stream_of.is_some())
        {
            None
        } else {
            parent
        };
        // 232 §5 / §15 / §21.1: subagent environment inheritance and session overlay restore.
        self.restore_session_environments(id, env_parent, reg.as_ref())
            .await;
    }

}

impl Agents {
    /// 219 §3.2: load `id`'s stored always-ask entries into the registry. A
    /// row that cannot be read or parsed is logged at error level and marks
    /// the session (and its subagents) "every `Mutating`-or-above call asks"
    /// until a later restore reads it: unknown entries fail closed.
    async fn restore_always_ask(&self, reg: &ActorRef<ToolRegistry>, id: SessionId) {
        match self.store_for(id).session_always_ask(id).await {
            Ok(names) => {
                let _ = reg.ask(RestoreAlwaysAsk { session: id, names }).await;
            }
            Err(e) => {
                tracing::error!(session = %id, "always-ask tools unreadable, every mutating call asks: {e:#}");
                let _ = reg
                    .ask(tools::registry::AlwaysAskUnreadable { session: id })
                    .await;
            }
        }
    }

}

