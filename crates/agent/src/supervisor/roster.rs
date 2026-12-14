//! Roster, registry nodes, activity and broadcasts.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;


/// `ask` → `String`: `"Subagents: a (running), b (idle)"` or `""` — harness
/// truth for the compaction head (design doc 07 §8.4).
#[derive(Clone, Copy, Debug)]
pub struct Roster {
    /// Session whose children to list.
    pub session: SessionId,
}

/// `ask` → `()`. Registers (or replaces) a node the model may spawn on with
/// `spawn_subagent{agent: name}` (32 §6.5; the `RegisterUserSink` shape).
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
pub struct RegisterNode {
    /// The name the model uses; one namespace with `agents.yaml`.
    pub name: String,
    /// The description shown after the name, e.g. `linux · theuth 0.4.1` or `macos · offline`.
    pub describe: String,
    /// Opens one connection per remote child.
    pub dialer: Arc<dyn acp::Dialer>,
}

/// `ask` → `()`. Forgets a node; a live child on it is unaffected.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
pub struct UnregisterNode {
    /// The registered name.
    pub name: String,
}

/// `ask` → `Result<BroadcastReceipt, String>`: one human message to many
/// sessions with a per-row receipt (62 §0.1, §3.3). `Err` only for the
/// target cap; every per-session failure is a row.
#[derive(Clone, Debug)]
pub struct Broadcast(pub BroadcastRequest);

/// `ask` → `Vec<AgentInfo>`: every session with a live actor or a running
/// job, plus every root; `depth` from its own root, 0 for roots (62 §3.2).
/// A root reports `parent == id`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListActivity;

/// `ask` → `HashMap<SessionId, SessionActivity>`: the live facts of exactly
/// these sessions (62 §0.5), cold ones included. Internal: the tasks
/// sweep's liveness probe (WAKE-LIVE-CHILD D4).
#[derive(Clone, Debug)]
pub struct ActivityOf(pub Vec<SessionId>);

/// Record that `terminal` was attached to `session` (e.g. via `terminal_watch`)
/// so the session's next owner user message announces it if not already present.
pub struct RecordAttachedTerminal {
    /// Session watching the terminal.
    pub session: SessionId,
    /// Terminal metadata for `[attached terminal …]` formatting.
    pub terminal: crate::attach::AttachedTerminal,
}

/// Forget a closed terminal from every session's attached-terminal tracking.
pub struct ForgetAttachedTerminal {
    /// Terminal id (`<id>` or `<engine>:<id>`).
    pub id: String,
}

impl Message<RecordAttachedTerminal> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: RecordAttachedTerminal, _: &mut Context<Self, Self::Reply>) {
        self.record_attached_terminal(m.session, m.terminal);
    }
}

impl Message<ForgetAttachedTerminal> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ForgetAttachedTerminal, _: &mut Context<Self, Self::Reply>) {
        self.forget_attached_terminal(&m.id);
    }
}

impl Message<ListActivity> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<AgentInfo>>;

    /// 176 E1: the session list, job counts and last replies are read off
    /// the mailbox, over the state as of this handler.
    async fn handle(
        &mut self,
        _: ListActivity,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let view = self.view();
        ctx.spawn(async move { view.activity_rows().await })
    }
}

impl Message<ActivityOf> for Agents {
    type Reply = kameo::reply::DelegatedReply<HashMap<SessionId, SessionActivity>>;

    async fn handle(&mut self, m: ActivityOf, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let view = self.view();
        ctx.spawn(async move { view.activity_for(&m.0).await })
    }
}

impl Message<Broadcast> for Agents {
    type Reply = Result<BroadcastReceipt, String>;

    async fn handle(&mut self, m: Broadcast, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.broadcast_with_origin(m.0, InputOrigin::External).await
    }
}

impl Message<OwnerBroadcast> for Agents {
    type Reply = Result<BroadcastReceipt, String>;

    async fn handle(
        &mut self,
        OwnerBroadcast(req): OwnerBroadcast,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.broadcast_with_origin(req, InputOrigin::Owner).await
    }
}

impl Message<ListAgents> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<AgentInfo>>;

    /// 176 E1: read off the mailbox like [`ListActivity`].
    async fn handle(&mut self, m: ListAgents, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let view = self.view();
        ctx.spawn(async move { view.agents(m.session).await })
    }
}

impl Message<Roster> for Agents {
    type Reply = kameo::reply::DelegatedReply<String>;

    async fn handle(&mut self, m: Roster, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let view = self.view();
        ctx.spawn(async move {
            let agents = view.agents(m.session).await;
            if agents.is_empty() {
                return String::new();
            }
            let mut s = String::from("Subagents: ");
            for (i, a) in agents.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(&a.name);
                s.push_str(" (");
                s.push_str(a.state.word());
                s.push(')');
            }
            s
        })
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<RegisterNode> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: RegisterNode, _: &mut Context<Self, Self::Reply>) {
        self.nodes
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(m.name, (m.describe, m.dialer));
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<UnregisterNode> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: UnregisterNode, _: &mut Context<Self, Self::Reply>) {
        self.nodes
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&m.name);
    }
}
