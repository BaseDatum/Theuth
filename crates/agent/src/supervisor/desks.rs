//! Desk model, effort, fallback and suggestions for a session's desk.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;


impl Message<PinSession> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: PinSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.store_for(m.session)
            .set_pinned(m.session, m.pinned)
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<MarkDesk> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: MarkDesk,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        // 148 R1 F5: a put-away desk is no desk; its model entry goes with it.
        if m.agent.is_none() {
            self.desk_models.remove(&m.session);
            self.desk_efforts.remove(&m.session);
            self.desk_suggestions.remove(&m.session);
            self.desk_fallbacks.remove(&m.session);
            #[cfg(not(target_os = "ios"))]
            self.acp_fallbacks.remove(&m.session);
            self.sync_child_defaults();
        }
        if let Some(name) = &m.agent {
            #[derive(serde::Deserialize, Default)]
            struct Memory {
                #[serde(default)]
                isolated_memory: bool,
            }
            let isolated = if name == "theuth" {
                false
            } else {
                let text = std::fs::read_to_string(
                    self.rt.data_dir.join("agents").join(format!("{name}.md")),
                )
                .map_err(|e| format!("isolated memory unavailable here: {e}"))?;
                pause::front_matter::<Memory>(&text)?
                    .0
                    .unwrap_or_default()
                    .isolated_memory
            };
            self.store_for(m.session)
                .set_memory_identity(m.session, name, isolated)
                .await
                .map_err(|e| format!("{e:#}"))?;
        }
        self.store_for(m.session)
            .set_desk(m.session, m.agent.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        // 238 fix 4: update the live session actor's stream label immediately so
        // stream 0 writes `"s0"` (not `None`) to `desk_ledger_items` before any restart.
        if let Some(LiveActor::Native(actor)) = self.live(m.session) {
            let label = m.agent.as_ref().map(|_| "s0".to_owned());
            let _ = actor.tell(crate::loop_::SetStreamLabel(label)).await;
        }
        Ok(())
    }
}

impl Message<SessionModel> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        m: SessionModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.store_for(m.0)
            .session(m.0)
            .await
            .ok()
            .flatten()
            .map(|row| row.model)
    }
}

impl Message<SessionEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        m: SessionEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.store_for(m.0)
            .session(m.0)
            .await
            .ok()
            .flatten()
            .and_then(|row| row.effort)
    }
}

impl Message<SetDeskModel> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: SetDeskModel, _: &mut Context<Self, Self::Reply>) {
        // 194: the desk's effective model decides whether it takes the effort.
        let model = m
            .model
            .clone()
            .unwrap_or_else(|| self.default_model.clone());
        self.desk_models.insert(m.session, m.model);
        if self.desk_fallbacks.contains_key(&m.session) {
            self.push_fallback(m.session).await;
        }
        let effort = self.desk_effort(m.session, &model, m.effort);
        let had = match &effort {
            Some(e) => self.desk_efforts.insert(m.session, e.clone()),
            None => self.desk_efforts.remove(&m.session),
        };
        self.sync_child_defaults();
        // A desk whose agent never configured an effort keeps its own (`/effort`);
        // a cleared one goes back to the default for new sessions.
        if effort.is_none() && had.is_none() {
            return;
        }
        self.put_desk_effort(m.session, &model, effort).await;
    }
}

impl Message<SetDeskEffort> for Agents {
    type Reply = ();

    /// 194 R1: unlike [`SetDeskModel`], always puts the row on the setting.
    async fn handle(&mut self, m: SetDeskEffort, _: &mut Context<Self, Self::Reply>) {
        let model = m.model.unwrap_or_else(|| self.default_model.clone());
        let effort = self.desk_effort(m.session, &model, m.effort);
        self.put_desk_effort(m.session, &model, effort).await;
    }
}

impl Message<SetDeskFallback> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: SetDeskFallback, ctx: &mut Context<Self, Self::Reply>) {
        self.self_ref.get_or_insert_with(|| ctx.actor_ref().clone());
        if m.fallback.is_empty() {
            self.desk_fallbacks.remove(&m.session);
            #[cfg(not(target_os = "ios"))]
            if let Some(st) = self.acp_fallbacks.get_mut(&m.session) {
                st.list.clear();
                st.next = 0;
            }
        } else {
            #[cfg(not(target_os = "ios"))]
            {
                let st = self.acp_fallbacks.entry(m.session).or_default();
                st.list = m.fallback.clone();
                st.next = 0;
            }
            self.desk_fallbacks.insert(m.session, m.fallback);
        }
        self.push_fallback(m.session).await;
    }
}

/// 01a25e20-27c3: per-session usage-limit fallback state for ACP desks and children.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug, Default)]
pub(crate) struct AcpFallbackState {
    pub(crate) list: Vec<crate::FallbackModel>,
    pub(crate) next: usize,
    pub(crate) explicit: bool,
}

/// Target of a cross-harness or ACP→native usage-limit fallback transition.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
pub(crate) enum AcpSwitchTarget {
    /// Restart the session on a local ACP harness (`harness`, `model`).
    Acp { harness: String, model: String },
    /// Switch the session to a native theuth model.
    Native(Box<Resolved>),
}

/// Decision returned by `Agents` to an [`crate::acp_child::AcpChild`] that hit a usage limit.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug, kameo::Reply)]
pub(crate) enum AcpFallbackDecision {
    /// No fallback entry available (empty, exhausted, or explicit model pick): park as usual.
    Park,
    /// Advance to another model on the same live harness via `set_config_option`.
    SameHarness {
        model: String,
        from_label: String,
        to_label: String,
        step: usize,
        total: usize,
    },
    /// Restart on a different harness or switch to a native theuth model.
    Switch {
        target: AcpSwitchTarget,
        from_label: String,
        to_label: String,
        step: usize,
        total: usize,
    },
}

/// `ask` (from a background task spawned by `AcpChild`) → [`AcpFallbackDecision`].
#[cfg(not(target_os = "ios"))]
pub(crate) struct AcpFallbackRequest {
    pub(crate) session: SessionId,
    pub(crate) current_harness: String,
    pub(crate) current_model: Option<String>,
}

/// `tell` (from `AcpChild` right before stopping itself) to complete a
/// cross-harness or ACP→native usage-limit fallback switch with the same
/// session context.
#[cfg(not(target_os = "ios"))]
pub(crate) struct CompleteAcpFallbackSwitch {
    pub(crate) session: SessionId,
    pub(crate) old_actor_id: kameo::actor::ActorId,
    pub(crate) turn: TurnId,
    pub(crate) target: AcpSwitchTarget,
    pub(crate) from_label: String,
    pub(crate) to_label: String,
    pub(crate) step: usize,
    pub(crate) total: usize,
    pub(crate) reason: crate::loop_::FallbackReason,
    pub(crate) error: String,
    pub(crate) original_input: Option<String>,
    pub(crate) queued_texts: Vec<String>,
}

#[cfg(not(target_os = "ios"))]
fn acp_model_label(harness: &str, model: Option<&str>) -> String {
    match model {
        Some(m) if !m.is_empty() => {
            if m.starts_with(&format!("{harness}/")) {
                m.to_owned()
            } else {
                format!("{harness}/{m}")
            }
        }
        _ => harness.to_owned(),
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<AcpFallbackRequest> for Agents {
    type Reply = AcpFallbackDecision;

    async fn handle(
        &mut self,
        m: AcpFallbackRequest,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.self_ref.get_or_insert_with(|| ctx.actor_ref().clone());
        // Ensure any desk fallback list is mirrored into `acp_fallbacks`.
        if !self.acp_fallbacks.contains_key(&m.session)
            && let Some(l) = self.desk_fallbacks.get(&m.session).cloned()
        {
            let explicit = self.store.model_explicit(m.session).await.unwrap_or(false);
            self.acp_fallbacks.insert(
                m.session,
                AcpFallbackState {
                    list: l,
                    next: 0,
                    explicit,
                },
            );
        }
        let Some(state) = self.acp_fallbacks.get(&m.session).cloned() else {
            return AcpFallbackDecision::Park;
        };
        if state.explicit || state.list.is_empty() {
            return AcpFallbackDecision::Park;
        }
        let entries = acp::load(&self.rt.data_dir).unwrap_or_default();
        let from_label = acp_model_label(&m.current_harness, m.current_model.as_deref());
        let total = state.list.len();
        let mut idx = state.next;
        while idx < total {
            let entry = state.list[idx].clone();
            idx += 1;
            match &entry.harness {
                Some(h) if h == &m.current_harness => {
                    if m.current_model.as_deref() == Some(entry.model.as_str()) {
                        continue;
                    }
                    if let Some(st) = self.acp_fallbacks.get_mut(&m.session) {
                        st.next = idx;
                    }
                    return AcpFallbackDecision::SameHarness {
                        to_label: acp_model_label(h, Some(&entry.model)),
                        model: entry.model,
                        from_label,
                        step: idx,
                        total,
                    };
                }
                Some(h) => {
                    if !entries.contains_key(h) {
                        tracing::warn!(
                            session = %m.session,
                            harness = %h,
                            model = %entry.model,
                            "fallback entry skipped: unknown local harness"
                        );
                        continue;
                    }
                    if let Some(st) = self.acp_fallbacks.get_mut(&m.session) {
                        st.next = idx;
                    }
                    return AcpFallbackDecision::Switch {
                        to_label: acp_model_label(h, Some(&entry.model)),
                        target: AcpSwitchTarget::Acp {
                            harness: h.clone(),
                            model: entry.model,
                        },
                        from_label,
                        step: idx,
                        total,
                    };
                }
                None => match self.resolve_keyed(&entry.model) {
                    Ok(resolved) => {
                        if let Some(st) = self.acp_fallbacks.get_mut(&m.session) {
                            st.next = idx;
                        }
                        let to_label = resolved.id.clone();
                        return AcpFallbackDecision::Switch {
                            target: AcpSwitchTarget::Native(Box::new(resolved)),
                            from_label,
                            to_label,
                            step: idx,
                            total,
                        };
                    }
                    Err(e) => {
                        tracing::warn!(
                            session = %m.session,
                            model = %entry.model,
                            "fallback entry skipped: {e}"
                        );
                    }
                },
            }
        }
        if let Some(st) = self.acp_fallbacks.get_mut(&m.session) {
            st.next = idx;
        }
        AcpFallbackDecision::Park
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<CompleteAcpFallbackSwitch> for Agents {
    type Reply = ();

    async fn handle(
        &mut self,
        m: CompleteAcpFallbackSwitch,
        ctx: &mut Context<Self, Self::Reply>,
    ) {
        self.self_ref.get_or_insert_with(|| ctx.actor_ref().clone());
        // Detach the stopping ACP actor cleanly without disturbing a replacement.
        if self
            .sessions
            .get(&m.session)
            .is_some_and(|l| l.actor.id() == m.old_actor_id)
            && let Some(live) = self.sessions.remove(&m.session)
        {
            live.actor.stop().await;
            self.running.remove(&m.session);
            self.running_turn_seq.remove(&m.session);
            if let Some(timer) = self
                .child_turns
                .remove(&m.session)
                .and_then(|ct| ct.timer)
            {
                timer.abort();
            }
            self.release_stopped_actor_ledger(m.session, true).await;
        }
        if let Err(e) = self.store.acp_turn_close(m.session, "fallback").await {
            tracing::warn!(session = %m.session, "model fallback: acp_turn_close: {e:#}");
        }
        let why = m.reason.label();
        tracing::info!(
            session = %m.session,
            from = %m.from_label,
            to = %m.to_label,
            step = m.step,
            of = m.total,
            "model fallback: {why} on {}; continuing on {}: {}",
            m.from_label,
            m.to_label,
            m.error
        );
        let notice = format!(
            "model fallback: {} hit a {why}; continuing on {} (fallback {} of {})",
            m.from_label, m.to_label, m.step, m.total
        );
        if let Err(e) = self.store.record_error(m.session, &notice).await {
            tracing::warn!(session = %m.session, "model fallback: record_error: {e:#}");
        }
        self.rt
            .publish(AgentEvent::ModelChanged {
                session: m.session,
                model: m.to_label.clone(),
            })
            .await;
        self.rt
            .publish(AgentEvent::Error {
                session: m.session,
                turn: Some(m.turn),
                message: notice,
            })
            .await;
        let allow_paused = self.rt.is_owner_driven(m.session);
        match m.target {
            AcpSwitchTarget::Acp { harness, model } => {
                if let Err(e) = self.store.switch_acp_harness(m.session, &harness).await {
                    tracing::error!(session = %m.session, "model fallback: switch_acp_harness: {e:#}");
                    self.error(m.session, format!("model fallback failed: {e:#}"))
                        .await;
                    return;
                }
                match self
                    .relaunch_acp_child_with_model(
                        m.session,
                        acp_resume::Continue::Prompt,
                        Some(&model),
                    )
                    .await
                {
                    Ok(LiveActor::Acp(a)) => {
                        for text in m.queued_texts {
                            let input = crate::loop_::UserInput {
                                id: None,
                                text,
                                files: Vec::new(),
                                ticket: None,
                                scope: None,
                                channel: None,
                                defer: false,
                                origin: None,
                            };
                            if allow_paused {
                                let _ = a.tell(crate::loop_::AllowedUserInput(input)).await;
                            } else {
                                let _ = a.tell(input).await;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::error!(session = %m.session, "model fallback: relaunch_acp_child: {e}");
                        self.error(m.session, format!("model fallback failed: {e}"))
                            .await;
                    }
                }
            }
            AcpSwitchTarget::Native(resolved) => {
                if let Err(e) = self
                    .store
                    .switch_acp_to_native(m.session, &resolved.id)
                    .await
                {
                    tracing::error!(session = %m.session, "model fallback: switch_acp_to_native: {e:#}");
                    self.error(m.session, format!("model fallback failed: {e:#}"))
                        .await;
                    return;
                }
                match self.session(Some(m.session), None, None, (None, None)).await {
                    Ok((_, LiveActor::Native(actor))) => {
                        // Seed the native actor with only the remaining fallback entries
                        // so any subsequent usage limit continues down the list without
                        // re-trying already spent entries.
                        let remaining = self
                            .acp_fallbacks
                            .get(&m.session)
                            .map(|st| {
                                let tail = st.list.get(st.next..).unwrap_or(&[]);
                                self.resolve_fallback(m.session, tail)
                            })
                            .unwrap_or_default();
                        let _ = actor
                            .tell(crate::loop_::SetFallback {
                                list: remaining,
                                primary: Some(resolved.id.clone()),
                            })
                            .await;
                        let text = m.original_input.unwrap_or_else(|| {
                            crate::acp_child::USAGE_LIMIT_CONTINUE.to_owned()
                        });
                        let _ = actor
                            .tell(crate::loop_::ContinueFallback { text, allow_paused })
                            .await;
                        for q in m.queued_texts {
                            let input = crate::loop_::UserInput {
                                id: None,
                                text: q,
                                files: Vec::new(),
                                ticket: None,
                                scope: None,
                                channel: None,
                                defer: false,
                                origin: None,
                            };
                            if allow_paused {
                                let _ = actor.tell(crate::loop_::AllowedUserInput(input)).await;
                            } else {
                                let _ = actor.tell(input).await;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::error!(session = %m.session, "model fallback: spawn native session: {e:#}");
                        self.error(m.session, format!("model fallback failed: {e:#}"))
                            .await;
                    }
                }
            }
        }
    }
}

impl Message<SetDeskSuggestions> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: SetDeskSuggestions, _: &mut Context<Self, Self::Reply>) {
        self.desk_suggestions.insert(m.session, m.enabled);
        if let Some(LiveActor::Native(actor)) = self.live(m.session) {
            let _ = actor
                .tell(crate::loop_::SetDeskSuggestions(m.enabled))
                .await;
        }
    }
}

impl Message<DeskSession> for Agents {
    type Reply = Option<SessionId>;

    async fn handle(
        &mut self,
        m: DeskSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<SessionId> {
        self.store.desk_session(&m.0).await.unwrap_or_else(|e| {
            tracing::error!(agent = %m.0, "desk session lookup: {e:#}");
            None
        })
    }
}
