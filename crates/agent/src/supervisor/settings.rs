//! Runtime limits: tool rounds, stream idle, salvages, peer chain, status/hint cadence.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;

impl Message<SetToolset> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetToolset,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.actor(m.session)
            .await?
            .native()?
            .tell(SetToolsetOverride(m.toolset))
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<PinTitle> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: PinTitle,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.actor(m.session)
            .await?
            .native()?
            .tell(SetTitlePin(m.pinned))
            .await
            .map_err(|e| e.to_string())
    }
}

impl Message<SetSubagentTimeout> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetSubagentTimeout,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        Arc::make_mut(&mut self.cfg).subagents.max_runtime_secs = m.seconds;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) = runtime::write_nested_config_value(
            &path,
            "agent",
            "subagents",
            "max_runtime_secs",
            &m.seconds.to_string(),
        ) {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<GetSubagentTimeout> for Agents {
    type Reply = u64;

    async fn handle(&mut self, _: GetSubagentTimeout, _: &mut Context<Self, Self::Reply>) -> u64 {
        self.cfg.subagents.max_runtime_secs
    }
}

impl Message<SetMaxToolRounds> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetMaxToolRounds,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        if m.rounds == 0 {
            return Err("max_tool_rounds must be at least 1".into());
        }
        Arc::make_mut(&mut self.cfg).max_tool_rounds = m.rounds;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) =
            runtime::write_config_value(&path, "agent", "max_tool_rounds", &m.rounds.to_string())
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<GetMaxToolRounds> for Agents {
    type Reply = u32;

    async fn handle(&mut self, _: GetMaxToolRounds, _: &mut Context<Self, Self::Reply>) -> u32 {
        self.cfg.max_tool_rounds
    }
}

impl Message<SetStreamIdle> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetStreamIdle,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        if m.seconds == 0 {
            return Err("stream_idle_secs must be at least 1".into());
        }
        Arc::make_mut(&mut self.cfg).stream_idle_secs = m.seconds;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) =
            runtime::write_config_value(&path, "agent", "stream_idle_secs", &m.seconds.to_string())
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<GetStreamIdle> for Agents {
    type Reply = u64;

    async fn handle(&mut self, _: GetStreamIdle, _: &mut Context<Self, Self::Reply>) -> u64 {
        self.cfg.stream_idle_secs
    }
}

impl Message<SetMaxSalvages> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetMaxSalvages,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        Arc::make_mut(&mut self.cfg).max_salvages = m.count;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) =
            runtime::write_config_value(&path, "agent", "max_salvages", &m.count.to_string())
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<GetMaxSalvages> for Agents {
    type Reply = u32;

    async fn handle(&mut self, _: GetMaxSalvages, _: &mut Context<Self, Self::Reply>) -> u32 {
        self.cfg.max_salvages
    }
}

impl Message<SetPeerChainLimit> for Agents {
    type Reply = Result<u32, String>;

    async fn handle(
        &mut self,
        m: SetPeerChainLimit,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<u32, String> {
        self.set_peer_chain_limit(m.limit)
    }
}

impl Message<GetPeerChainLimit> for Agents {
    type Reply = u32;

    async fn handle(&mut self, _: GetPeerChainLimit, _: &mut Context<Self, Self::Reply>) -> u32 {
        self.peer_chain_limit()
    }
}

impl Message<crate::SetStatusEvery> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: crate::SetStatusEvery,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        Arc::make_mut(&mut self.cfg).status_every = m.count;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) =
            runtime::write_config_value(&path, "agent", "status_every", &m.count.to_string())
        {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<crate::SetHintLimit> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: crate::SetHintLimit,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        Arc::make_mut(&mut self.cfg).knowledge.hint_limit = m.count;
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) = runtime::write_nested_config_value(
            &path,
            "agent",
            "knowledge",
            "hint_limit",
            &m.count.to_string(),
        ) {
            tracing::warn!("config.yaml: {e}");
        }
        Ok(())
    }
}

impl Message<crate::SetLoopFlag> for Agents {
    type Reply = ();

    /// 212 §15: config.yaml is the caller's; sessions started from now on copy this.
    async fn handle(&mut self, m: crate::SetLoopFlag, _: &mut Context<Self, Self::Reply>) {
        let cfg = Arc::make_mut(&mut self.cfg);
        match m.flag {
            crate::LoopFlag::StatusTool => cfg.status_tool = m.on,
            crate::LoopFlag::AutoTitle => cfg.auto_title = m.on,
            crate::LoopFlag::Suggestions => cfg.suggestions = m.on,
            crate::LoopFlag::KnowledgePeek => cfg.knowledge_peek = m.on,
        }
    }
}

impl Message<crate::SetSubagentsExceedParent> for Agents {
    type Reply = Result<bool, String>;

    async fn handle(
        &mut self,
        m: crate::SetSubagentsExceedParent,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<bool, String> {
        let path = self.rt.data_dir.join("config.yaml");
        runtime::write_nested_config_value(
            &path,
            "agent",
            "subagents",
            "exceed_parent",
            if m.on { "true" } else { "false" },
        )
        .map_err(|e| format!("config.yaml: {e}"))?;
        Arc::make_mut(&mut self.cfg).subagents.exceed_parent = m.on;
        Ok(m.on)
    }
}

impl Message<crate::GetSubagentExceed> for Agents {
    type Reply = crate::SubagentExceedState;

    async fn handle(
        &mut self,
        m: crate::GetSubagentExceed,
        _: &mut Context<Self, Self::Reply>,
    ) -> crate::SubagentExceedState {
        self.subagent_exceed_state(m.session).await
    }
}

impl Message<crate::SetSessionSubagentsExceed> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: crate::SetSessionSubagentsExceed,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let store = self.store_for(m.session);
        if store
            .session(m.session)
            .await
            .map_err(|e| e.to_string())?
            .is_none()
        {
            return Err(format!("unknown session {}", m.session));
        }
        store
            .set_session_subagents_exceed(m.session, m.on)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}
