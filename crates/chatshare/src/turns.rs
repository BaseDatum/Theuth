//! The agent side of a share (251 §5): history pages through `agent::LoadSession`, guest input.

use kameo::actor::ActorRef;
use runtime::SessionId;

use crate::engine::{GuestMessage, Page, Sessions};

/// [`Sessions`] over the running agent supervisor.
pub struct AgentSessions;

fn agents() -> anyhow::Result<ActorRef<agent::Agents>> {
    ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(|| anyhow::anyhow!("agent is not running"))
}

#[async_trait::async_trait]
impl Sessions for AgentSessions {
    async fn page(
        &self,
        session: SessionId,
        before: Option<i64>,
        limit: u32,
    ) -> anyhow::Result<Page> {
        let loaded = agents()?
            .ask(agent::LoadSession {
                session,
                before,
                limit: Some(limit),
                settled_only: false,
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(Page {
            history: loaded.history,
            first_seq: loaded.first_seq,
            more: loaded.more,
            running: loaded.running,
            title: loaded.name,
        })
    }

    async fn send(&self, msg: GuestMessage) -> anyhow::Result<()> {
        agents()?
            .ask(agent::GuestInput {
                session: msg.session,
                share: msg.share,
                guest: msg.guest,
                name: msg.name,
                text: msg.text,
                files: Vec::new(),
                ceiling: msg.ceiling,
                id: runtime::InputId(msg.input),
            })
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(e) => anyhow::anyhow!(e),
                other => anyhow::anyhow!("{other}"),
            })
    }
}
