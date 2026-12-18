//! Role models (title, polish, escalate, approval, harvester, vision) and side calls.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;

impl Message<SetTitleModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: SetTitleModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        let resolved = match &m.model {
            Some(id) => Some(self.catalog.resolve(id, &*self.configured)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        // 194: every write first (the model, then a dropped effort), then publish.
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "agent", "title_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), TITLE_EFFORT)?;
        *self.title_model.write().unwrap_or_else(|p| p.into_inner()) = resolved;
        // 137F E1: the compactor chain's second link, live.
        self.endless
            .set_title_model(info.as_ref().map(|i| i.id.clone()));
        if cleared {
            self.clear_role_effort(TITLE_EFFORT);
        }
        Ok(info)
    }
}

impl Message<GetTitleModel> for Agents {
    type Reply = Option<ModelInfo>;

    async fn handle(
        &mut self,
        _: GetTitleModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ModelInfo> {
        self.title_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(ModelInfo::from)
    }
}

/// 194: `agent.title_effort`'s config key and live slot.
const TITLE_EFFORT: RoleEffortKey = ("agent", "title_effort", |r| &mut r.title);
/// 194: `voice.polish_effort`.
const POLISH_EFFORT: RoleEffortKey = ("voice", "polish_effort", |r| &mut r.polish);
/// `agent.knowledge_harvester_effort`.
const KNOWLEDGE_HARVESTER_EFFORT: RoleEffortKey = ("agent", "knowledge_harvester_effort", |r| {
    &mut r.knowledge_harvester
});

impl Message<crate::SetTitleEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetTitleEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        let model = resolved_effort_model(&self.title_model);
        self.set_role_effort(model, TITLE_EFFORT, m.effort)
    }
}

impl Message<crate::GetTitleEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetTitleEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(TITLE_EFFORT)
    }
}

impl Message<SetPolishModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: SetPolishModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        let resolved = match &m.model {
            Some(id) => Some(self.catalog.resolve(id, &*self.configured)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        // 194: every write first (the model, then a dropped effort), then publish.
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "voice", "polish_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), POLISH_EFFORT)?;
        *self.polish_model.write().unwrap_or_else(|p| p.into_inner()) = resolved;
        if cleared {
            self.clear_role_effort(POLISH_EFFORT);
        }
        Ok(info)
    }
}

impl Message<GetPolishModel> for Agents {
    type Reply = Option<ModelInfo>;

    async fn handle(
        &mut self,
        _: GetPolishModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ModelInfo> {
        self.polish_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(ModelInfo::from)
    }
}

impl Message<crate::SetPolishEnabled> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: crate::SetPolishEnabled,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let path = self.rt.data_dir.join("config.yaml");
        let value = if m.enabled { "true" } else { "false" };
        runtime::write_config_value(&path, "voice", "polish_enabled", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        self.polish_enabled = m.enabled;
        Ok(())
    }
}

impl Message<crate::GetPolishEnabled> for Agents {
    type Reply = bool;

    async fn handle(&mut self, _: crate::GetPolishEnabled, _: &mut Context<Self, bool>) -> bool {
        self.polish_enabled
    }
}

impl Message<crate::SetPolishEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetPolishEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        // Its effective model: polish → title (the session's own when neither).
        let model = resolved_effort_model(&self.polish_model)
            .or_else(|| resolved_effort_model(&self.title_model));
        self.set_role_effort(model, POLISH_EFFORT, m.effort)
    }
}

impl Message<crate::GetPolishEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetPolishEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(POLISH_EFFORT)
    }
}

/// 153 §9: one `CallKind::Polish` side call on `ModelRole::Polish`, charged to
/// `session` (theuth's desk when `None`), run detached; the reply fails closed
/// to `refused` so the caller keeps the shaped text.
#[cfg(not(target_os = "ios"))]
impl Message<Polish> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<PolishReply, String>>;

    async fn handle(&mut self, m: Polish, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        // 204: the global switch is off → never a model call; the caller keeps its text.
        if !self.polish_enabled {
            if let Some(tx) = tx {
                tx.send(Ok(refused("polish off")));
            }
            return reply;
        }
        // §9.1: the agent reads raw text fine; never a model call.
        let target = if m.destination == voice::Destination::AgentPrompt {
            Err("agent prompt".to_owned())
        } else {
            self.polish_target(m.session).await
        };
        let cfg = self.voice_config();
        let system = polish::polish_system(&cfg, &m.destination);
        let user = polish::polish_user(&m.text, &m.destination);
        tokio::spawn(async move {
            let out = match target {
                Ok((session, actor)) => {
                    let call = SideCall {
                        session,
                        role: ModelRole::Polish,
                        system,
                        user,
                        budget: polish::POLISH_BUDGET,
                        kind: CallKind::Polish,
                    };
                    polish_call(actor, call, |t| polish::check_polish(&m.text, t)).await
                }
                Err(why) => refused(why),
            };
            if let Some(tx) = tx {
                tx.send(Ok(out));
            }
        });
        reply
    }
}

/// 153 §13.6: the spoken instruction is the user message, the selection goes
/// into the system prompt through `voice.rewrite_template`; charged to theuth's desk.
#[cfg(not(target_os = "ios"))]
impl Message<Rewrite> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<PolishReply, String>>;

    async fn handle(&mut self, m: Rewrite, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let target = self.polish_target(None).await;
        let cfg = self.voice_config();
        let system = polish::rewrite_system(&cfg, &m.selection, &m.app, m.thread.as_deref());
        tokio::spawn(async move {
            let out = match target {
                Ok((session, actor)) => {
                    let call = SideCall {
                        session,
                        role: ModelRole::Polish,
                        system,
                        user: m.instruction,
                        budget: polish::POLISH_BUDGET,
                        kind: CallKind::Polish,
                    };
                    polish_call(actor, call, |t| polish::check_rewrite(&m.selection, t)).await
                }
                Err(why) => refused(why),
            };
            if let Some(tx) = tx {
                tx.send(Ok(out));
            }
        });
        reply
    }
}

/// Ask `actor` the call and shape the answer: `timed out` → `refused: timeout`
/// (§9.5), a provider error → `refused: <error>`, a reply that fails `check` →
/// `refused: <why>`; `ms` and `model` are set whenever the model answered.
#[cfg(not(target_os = "ios"))]
async fn polish_call(
    actor: ActorRef<Session>,
    call: SideCall,
    check: impl FnOnce(&str) -> Result<String, &'static str>,
) -> PolishReply {
    let out = match actor.ask(call).await {
        Ok(r) => r,
        Err(SendError::HandlerError(e)) if e == "timed out" => return refused("timeout"),
        Err(SendError::HandlerError(e)) => return refused(e),
        Err(e) => return refused(e.to_string()),
    };
    let ms = u32::try_from(out.latency.as_millis()).unwrap_or(u32::MAX);
    let model = Some(out.model);
    match check(&out.text) {
        Ok(text) => PolishReply {
            text: Some(text),
            model,
            ms,
            refused: None,
        },
        Err(why) => PolishReply {
            text: None,
            model,
            ms,
            refused: Some(why.to_owned()),
        },
    }
}

impl Message<SetEscalateModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: SetEscalateModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        self.set_escalate_model(m.model.as_deref())
    }
}

impl Message<GetEscalateModel> for Agents {
    type Reply = EscalateModel;

    async fn handle(
        &mut self,
        _: GetEscalateModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> EscalateModel {
        self.escalate_model()
    }
}

impl Message<crate::SetEscalateEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetEscalateEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        // Its effective model: escalate → title (the session's own when neither).
        let model = resolved_effort_model(&self.escalate_model)
            .or_else(|| resolved_effort_model(&self.title_model));
        self.set_role_effort(model, ESCALATE_EFFORT, m.effort)
    }
}

impl Message<crate::GetEscalateEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetEscalateEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(ESCALATE_EFFORT)
    }
}

impl Message<crate::SetApprovalModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: crate::SetApprovalModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        self.set_approval_model(m.model.as_deref())
    }
}

impl Message<crate::GetApprovalModel> for Agents {
    type Reply = crate::ApprovalModel;

    async fn handle(
        &mut self,
        _: crate::GetApprovalModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> crate::ApprovalModel {
        self.approval_model()
    }
}

impl Message<crate::SetApprovalEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetApprovalEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        // Its effective model: approval → title (the session's own when neither).
        let model = resolved_effort_model(&self.approval_model)
            .or_else(|| resolved_effort_model(&self.title_model));
        self.set_role_effort(model, APPROVAL_EFFORT, m.effort)
    }
}

impl Message<crate::GetApprovalEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetApprovalEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(APPROVAL_EFFORT)
    }
}

impl Message<crate::SetKnowledgeHarvesterModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: crate::SetKnowledgeHarvesterModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        let resolved = match &m.model {
            Some(id) => Some(self.catalog.resolve(id, &*self.configured)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        // 194: every write first (the model, then a dropped effort), then publish.
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "agent", "knowledge_harvester_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), KNOWLEDGE_HARVESTER_EFFORT)?;
        *self
            .knowledge_harvester_model
            .write()
            .unwrap_or_else(|p| p.into_inner()) = resolved;
        if cleared {
            self.clear_role_effort(KNOWLEDGE_HARVESTER_EFFORT);
        }
        Ok(info)
    }
}

impl Message<crate::GetKnowledgeHarvesterModel> for Agents {
    type Reply = Option<ModelInfo>;

    async fn handle(
        &mut self,
        _: crate::GetKnowledgeHarvesterModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ModelInfo> {
        self.knowledge_harvester_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(ModelInfo::from)
    }
}

impl Message<crate::SetKnowledgeHarvesterEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetKnowledgeHarvesterEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        let model = resolved_effort_model(&self.knowledge_harvester_model);
        self.set_role_effort(model, KNOWLEDGE_HARVESTER_EFFORT, m.effort)
    }
}

impl Message<crate::GetKnowledgeHarvesterEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetKnowledgeHarvesterEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(KNOWLEDGE_HARVESTER_EFFORT)
    }
}

impl Message<crate::SetSessionKnowledgeHarvester> for Agents {
    type Reply = Result<crate::SessionKnowledgeHarvester, String>;

    async fn handle(
        &mut self,
        m: crate::SetSessionKnowledgeHarvester,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        let pick = self.validated_knowledge_harvester(m.model, m.effort)?;
        self.store_for(m.session)
            .set_session_knowledge_harvester(m.session, &pick)
            .await
            .map_err(|e| format!("{e:#}"))?;
        self.rt
            .publish(AgentEvent::KnowledgeHarvesterChanged {
                session: m.session,
                harvester: pick.clone(),
            })
            .await;
        Ok(pick)
    }
}

impl Message<crate::SessionKnowledgeHarvesterOf> for Agents {
    type Reply = Result<crate::SessionKnowledgeHarvester, String>;

    async fn handle(
        &mut self,
        m: crate::SessionKnowledgeHarvesterOf,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.stored(m.session).await?;
        self.store_for(m.session)
            .session_knowledge_harvester(m.session)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

/// 57 §2 `SideCall` from another plugin: forwarded to the session's actor,
/// which resolves the role and runs the call detached; the supervisor never
/// waits on the provider. An external (ACP) session has no model of ours.
impl Message<SideCall> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<SideReply, String>>;

    async fn handle(&mut self, m: SideCall, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let allowed_while_paused = self.rt.is_owner_driven(m.session)
            && crate::loop_::side_call_allowed_while_paused(m.kind);
        if self.rt.is_paused_all() && !allowed_while_paused {
            if let Some(tx) = tx {
                tx.send(Err(runtime::PAUSED_ERROR.to_owned()));
            }
            return reply;
        }
        let actor = self.side_target(m.session);
        tokio::spawn(async move {
            let out = match actor {
                Ok(a) => a.ask(m).await.map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            if let Some(tx) = tx {
                tx.send(out);
            }
        });
        reply
    }
}

/// Today's local-day `YYYY-MM-DD` label and RFC 3339 UTC timestamp of local midnight (249 §6.2).
pub fn local_day_bounds() -> (String, String) {
    use chrono::{Local, TimeZone as _, Utc};
    let now_local = Local::now();
    let day = now_local.format("%Y-%m-%d").to_string();
    let midnight_naive = now_local
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("00:00:00 is always valid");
    let start_utc = Local
        .from_local_datetime(&midnight_naive)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| {
            let today_utc = Utc::now()
                .date_naive()
                .and_hms_opt(0, 0, 0)
                .expect("00:00:00");
            Utc.from_utc_datetime(&today_utc)
        });
    (day, start_utc.to_rfc3339())
}

/// Today's `invoke` spend and host-enforced caps for a Deck session (design doc 249 §6.2).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DeckInvokeSpend {
    /// Local calendar day (`YYYY-MM-DD`).
    pub day: String,
    /// USD spent today across `model_calls` rows (`kind = "invoke"`) for this deck session.
    pub usd: f64,
    /// Number of `invoke` model calls recorded today for this deck session.
    pub calls: u64,
    /// Host-enforced daily USD cap.
    pub cap_usd: f64,
    /// Host-enforced daily call cap.
    pub cap_calls: u32,
}

/// Query today's `invoke` spend and active caps for a Deck session (used by `deck_spend()`).
#[derive(Clone, Copy, Debug)]
pub struct QueryDeckInvokeSpend {
    /// The Deck's dedicated `SessionId`.
    pub session: SessionId,
}

impl Message<QueryDeckInvokeSpend> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<DeckInvokeSpend, String>>;

    async fn handle(
        &mut self,
        m: QueryDeckInvokeSpend,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let store = self.store.clone();
        let limits = tools::seat::deck_invoke_limits(m.session);
        tokio::spawn(async move {
            let (day, since) = local_day_bounds();
            let out = match store.invoke_spend_since(m.session, &since).await {
                Ok((usd, calls)) => Ok(DeckInvokeSpend {
                    day,
                    usd,
                    calls,
                    cap_usd: limits.invoke_usd_per_day,
                    cap_calls: limits.invoke_calls_per_day,
                }),
                Err(e) => Err(format!("deck spend query failed: {e}")),
            };
            if let Some(tx) = tx {
                tx.send(out);
            }
        });
        reply
    }
}

/// 245 / 249 §8.2: one-shot `invoke` side call forwarded to the session's actor,
/// or run directly via `Side::call_cancellable` when `m.session` is a live Deck
/// session (with host-enforced daily USD/call caps and a per-deck semaphore).
impl Message<crate::loop_::InvokeSideCall> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<SideReply, String>>;

    async fn handle(
        &mut self,
        m: crate::loop_::InvokeSideCall,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let allowed_while_paused = self.rt.is_owner_driven(m.session)
            && crate::loop_::side_call_allowed_while_paused(CallKind::Invoke);
        if self.rt.is_paused_all() && !allowed_while_paused {
            if let Some(tx) = tx {
                tx.send(Err(runtime::PAUSED_ERROR.to_owned()));
            }
            return reply;
        }
        match self.side_target(m.session) {
            Ok(actor) => {
                tokio::spawn(async move {
                    let out = actor.ask(m).await.map_err(|e| e.to_string());
                    if let Some(tx) = tx {
                        tx.send(out);
                    }
                });
            }
            Err(_) if tools::seat::deck_for_session(m.session).is_some() => {
                // 249 §8.2: Deck session path — no agent `Session` actor created.
                let resolved: Result<(Resolved, Option<String>), String> = match &m.model {
                    Some(id) => self
                        .catalog
                        .resolve(id, &*self.configured)
                        .map(|r| (r, m.effort.clone())),
                    None => {
                        let sub = self
                            .subagent_model
                            .read()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone();
                        match sub {
                            Some(r) => {
                                let sub_eff = self.subagent_effort();
                                Ok((r, m.effort.clone().or(sub_eff)))
                            }
                            None => self
                                .catalog
                                .resolve(&self.default_model, &*self.configured)
                                .map(|r| {
                                    (r, m.effort.clone().or_else(|| self.default_effort.clone()))
                                }),
                        }
                    }
                };
                let limits = tools::seat::deck_invoke_limits(m.session);
                let max_in_flight = self.cfg.invoke.max_in_flight.max(1);
                let sem = self
                    .deck_invoke_sems
                    .entry(m.session)
                    .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(max_in_flight)))
                    .clone();
                let side = crate::loop_::side::Side::for_deck(
                    m.session,
                    self.store.clone(),
                    self.rt.clone(),
                    self.limit_gate.read().clone(),
                    self.client.clone(),
                    self.auth.clone(),
                );
                let store = self.store.clone();
                let closed = self.rt.shutdown.clone();
                tokio::spawn(async move {
                    let out = match resolved {
                        Ok((model, effort)) => {
                            let started = std::time::Instant::now();
                            let permit = tokio::select! {
                                biased;
                                () = m.cancel.cancelled() => Err("cancelled".to_owned()),
                                () = closed.cancelled() => Err("cancelled".to_owned()),
                                res = tokio::time::timeout(m.budget, sem.acquire_owned()) => match res {
                                    Ok(Ok(p)) => Ok(p),
                                    Ok(Err(_)) => Err("cancelled".to_owned()),
                                    Err(_) => Err("timed out".to_owned()),
                                },
                            };
                            match permit {
                                Ok(_permit) => {
                                    let (_, since) = local_day_bounds();
                                    let cap_err =
                                        match store.invoke_spend_since(m.session, &since).await {
                                            Ok((spent_usd, calls)) => {
                                                if limits.invoke_usd_per_day <= 0.0
                                                    || spent_usd >= limits.invoke_usd_per_day
                                                {
                                                    Some(format!(
                                                        "deck daily budget reached (${:.2})",
                                                        limits.invoke_usd_per_day
                                                    ))
                                                } else if limits.invoke_calls_per_day == 0
                                                    || calls
                                                        >= u64::from(limits.invoke_calls_per_day)
                                                {
                                                    Some(format!(
                                                        "deck daily call limit reached ({})",
                                                        limits.invoke_calls_per_day
                                                    ))
                                                } else {
                                                    None
                                                }
                                            }
                                            Err(e) => Some(format!("deck spend check failed: {e}")),
                                        };
                                    if let Some(err) = cap_err {
                                        Err(err)
                                    } else if let Err(e) =
                                        store.ensure_deck_cost_owner(m.session).await
                                    {
                                        Err(format!("deck cost owner setup failed: {e}"))
                                    } else {
                                        let remaining = m.budget.saturating_sub(started.elapsed());
                                        if remaining.is_zero() {
                                            Err("timed out".to_owned())
                                        } else {
                                            side.effort(&model, effort.as_deref())
                                                .call_cancellable(
                                                    model,
                                                    &m.system,
                                                    m.user,
                                                    remaining,
                                                    CallKind::Invoke,
                                                    m.cancel,
                                                )
                                                .await
                                        }
                                    }
                                }
                                Err(e) => Err(e),
                            }
                        }
                        Err(e) => Err(e),
                    };
                    if let Some(tx) = tx {
                        tx.send(out);
                    }
                });
            }
            Err(e) => {
                if let Some(tx) = tx {
                    tx.send(Err(e));
                }
            }
        }
        reply
    }
}

impl Message<ResolveModel> for Agents {
    type Reply = Result<ModelInfo, String>;

    async fn handle(
        &mut self,
        m: ResolveModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<ModelInfo, String> {
        self.resolve_keyed(&m.model).map(|r| ModelInfo::from(&r))
    }
}

/// 194 D4b: [`crate::lifecycle::model_meta`] — [`ResolveModel`] without the credentials check;
/// `None` without a catalog row (what `SetEffort` then accepts: any known word).
impl Message<crate::lifecycle::ModelMeta> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: crate::lifecycle::ModelMeta,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        let r = self.catalog.resolve(&m.model, &*self.configured)?;
        Ok(r.model.is_some().then(|| ModelInfo::from(&r)))
    }
}

impl Message<SideCallable> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: SideCallable, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        if self.rt.is_paused_all() && !self.rt.is_owner_driven(m.session) {
            return Err(runtime::PAUSED_ERROR.to_owned());
        }
        if tools::seat::deck_for_session(m.session).is_some() {
            return Ok(());
        }
        self.side_target(m.session).map(drop)
    }
}

impl Message<SetSubagentModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: SetSubagentModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        let resolved = match &m.model {
            Some(id) => Some(self.resolve_keyed(id)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        // 194 D4c/d: "Same as new sessions" clears the subagent effort too; a
        // model that does not take it drops it. R1: first, so a failed write
        // changes nothing.
        if let Some(e) = self.subagent_effort()
            && info
                .as_ref()
                .is_none_or(|i| self.check_effort(Some(&i.id), &e).is_err())
        {
            self.store_subagent_effort(None)?;
        }
        *self
            .subagent_model
            .write()
            .unwrap_or_else(|p| p.into_inner()) = resolved;
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        if let Err(e) =
            runtime::write_nested_config_value(&path, "agent", "subagents", "model", value)
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(info)
    }
}

impl Message<SetSubagentEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: SetSubagentEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        // 194 D4b: checked against the effective subagent model.
        if let Some(e) = &m.effort {
            let model = self
                .subagent_model_id()
                .unwrap_or_else(|| self.default_model.clone());
            self.check_effort(Some(&model), e)?;
        }
        self.store_subagent_effort(m.effort.clone())?;
        Ok(m.effort)
    }
}

impl Message<GetSubagentEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: GetSubagentEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.subagent_effort()
    }
}

impl Message<ValidateEffort> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: ValidateEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.check_effort(m.model.as_deref(), &m.effort)
    }
}

impl Message<GetSubagentModel> for Agents {
    type Reply = Option<ModelInfo>;

    async fn handle(
        &mut self,
        _: GetSubagentModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ModelInfo> {
        self.subagent_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(ModelInfo::from)
    }
}

impl Message<SetVisionModel> for Agents {
    type Reply = Result<Option<ModelInfo>, String>;

    async fn handle(
        &mut self,
        m: SetVisionModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<ModelInfo>, String> {
        self.set_vision_model(m.model.as_deref())
    }
}

impl Message<GetVisionModel> for Agents {
    type Reply = Option<ModelInfo>;

    async fn handle(
        &mut self,
        _: GetVisionModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ModelInfo> {
        self.vision_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(ModelInfo::from)
    }
}

impl Message<crate::SetVisionEffort> for Agents {
    type Reply = Result<Option<String>, String>;

    async fn handle(
        &mut self,
        m: crate::SetVisionEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Option<String>, String> {
        let model = resolved_effort_model(&self.vision_model);
        self.set_role_effort(model, VISION_EFFORT, m.effort)
    }
}

impl Message<crate::GetVisionEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: crate::GetVisionEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.role_effort(VISION_EFFORT)
    }
}

impl Message<Harvest> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<knowledge::HarvestResult, String>>;

    async fn handle(&mut self, m: Harvest, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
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
        // Off the mailbox for the same reason as `Compact`: the harvest is a
        // model call and may ask us back.
        tokio::spawn(async move {
            tx.send(actor.ask(HarvestNow).await.map_err(|e| e.to_string()));
        });
        reply
    }
}
