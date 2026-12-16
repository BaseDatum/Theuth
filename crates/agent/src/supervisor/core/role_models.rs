impl Agents {
    /// 194 D4b/D4g: refuse an effort `model` (the setting's effective model)
    /// does not take — `validate_effort`'s message; with no catalog entry, an
    /// unknown word — then persist `key` and swap the live slot. A refusal or a
    /// failed write changes nothing. Replies the stored value.
    fn set_role_effort(
        &mut self,
        model: Option<Resolved>,
        (section, key, field): RoleEffortKey,
        effort: Option<String>,
    ) -> Result<Option<String>, String> {
        if let Some(e) = &effort {
            match model.and_then(|r| r.model) {
                Some(m) => m.validate_effort(e)?,
                None if effort_of(e).is_none() => return Err(format!("unknown effort {e}")),
                None => {}
            }
        }
        // Quoted so a bare budget (`"8000"`) stays a YAML string; `~` clears.
        let value = effort
            .as_ref()
            .map_or_else(|| "~".to_owned(), |e| format!("\"{e}\""));
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_config_value(&path, section, key, &value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        *field(&mut self.role_efforts.write()) = effort.clone();
        Ok(effort)
    }

    /// 194 D4c/D4d, before the role's model becomes `model`: `None` (its
    /// fallback row) clears the stored effort; a model that does not take it
    /// drops it. Persists `~` and replies whether the live slot must clear —
    /// the caller publishes that ([`Agents::clear_role_effort`]) with its
    /// model, once every write landed; a failed write changes nothing live.
    fn follow_role_model(
        &self,
        model: Option<&Resolved>,
        (section, key, field): RoleEffortKey,
    ) -> Result<bool, String> {
        let mut efforts = self.role_efforts.read().clone();
        let Some(e) = field(&mut efforts).take() else {
            return Ok(false);
        };
        let keeps = model.is_some_and(|r| {
            r.model
                .as_ref()
                .is_none_or(|m| m.validate_effort(&e).is_ok())
        });
        if keeps {
            return Ok(false);
        }
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_config_value(&path, section, key, "~")
            .map_err(|e| format!("config.yaml: {e}"))?;
        Ok(true)
    }

    /// Publish a role effort [`Agents::follow_role_model`] cleared.
    fn clear_role_effort(&self, (_, _, field): RoleEffortKey) {
        *field(&mut self.role_efforts.write()) = None;
    }

    /// The live value of one role effort.
    fn role_effort(&self, (_, _, field): RoleEffortKey) -> Option<String> {
        let mut efforts = self.role_efforts.read().clone();
        field(&mut efforts).take()
    }
}

#[cfg(not(target_os = "ios"))]
impl Agents {
    /// The session a polish call is charged to and runs on: `session`, else
    /// theuth's desk (W-h), resumed from the store when idle. `Err` = why
    /// polish is refused (no desk, external harness, closed, …).
    async fn polish_target(
        &mut self,
        session: Option<SessionId>,
    ) -> Result<(SessionId, ActorRef<Session>), String> {
        let id = match session {
            Some(id) => id,
            None => self
                .store
                .desk_session("theuth")
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "no session".to_owned())?,
        };
        let (id, live) = self
            .session(Some(id), None, None, (None, None))
            .await
            .map_err(|e| e.to_string())?;
        let actor = live.native()?.clone();
        Ok((id, actor))
    }

    /// The live `voice.` section (polish profiles, rewrite template); defaults when unreadable.
    fn voice_config(&self) -> voice::VoiceConfig {
        self.rt
            .section::<voice::VoiceConfig>("voice")
            .unwrap_or_default()
    }
}

impl Agents {
    /// 57 §0.9: validate → write `config.yaml` → swap the live value, so a
    /// failed write leaves the selection as it was.
    fn set_escalate_model(&mut self, model: Option<&str>) -> Result<Option<ModelInfo>, String> {
        let resolved = match model {
            Some(id) => Some(escalate_candidate(&self.catalog, &*self.configured, id)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "agent", "escalate_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), ESCALATE_EFFORT)?;
        *self
            .escalate_model
            .write()
            .unwrap_or_else(|p| p.into_inner()) = resolved;
        if cleared {
            self.clear_role_effort(ESCALATE_EFFORT);
        }
        Ok(info)
    }

    /// The escalation slot and what it resolves to today (57 §0.9: unset →
    /// title model → each session's own model, which is `None` here).
    fn escalate_model(&self) -> EscalateModel {
        let slot = |s: &RwLock<Option<Resolved>>| {
            s.read()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .map(ModelInfo::from)
        };
        let model = slot(&self.escalate_model);
        let effective = model.clone().or_else(|| slot(&self.title_model));
        EscalateModel { model, effective }
    }
}

impl Agents {
    /// 239: validate → write `config.yaml` → swap the live approval explainer model,
    /// mirroring [`Agents::set_escalate_model`].
    fn set_approval_model(&mut self, model: Option<&str>) -> Result<Option<ModelInfo>, String> {
        let resolved = match model {
            Some(id) => Some(escalate_candidate(&self.catalog, &*self.configured, id)?),
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "agent", "approval_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), APPROVAL_EFFORT)?;
        *self
            .approval_model
            .write()
            .unwrap_or_else(|p| p.into_inner()) = resolved;
        if cleared {
            self.clear_role_effort(APPROVAL_EFFORT);
        }
        Ok(info)
    }

    /// The approval explainer slot and what it resolves to today (239: unset →
    /// title model → each session's own model, which is `None` here).
    fn approval_model(&self) -> crate::ApprovalModel {
        let slot = |s: &RwLock<Option<Resolved>>| {
            s.read()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .map(ModelInfo::from)
        };
        let model = slot(&self.approval_model);
        let effective = model.clone().or_else(|| slot(&self.title_model));
        crate::ApprovalModel { model, effective }
    }
}

impl Agents {
    /// A session's own knowledge harvester, validated: the id resolves (stored
    /// as the catalog id) and takes the effort; no model = the default, no effort.
    fn validated_knowledge_harvester(
        &self,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<crate::SessionKnowledgeHarvester, String> {
        let trimmed = |s: Option<String>| s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let Some(id) = trimmed(model) else {
            return Ok(crate::SessionKnowledgeHarvester::default());
        };
        let resolved = self.catalog.resolve(&id, &*self.configured)?;
        let effort = trimmed(effort);
        if let Some(e) = &effort {
            match &resolved.model {
                Some(m) => m.validate_effort(e)?,
                None if effort_of(e).is_none() => return Err(format!("unknown effort {e}")),
                None => {}
            }
        }
        Ok(crate::SessionKnowledgeHarvester {
            model: Some(resolved.id),
            effort,
        })
    }
}

impl Agents {
    /// 194 D4b: `effort` against the catalog entry `model` resolves to
    /// (`None`, or an unknown id: only that the word is an effort).
    fn check_effort(&self, model: Option<&str>, effort: &str) -> Result<(), String> {
        let known = model.and_then(|m| self.catalog.resolve(m, &*self.configured).ok());
        crate::endless::pump::check_effort(known.as_ref().and_then(|r| r.model.as_ref()), effort)
    }
}

impl Agents {
    /// The native session actor a [`SideCall`] for `session` runs on, or the
    /// text it fails with (an ACP session has no model of ours).
    fn side_target(&self, session: SessionId) -> Result<ActorRef<Session>, String> {
        match self.sessions.get(&session).map(|l| &l.actor) {
            Some(LiveActor::Native(a)) => Ok(a.clone()),
            #[cfg(not(target_os = "ios"))]
            Some(LiveActor::Acp(_)) => Err("session runs on an external harness".to_owned()),
            None => Err(format!("no live session {session}")),
        }
    }
}

impl Agents {
    /// The subagent default model's id for the system prompt, if set.
    fn subagent_model_id(&self) -> Option<String> {
        self.subagent_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|r| r.id.clone())
    }

    /// The live subagent default effort, if set.
    fn subagent_effort(&self) -> Option<String> {
        self.subagent_effort
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// 194 row 3: persist `agent.subagents.effort` (quoted so a bare budget stays a
    /// string; `~` clears), then swap the live value. R1: a failed write is the
    /// caller's `Err` and leaves the live value alone.
    fn store_subagent_effort(&self, effort: Option<String>) -> Result<(), String> {
        let value = effort
            .as_deref()
            .map_or_else(|| "~".to_owned(), |e| format!("\"{e}\""));
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_nested_config_value(&path, "agent", "subagents", "effort", &value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        *self
            .subagent_effort
            .write()
            .unwrap_or_else(|p| p.into_inner()) = effort;
        Ok(())
    }
}

impl Agents {
    /// [`SetVisionModel`] (52 §3.1): validate, persist, then swap — a rejected
    /// id or a failed config write leaves the live selection untouched.
    fn set_vision_model(&mut self, model: Option<&str>) -> Result<Option<ModelInfo>, String> {
        let resolved = match model {
            Some(id) => {
                let r = vision_candidate(&self.catalog, &*self.configured, id)?;
                let provider = r.provider.as_deref().unwrap_or_default();
                if !(self.configured)(Catalog::adapter(provider)) {
                    return Err(format!(
                        "provider `{provider}` is not configured; add a key, log in, or add a custom provider first"
                    ));
                }
                Some(r)
            }
            None => None,
        };
        let info = resolved.as_ref().map(ModelInfo::from);
        let path = self.rt.data_dir.join("config.yaml");
        let value = info.as_ref().map(|i| i.id.as_str()).unwrap_or_default();
        runtime::write_config_value(&path, "agent", "vision_model", value)
            .map_err(|e| format!("config.yaml: {e}"))?;
        let cleared = self.follow_role_model(resolved.as_ref(), VISION_EFFORT)?;
        *self.vision_model.write().unwrap_or_else(|p| p.into_inner()) = resolved;
        // read-file-images §3: a (re)chosen fallback gets a fresh chance everywhere.
        crate::vision::fallback_changed();
        self.vision_error = None;
        if cleared {
            self.clear_role_effort(VISION_EFFORT);
        }
        Ok(info)
    }
}

impl Agents {
    /// Switch `id`'s effort from its next turn, persist it, and announce it.
    async fn apply_effort(&self, id: SessionId, actor: &ActorRef<Session>, effort: Option<String>) {
        let _ = actor
            .tell(SetPendingEffort(effort.as_deref().and_then(effort_of)))
            .await;
        self.endless
            .set_session_model(id, None, effort.as_deref().and_then(effort_of));
        if let Err(e) = self.store_for(id).set_effort(id, effort.as_deref()).await {
            tracing::warn!(session = %id, "set_effort: {e:#}");
        }
        self.rt
            .publish(AgentEvent::EffortChanged {
                session: id,
                effort,
            })
            .await;
    }
}

impl Agents {
    /// 148 R1: with a session, switch that session only — whatever `manual`
    /// says. With no session, a manual change sets the default
    /// (`agent.effort` in config.yaml, announced as `DefaultEffortChanged`):
    /// the Settings path. A programmatic change with no session is a no-op
    /// beyond validating the value.
    async fn set_effort(&mut self, m: SetEffort) -> Result<(), String> {
        let target = match m.session {
            Some(id) => {
                let row = self
                    .store_for(id)
                    .session(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("unknown session {id}"))?;
                if row.agent.is_some() {
                    return Err(NOT_NATIVE_OPTION.into());
                }
                row.model
            }
            None => self.default_model.clone(),
        };
        if let Some(e) = &m.effort {
            let known = self.catalog.resolve(&target, &*self.configured).ok();
            match known.and_then(|r| r.model) {
                Some(model) => model.validate_effort(e)?,
                None if effort_of(e).is_none() => return Err(format!("unknown effort {e}")),
                None => {}
            }
        }
        if let Some(id) = m.session {
            let actor = self.actor(id).await?.native()?.clone();
            self.apply_effort(id, &actor, m.effort.clone()).await;
        }
        if m.session.is_none() && m.manual {
            self.default_effort = m.effort.clone();
            self.sync_child_defaults();
            // Quoted so a bare budget (`"8000"`) stays a YAML string; `~` clears.
            let value = m
                .effort
                .as_ref()
                .map_or_else(|| "~".to_owned(), |e| format!("\"{e}\""));
            let path = self.rt.data_dir.join("config.yaml");
            if let Err(e) = runtime::write_config_value(&path, "agent", "effort", &value) {
                tracing::warn!("config.yaml: {e}");
            }
            self.rt
                .publish(AgentEvent::DefaultEffortChanged { effort: m.effort })
                .await;
        }
        Ok(())
    }
}

impl Agents {
    /// Re-resolve every role model via [`resolve_role_models`] and backfill any
    /// slot that was `None` (or unresolved bare pass-through) while sealed.
    fn backfill_role_models(&mut self) {
        let (voice_polish_model, _, _) = voice_polish_config(&self.rt);
        let ResolvedRoleModels {
            title,
            polish,
            subagent,
            vision,
            vision_error: _,
            escalate,
            approval,
            knowledge_harvester,
        } = resolve_role_models(
            &self.catalog,
            &*self.configured,
            &self.cfg,
            voice_polish_model.as_deref(),
            false,
        );
        backfill_role_slot(&self.title_model, self.cfg.title_model.as_deref(), title);
        backfill_role_slot(&self.polish_model, voice_polish_model.as_deref(), polish);
        backfill_role_slot(
            &self.subagent_model,
            self.cfg.subagents.model.as_deref(),
            subagent,
        );
        if backfill_role_slot(&self.vision_model, self.cfg.vision_model.as_deref(), vision) {
            self.vision_error = None;
            crate::vision::fallback_changed();
        }
        backfill_role_slot(
            &self.escalate_model,
            self.cfg.escalate_model.as_deref(),
            escalate,
        );
        backfill_role_slot(
            &self.approval_model,
            self.cfg.approval_model.as_deref(),
            approval,
        );
        backfill_role_slot(
            &self.knowledge_harvester_model,
            self.cfg.knowledge_harvester_model.as_deref(),
            knowledge_harvester,
        );
    }
}

/// Fill `slot` with `fresh` if currently `None`, or if it only fell through to a
/// bare pass-through (`provider: None, model: None`) for `configured_id` while
/// its provider was sealed and now resolves to a configured provider. Never
/// overwrites a role that already resolved. Returns `true` when `slot` changed.
fn backfill_role_slot(
    slot: &RwLock<Option<Resolved>>,
    configured_id: Option<&str>,
    fresh: Option<Resolved>,
) -> bool {
    let Some(fresh) = fresh else {
        return false;
    };
    let mut guard = slot.write().unwrap_or_else(|e| e.into_inner());
    let replace = match guard.as_ref() {
        None => true,
        Some(cur) => {
            cur.provider.is_none()
                && cur.model.is_none()
                && fresh.provider.is_some()
                && configured_id.is_some_and(|id| cur.id == id)
        }
    };
    if replace {
        *guard = Some(fresh);
        true
    } else {
        false
    }
}

/// 57 §0.9: the escalation model must be a catalog entry (text is enough —
/// it answers a rendered question); a unique bare id canonicalises, an unknown
/// or ambiguous one is refused so a typo never becomes a pass-through model.
fn escalate_candidate(
    catalog: &Catalog,
    configured: &dyn Fn(&str) -> bool,
    id: &str,
) -> Result<Resolved, String> {
    let resolved = catalog.resolve(id, configured)?;
    if catalog.get(&resolved.id).is_none() {
        return Err(format!(
            "`{id}` is not a catalog entry; name one as `provider/model` (or add it to models.json first)"
        ));
    }
    Ok(resolved)
}

