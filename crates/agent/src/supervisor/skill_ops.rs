//! Skill listing/loading/adding/removing and the system prompt.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;


impl Message<UseSkill> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(&mut self, m: UseSkill, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.handle_use_skill(m, InputOrigin::External).await
    }
}

impl Message<OwnerUseSkill> for Agents {
    type Reply = Result<SessionId, String>;

    async fn handle(
        &mut self,
        OwnerUseSkill(m): OwnerUseSkill,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.handle_use_skill(m, InputOrigin::Owner).await
    }
}

impl Message<ShowPrompt> for Agents {
    type Reply = String;

    async fn handle(&mut self, m: ShowPrompt, _: &mut Context<Self, Self::Reply>) -> String {
        let peers = m.session.map(|s| self.peer_context(s)).unwrap_or_default();
        let registry = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR)
            .ok()
            .flatten();
        // A live session's toolset override (06); a session without an actor has none.
        let toolset = match m.session.and_then(|s| self.live(s)?.native().ok()) {
            Some(a) => a.ask(GetToolset).await.unwrap_or_default(),
            None => None,
        };
        // Same audience rule as `Turn::rebase`: a subagent or a scheduler-opened root is unattended.
        let mut attended = true;
        if let Some(s) = m.session {
            let store = self.store_for(s);
            attended = store.depth(s).await.unwrap_or(0) == 0
                && !store.unattended(s).await.unwrap_or(false);
        }
        let prompt_state = crate::prompt_sections::load_state(&self.rt.data_dir);
        let mut blocks = String::new();
        if let Some(reg) = &registry
            && let Ok(mut b) = reg.ask(ListPrompts).await
        {
            let hidden_groups = reg
                .ask(HiddenGroups(m.session))
                .await
                .unwrap_or_default();
            crate::prompt_sections::apply_plugin_state(&mut b, &prompt_state);
            blocks = prompt_blocks(b, toolset.as_ref(), attended, &hidden_groups);
        }
        let subagent_model = self.subagent_model_id();
        let subagent_effort = self.subagent_effort();
        let identity = match m.session {
            Some(s) => self.identity_of(s).await,
            None => None,
        };
        // 125 §5.4: the paragraph shows while a link exists.
        let mut advised = false;
        if let Some(s) = m.session {
            advised = self
                .store_for(s)
                .advisor_link(s)
                .await
                .ok()
                .flatten()
                .is_some();
        }
        let loadout = match (m.session, &registry) {
            (Some(s), Some(reg)) => reg.ask(tools::GetLoadout(s)).await.ok().flatten(),
            _ => None,
        };
        let mut prompt = frame::baseline_dated_with_skills(
            &self.rt.data_dir,
            identity.as_deref(),
            &peers,
            &blocks,
            subagent_model.as_deref(),
            subagent_effort.as_deref(),
            attended,
            advised,
            // 125 R1.6: the root's `consult` paragraph while the cap allows the tool.
            advised && self.advisor_cfg.max_consults > 0,
            true,
            &std::env::current_dir().unwrap_or_default(),
            loadout.as_ref(),
        );
        let can_spawn = match m.session {
            Some(s) => self
                .check_can_spawn(s)
                .await
                .map(|(ok, _, _)| ok)
                .unwrap_or(true),
            None => true,
        };
        if self.pool.is_some()
            && toolset.as_ref().is_none_or(|t| t.runtime)
            && let Some(reg) = registry
            && let Ok(mut specs) = reg.ask(ListTools(m.session)).await
        {
            if !can_spawn {
                repl::filter_subagent_specs(&mut specs);
            }
            let runtime_header = if prompt_state.is_disabled("core.runtime") {
                Some("")
            } else {
                prompt_state
                    .overrides
                    .get("core.runtime")
                    .map(String::as_str)
            };
            let runtime_block =
                repl::prompt_block_with_header(&specs, self.cfg.runtime_only, runtime_header);
            if !runtime_block.is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(&runtime_block);
            }
        }
        if let Some(l) = &loadout {
            let menu = tools::on_request_menu(l);
            if !menu.is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(&menu);
            }
        }
        prompt
    }
}

impl Message<ListSkills> for Agents {
    type Reply = Vec<SkillMeta>;

    async fn handle(
        &mut self,
        _: ListSkills,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<SkillMeta> {
        skills::index(&self.skills_dir())
    }
}

impl Message<LoadSkill> for Agents {
    type Reply = Result<SkillBody, String>;

    async fn handle(
        &mut self,
        m: LoadSkill,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<SkillBody, String> {
        skills::load(&self.skills_dir(), &m.name)
    }
}

impl Message<AddSkill> for Agents {
    type Reply = Result<SkillMeta, String>;

    async fn handle(
        &mut self,
        m: AddSkill,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<SkillMeta, String> {
        skills::add(&self.skills_dir(), m)
    }
}

impl Message<RemoveSkill> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RemoveSkill,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        skills::remove(&self.skills_dir(), &m.name)
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<AddSkillRepo> for Agents {
    type Reply = Result<Vec<SkillMeta>, String>;

    async fn handle(
        &mut self,
        m: AddSkillRepo,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Vec<SkillMeta>, String> {
        skills::add_repo(&self.skills_dir(), &m.url, m.name).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<RemoveSkillRepo> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RemoveSkillRepo,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        skills::remove_repo(&self.skills_dir(), &m.name)
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SyncSkills> for Agents {
    type Reply = Vec<tools::git::SyncResult>;

    async fn handle(
        &mut self,
        _: SyncSkills,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<tools::git::SyncResult> {
        tools::git::sync_all(&self.skills_dir()).await
    }
}
