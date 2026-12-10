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

    async fn handle(&mut self, m: SetDeskFallback, _: &mut Context<Self, Self::Reply>) {
        if m.fallback.is_empty() {
            self.desk_fallbacks.remove(&m.session);
        } else {
            self.desk_fallbacks.insert(m.session, m.fallback);
        }
        self.push_fallback(m.session).await;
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
