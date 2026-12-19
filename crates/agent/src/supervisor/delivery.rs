//! Child result delivery, forwarding, parked results and the job/reminder text helpers.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;

/// What runs a session's turns: theuth's own loop, or an external ACP harness
/// (design doc 06 §3.2). Both take [`UserInput`], [`CancelTurn`] and [`IsRunning`].
#[derive(Clone)]
pub(crate) enum LiveActor {
    Native(ActorRef<Session>),
    #[cfg(not(target_os = "ios"))]
    Acp(ActorRef<AcpChild>),
}
/// 141 §5.4: the refusal for anything that would drive or message a
/// watch-only child (`Agents::session()` is the one choke point).
pub const OBSERVED: &str = "watch-only: the harness runs this subagent; open or message its parent";
/// 141 §5.4: the peer-address refusal (`send_message`, peer intake).
pub const OBSERVED_PEER: &str = "watch-only harness subagent — message its parent";

/// `ask` → `Result<(name, child, notice), String>`: create a child session and
/// start it on `task`. `notice` is what the parent should know beyond the spawn: the
/// tools its own limits dropped from the request, and the queue notice when every slot
/// of the child's pool is busy (01 §2.6: the brief runs when one frees, and
/// messages sent meanwhile are delivered after it). Returns before the child
/// runs; its result reaches the parent as a peer message from `session:<child>`
/// through the durable intake (50 §7), when the child→parent route is on.
#[derive(Clone, Debug)]
pub struct SpawnChild {
    /// Owning session.
    pub parent: SessionId,
    /// Requested peer name; generated when `None`, uniquified within the parent.
    pub name: Option<String>,
    /// Short human-readable role name (≤ 3 words, design 248 §6.2); generated from `task` when omitted.
    pub role: Option<String>,
    /// First input of the child.
    pub task: String,
    /// External harness (`agents.yaml` key) or registered node (32 §6.5); `None` runs a theuth subagent (design doc 06 §3.2).
    pub agent: Option<String>,
    /// Working directory for an external harness's `session/new`; default: theuth's cwd.
    pub cwd: Option<PathBuf>,
    /// Child model (`provider/model`); default `agent.subagents.model`, then `agent.model`.
    pub model: Option<String>,
    /// Child reasoning effort; default `agent.subagents.effort`, then `agent.effort`.
    pub effort: Option<String>,
    /// Risk ceiling for the child and its descendants (12 §5); `None` = no
    /// cap. Installed on the registry with [`SetCap`] and shown on the board.
    pub cap: Option<Risk>,
    /// theuth skills (by name) materialised into an external harness's cwd
    /// on top of the `always` ones (design doc 75 §4); empty for the rest.
    pub skills: Vec<String>,
    /// 139 §7.4: the `spawn_subagent` call's id — the `waits(child_result)`
    /// row's key; empty when no tool call spawned it (tests, internal).
    pub call_id: String,
    /// Opt-in from `spawn_subagent(progress: true)`: deliver every child turn
    /// end to the parent instead of suppressing interim turns until the final
    /// result (default `false`: quiet mode).
    pub progress: bool,
    /// `spawn_subagent(profile)`: profile names to stack for the child; `None` gives it the
    /// parent's own effective tools. Either way the child gets the parent's tools or fewer
    /// unless an owner override ([`crate::SubagentExceedState`]) allows more.
    pub profiles: Option<Vec<String>>,
}

/// Reply to [`Deliver`].
#[derive(Debug, kameo::Reply)]
pub struct Delivered {
    /// The durable receipt at acceptance.
    pub receipt: PeerReceipt,
    /// With `await_reply`: resolves once with the final receipt.
    pub reply: Option<oneshot::Receiver<PeerReceipt>>,
}

/// The identity block that leads a session's system prompt in theuth's place
/// (70 DESK-PROTOCOL): a roster agent's desk speaks as that agent, its work
/// sessions as "working for" it. `lineage` is the session first, then its
/// parent, grandparent, … to the root, so a child is placed without waiting
/// for any spawn event. `None`: the session is theuth's.
#[async_trait::async_trait]
pub trait IdentitySource: Send + Sync {
    /// The block for the session `lineage[0]`, or `None` when it is theuth's.
    async fn identity(&self, lineage: &[SessionId]) -> Option<String>;

    /// 183 §7.6, W-25: the exported agent `agent` (its bare roster name) as a contact's
    /// inbox runs it. `None`: no such agent (the inbox keeps theuth's persona).
    async fn inbox(&self, _agent: &str) -> Option<InboxPersona> {
        None
    }

    /// Whether person-typed turns in `agent`'s desk session may publish
    /// "What's next?" reply suggestions.
    fn desk_suggestions(&self, _agent: &str) -> bool {
        false
    }

    /// Whether `agent` is a valid roster agent (it may have no desk session yet).
    /// `agent:<name>` and the `peer:<name>` hint use it to tell "no live desk" from
    /// "no such agent".
    fn rostered(&self, _agent: &str) -> bool {
        false
    }
}

/// 183 §7.6: what a contact's inbox takes from the exported agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InboxPersona {
    /// The identity block (persona and charter; never the desk's journal or manual).
    /// `None`: theuth's own persona.
    pub identity: Option<String>,
    /// The agent's configured model; `None` = the default.
    pub model: Option<String>,
    /// The agent file's `tools:` ceiling; the inbox runs under the stricter of it and
    /// the contact's cap.
    pub tools: Option<Risk>,
}

/// `ask` → `()`: install the [`IdentitySource`]; installing again replaces it.
pub struct InstallIdentitySource(pub Arc<dyn IdentitySource>);

impl Message<InstallIdentitySource> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: InstallIdentitySource, _: &mut Context<Self, Self::Reply>) {
        self.identity = Some(m.0);
        // 186 review 2: the roster joined: full inboxes take their agents' live ceilings.
        self.refresh_full_inboxes().await;
    }
}

/// Decision returned by the roster's per-agent limit gate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LimitDecision {
    /// Allowed to proceed.
    Allow,
    /// Refused with a clear error message.
    Refuse(String),
}

/// Summary of one live (unfinished) subagent child session, passed to [`AgentLimitGate::check_spawn`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveChildInfo {
    /// Child session id.
    pub session: SessionId,
    /// Direct parent session id.
    pub parent: SessionId,
    /// Child peer name when known.
    pub name: Option<String>,
    /// Ancestry `[child, parent, ..., root]` used to attribute the child to its roster agent.
    pub lineage: Vec<SessionId>,
}

/// Engine-enforced per-agent limits hook installed by the roster plugin via [`InstallLimitGate`].
#[async_trait::async_trait]
pub trait AgentLimitGate: Send + Sync {
    /// Check before `spawn_subagent` creates a child of `parent`.
    /// `lineage` is `[parent, grandparent, …, root]`.
    /// `live_children` lists all currently live (unfinished) non-stream subagent child sessions
    /// on this engine (each carrying its `parent` and `lineage`, so the gate can enforce both
    /// per-session and agent-wide live-children caps).
    async fn check_spawn(
        &self,
        parent: SessionId,
        lineage: &[SessionId],
        live_children: &[LiveChildInfo],
    ) -> LimitDecision;

    /// Record the newly allocated child session id after a spawn is allowed, for breach evidence.
    fn record_spawned_child(&self, _lineage: &[SessionId], _child: SessionId) {}

    /// Record the child's spawn brief for flag-only spawn-loop detection (never refuses or pauses).
    fn record_spawn_brief(&self, _parent: SessionId, _lineage: &[SessionId], _brief: &str) {}

    /// Record a completed turn's tool summary and final reply for flag-only pacer detection
    /// (never refuses, pauses, or stops).
    fn record_completed_turn(
        &self,
        _session: SessionId,
        _lineage: &[SessionId],
        _is_subagent: bool,
        _tools: &[crate::TurnToolCall],
        _reply: &str,
    ) {
    }

    /// Check before a turn issues a provider model call for `session` (`lineage[0] == session`).
    async fn check_model_call(&self, session: SessionId, lineage: &[SessionId]) -> LimitDecision;

    /// Record settled token usage for a completed model call in `session` (`lineage[0] == session`).
    fn record_model_usage(&self, _session: SessionId, _lineage: &[SessionId], _tokens: u64) {}

    /// Record one completed tool call in `session` (`lineage[0] == session`), with a deterministic
    /// hash of the tool's JSON arguments and whether the tool returned an error.
    fn record_tool_result(
        &self,
        _session: SessionId,
        _lineage: &[SessionId],
        _tool_name: &str,
        _args_hash: u64,
        _is_error: bool,
    ) {
    }

    /// The roster agent of `lineage` (`[session, parent, …, root]`) whose file lets its
    /// sessions' subagents get broader tools than their parent (`subagents_exceed_parent`),
    /// or `None` (the default: no agent allows it).
    fn subagents_may_exceed(&self, _lineage: &[SessionId]) -> Option<String> {
        None
    }
}

/// `ask` → `Vec<LiveChildInfo>`: all currently live (unfinished) non-stream subagent child sessions
/// on this engine (each tagged with its direct `parent` and ancestry `lineage`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ListLiveChildren;

impl Message<ListLiveChildren> for Agents {
    type Reply = Vec<LiveChildInfo>;

    async fn handle(
        &mut self,
        _: ListLiveChildren,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.all_live_children_opt(None).await
    }
}

/// `ask` → `Vec<SessionId>`: `[session, parent, …, root]` from live sessions and the store.
#[derive(Clone, Copy, Debug)]
pub struct SessionLineage(pub SessionId);

impl Message<SessionLineage> for Agents {
    type Reply = Vec<SessionId>;

    async fn handle(
        &mut self,
        m: SessionLineage,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.lineage_of(m.0).await
    }
}

/// `ask` → `bool`: whether `session` currently has an in-flight native turn opened by a direct
/// owner-typed UI message (`Turn::user_opened`). Fails closed (`false`) when no turn is running,
/// the turn was opened by a wake/peer/schedule/channel/contact/harness input, or the session is
/// a subagent, stream, or external harness.
#[derive(Clone, Copy, Debug)]
pub struct IsDirectOwnerTurn(pub SessionId);

impl Message<IsDirectOwnerTurn> for Agents {
    type Reply = bool;

    async fn handle(
        &mut self,
        m: IsDirectOwnerTurn,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.sessions
            .get(&m.0)
            .and_then(|live| live.direct_owner_turn.as_ref())
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
    }
}

/// `ask` → `bool`: whether `session` (or any ancestor in its lineage) is a contact or A2A
/// inbox session, including full-share contact inboxes whose tool allowlist was cleared.
#[derive(Clone, Copy, Debug)]
pub struct IsContactSession(pub SessionId);

impl Message<IsContactSession> for Agents {
    type Reply = bool;

    async fn handle(
        &mut self,
        m: IsContactSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let lineage = self.lineage_of(m.0).await;
        for sid in lineage {
            if self.network.inboxes.contains(&sid) {
                return true;
            }
            if self
                .store
                .a2a_inbox_identity(sid)
                .await
                .ok()
                .flatten()
                .is_some()
            {
                return true;
            }
            if self.store.contact_inbox(sid).await.ok().flatten().is_some() {
                return true;
            }
        }
        false
    }
}

/// `ask` → `()`: install the [`AgentLimitGate`]; installing again replaces it.
pub struct InstallLimitGate(pub Arc<dyn AgentLimitGate>);

impl Message<InstallLimitGate> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: InstallLimitGate, _: &mut Context<Self, Self::Reply>) {
        *self.limit_gate.write() = Some(m.0);
    }
}

/// `ask` → `Option<String>`: the session's identity block ([`IdentitySource`]
/// over its lineage); `None` for a session of theuth's.
#[derive(Clone, Copy, Debug)]
pub struct Identity {
    /// Session.
    pub session: SessionId,
}

impl Message<Identity> for Agents {
    type Reply = Option<String>;

    async fn handle(&mut self, m: Identity, _: &mut Context<Self, Self::Reply>) -> Option<String> {
        self.identity_of(m.session).await
    }
}

/// `ask` → [`crate::frame::ChildDefaults`]: the model and effort a native child
/// of `session` starts on when `spawn_subagent` omits `model` and `effort`,
/// resolved through the same path as child creation (design 148 E2, 194).
#[derive(Clone, Copy, Debug)]
pub struct ResolveChildDefaults {
    /// Parent session (`None` = non-desk global defaults).
    pub session: Option<SessionId>,
}

impl Message<ResolveChildDefaults> for Agents {
    type Reply = crate::frame::ChildDefaults;

    async fn handle(
        &mut self,
        m: ResolveChildDefaults,
        _: &mut Context<Self, Self::Reply>,
    ) -> crate::frame::ChildDefaults {
        self.resolve_child_defaults_for(m.session).await
    }
}

#[cfg(all(test, not(target_os = "ios")))]
#[test]
fn mcp_shim_only_passes_allow_flags_when_non_empty() {
    use agent_client_protocol::v1::schema::McpServer;
    let id = SessionId::new();
    let dir = Path::new("/tmp/theuth-test-data");

    let McpServer::Stdio(plain) = mcp_shim(dir, id, &[]).unwrap() else {
        panic!("expected stdio");
    };
    assert!(
        !plain.args.iter().any(|a| a == "--allow"),
        "{:?}",
        plain.args
    );

    let allow = vec![
        "knowledge_*".to_owned(),
        "  ".to_owned(),
        "task_*".to_owned(),
    ];
    let McpServer::Stdio(with_allow) = mcp_shim(dir, id, &allow).unwrap() else {
        panic!("expected stdio");
    };
    assert_eq!(
        &with_allow.args[with_allow.args.len() - 4..],
        &["--allow", "knowledge_*", "--allow", "task_*"]
    );
}

/// The `<child_stalled>` wrapper (155 §4.1): the parent's wake for a child
/// whose activity monitor fired; `last` only when non-empty; `body` is the
/// one sentence of guidance.
pub(crate) fn child_stalled(
    name: &str,
    session: SessionId,
    phase: crate::activity::StallPhase,
    quiet_secs: u64,
    last: &str,
    body: &str,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    let last = if last.is_empty() {
        String::new()
    } else {
        format!(" last=\"{}\"", attr(last))
    };
    format!(
        "<child_stalled child=\"{}\" session=\"{session}\" phase=\"{}\" quiet_secs=\"{quiet_secs}\"{last} at=\"{}\">\n{body}\n</child_stalled>",
        attr(name),
        phase.as_str(),
        clock::hhmm(now)
    )
}
