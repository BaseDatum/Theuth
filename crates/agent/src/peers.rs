//! Peer tools (design docs 01 §2.4, 50 §5): `spawn_subagent` returns
//! immediately; `send_message` routes a bounded body to a peer address and
//! returns a durable [`PeerReceipt`]; `discover_peers` is the permitted
//! directory; `peer_message` is the caller's own record of one exchange;
//! `list_models` shows what a parent may pick for a child.
//!
//! The registry gates `discover_peers`/`send_message`/`spawn_subagent` on
//! the agent-owned [`crate::communication::SharedPolicy`] (50 §2.2) and runs
//! their bodies under [`tools::communication::scope`]; `send_message` hands
//! the generation token it was admitted under to [`Deliver`], so an off→on
//! between approval and dispatch cannot revive it (50 §8).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use kameo::actor::ActorRef;
use kameo::error::SendError;
use models::{Catalog, Resolved};
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::communication::{Disabled, refused};
use tools::{Risk, Tool, ToolCx, ToolOutput, ToolSpec};
use uuid::Uuid;

use crate::frame::{ChildDefaultSource, ChildDefaults};

use crate::activity::{
    DropPeerMessageWait, GetPeerWord, ParsedWaitPeerUntil, PeerMessageWaitOutcome,
    PeerMessageWaitResult, PeerStateWord, PeerWaitRegistered, ReleaseWaitedMessage,
    WAIT_PEER_DEFAULT_TIMEOUT_SECS, WAIT_PEER_MAX_TIMEOUT_SECS, WaitPeer, WaitPeerMessage,
    parse_wait_peer_until, resolve_blocking_timeout,
};
use crate::communication::{
    DISCOVER_DEFAULT_LIMIT, DISCOVER_MAX_LIMIT, GetPeerMessage, ListPeers, PeerMessageState,
    PeerReceipt, PeerRecord,
};
use crate::supervisor::{
    Deliver, DropWait, Resolve, SpawnChild, StopChild, StopChildReceipt, StopChildStatus,
};
use crate::{AGENT_ACTOR, AgentConfig, Agents, ListModels};

fn default_progress() -> bool {
    false
}

/// Arguments for [`SpawnSubagentTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SpawnSubagentArgs {
    /// Complete, self-contained instructions; the subagent sees nothing of this conversation.
    pub task: String,
    /// Stable peer name (used to address it with send_message); generated when omitted.
    #[serde(default)]
    pub name: Option<String>,
    /// Short human-readable role name (≤ 3 words, e.g. "Build fixer", "Migration writer") shown in the inbox; generated from the brief when omitted.
    #[serde(default)]
    pub role: Option<String>,
    /// An external harness from ~/.theuth/acp/agents.yaml, a node (another machine running theuth), or `<harness>@<node>` (that node's own external harness); default: a theuth subagent.
    #[serde(default)]
    pub agent: Option<String>,
    /// Absolute working directory for an external harness; default: theuth's cwd.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Model as `provider/model` (see list_models); default: the user's subagent default (named in your system prompt when set), else the default model for new sessions; pass one only when the user asks for it. On a node it is resolved there; an external harness switches to it when it offers a model option.
    #[serde(default)]
    pub model: Option<String>,
    /// Reasoning effort: low|medium|high|off|default or a token budget; default: the configured one. On an external harness it is applied when the harness offers that effort value (e.g. omp: low|medium|high|xhigh|max; opencode: the model's variants), else the harness keeps its default.
    #[serde(default)]
    pub effort: Option<String>,
    /// Risk ceiling: read_only | mutating | destructive (default: no ceiling). The child and its descendants only see and may only run tools at or below this risk — enforced for theuth children here and on a node; an external harness only reads it as a first line of its brief.
    #[serde(default)]
    pub tools: Option<String>,
    /// Skills from ~/.theuth/skills (by name) written into an external harness's cwd for it to load, on top of the `always` ones; removed when it stops. Only for an external harness — a theuth subagent has `load_skill()`.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Deliver every interim child turn-end as a `<message>` (default: false — only the final result, explicit `await_reply` messages, and errors wake you; interim turn-ends stay in the child's transcript and are summarised on the final message; pass `progress: true` to receive every interim turn-end).
    #[serde(default = "default_progress")]
    pub progress: bool,
    /// Tool profile for the subagent: a profile name, or a list of names to stack (profiles_list shows them). Default: your own tools. The child gets this profile intersected with your own tools (and `tools` with your ceiling) — never more than you have unless the owner allows it; the result names what was dropped. An external harness gets it on the theuth tools it reaches through theuth's MCP server; another engine (a node) does not take it.
    #[serde(default)]
    pub profile: Option<ProfileArg>,
}

/// `spawn_subagent.profile`: one profile name or several to stack.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ProfileArg {
    /// One profile.
    One(String),
    /// Several profiles, stacked (the most permissive state per group).
    Many(Vec<String>),
}

impl ProfileArg {
    /// The names, trimmed, empty ones dropped.
    fn names(self) -> Vec<String> {
        let v = match self {
            Self::One(s) => vec![s],
            Self::Many(v) => v,
        };
        v.into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    }
}

/// Registered nodes (32 §6.5): name → (`describe` line, dialer). Written by
/// `Agents` on `RegisterNode`/`UnregisterNode`, read live by the tool
/// description, so the model sees a node the moment it is registered.
#[cfg(not(target_os = "ios"))]
pub(crate) type Nodes = Arc<RwLock<BTreeMap<String, (String, Arc<dyn acp::Dialer>)>>>;

/// Registered node descriptions (on iOS ACP remote dialers are disabled).
#[cfg(target_os = "ios")]
pub(crate) type Nodes = Arc<RwLock<BTreeMap<String, String>>>;

/// Single source of truth for resolving a native child's `(model, effort)` and
/// the provenance of the defaults (design 148 E2, 194, F6).
///
/// Used by:
/// - `Agents::session` when launching a native child (`pick` from `SpawnChild`),
/// - `Agents::resolve_child_defaults` for the system prompt (`Session::rebase`, `ShowPrompt`),
/// - [`ChildDefaultsView::resolve`] for [`SpawnSubagentTool::spec_for_session`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_child_model_and_effort(
    is_desk: bool,
    desk_model: Option<&str>,
    desk_effort: Option<&str>,
    subagent_model: Option<&str>,
    subagent_effort: Option<&str>,
    default_model: &str,
    default_effort: Option<&str>,
    pick: (Option<&str>, Option<&str>),
    catalog: &Catalog,
    configured: &(dyn Fn(&str) -> bool + Send + Sync),
) -> ((Resolved, Option<String>), Option<String>, ChildDefaults) {
    let (raw_model, model_source) = if let Some(m) = pick.0 {
        (m.to_owned(), ChildDefaultSource::SessionDefault)
    } else if let Some(m) = desk_model {
        (m.to_owned(), ChildDefaultSource::Desk)
    } else if let Some(m) = subagent_model {
        (m.to_owned(), ChildDefaultSource::Subagent)
    } else {
        (default_model.to_owned(), ChildDefaultSource::SessionDefault)
    };

    let (raw_effort, raw_effort_source) = if let Some(e) = pick.1 {
        (Some(e.to_owned()), None)
    } else if let Some(e) = desk_effort {
        (Some(e.to_owned()), Some(ChildDefaultSource::Desk))
    } else if let Some(e) = subagent_effort {
        (Some(e.to_owned()), Some(ChildDefaultSource::Subagent))
    } else if let Some(e) = default_effort {
        (Some(e.to_owned()), Some(ChildDefaultSource::SessionDefault))
    } else {
        (None, None)
    };

    let resolved = match catalog.resolve(&raw_model, configured) {
        Ok(r) => (r, None),
        Err(e) => (
            Resolved {
                id: raw_model.clone(),
                genai: raw_model,
                provider: None,
                model: None,
            },
            Some(e),
        ),
    };

    // 148 R1 F6: an inherited default effort (not an explicit pick) that the
    // chosen model does not take would 400 the first call: drop it, as
    // `set_model` does for an in-session switch.
    let effort = raw_effort.filter(|e| {
        pick.1.is_some()
            || resolved
                .0
                .model
                .as_ref()
                .is_none_or(|m| m.validate_effort(e).is_ok())
    });
    let effort_source = effort.as_ref().and(raw_effort_source);
    let defaults = ChildDefaults {
        is_desk,
        model: resolved.0.id.clone(),
        model_source,
        effort: effort.clone(),
        effort_source,
    };
    (resolved, effort, defaults)
}

struct ChildDefaultsSnapshot {
    desk_models: HashMap<SessionId, Option<String>>,
    desk_efforts: HashMap<SessionId, String>,
    stream_owners: HashMap<SessionId, SessionId>,
    default_model: String,
    default_effort: Option<String>,
    catalog: Arc<Catalog>,
    configured: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

/// Live read-only handle shared between `Agents` and [`SpawnSubagentTool`] so
/// `ToolRegistry::handle(ListTools(session))` resolves the exact same child
/// defaults as `Agents::session` without actor-to-actor round-trips.
pub struct ChildDefaultsView {
    subagent_model: Arc<RwLock<Option<Resolved>>>,
    subagent_effort: Arc<RwLock<Option<String>>>,
    snapshot: RwLock<ChildDefaultsSnapshot>,
}

impl ChildDefaultsView {
    pub(crate) fn new(
        subagent_model: Arc<RwLock<Option<Resolved>>>,
        subagent_effort: Arc<RwLock<Option<String>>>,
        default_model: String,
        default_effort: Option<String>,
        catalog: Arc<Catalog>,
        configured: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) -> Self {
        Self {
            subagent_model,
            subagent_effort,
            snapshot: RwLock::new(ChildDefaultsSnapshot {
                desk_models: HashMap::new(),
                desk_efforts: HashMap::new(),
                stream_owners: HashMap::new(),
                default_model,
                default_effort,
                catalog,
                configured,
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync(
        &self,
        desk_models: &HashMap<SessionId, Option<String>>,
        desk_efforts: &HashMap<SessionId, String>,
        stream_owners: &HashMap<SessionId, SessionId>,
        default_model: &str,
        default_effort: Option<&str>,
        catalog: &Arc<Catalog>,
        configured: &Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) {
        let mut s = self.snapshot.write().unwrap_or_else(|p| p.into_inner());
        s.desk_models = desk_models.clone();
        s.desk_efforts = desk_efforts.clone();
        s.stream_owners = stream_owners.clone();
        s.default_model = default_model.to_owned();
        s.default_effort = default_effort.map(str::to_owned);
        s.catalog = catalog.clone();
        s.configured = configured.clone();
    }

    /// Resolve the child defaults for `session` using the exact same resolver as
    /// `Agents::session`.
    pub(crate) fn resolve(&self, session: Option<SessionId>) -> ChildDefaults {
        let sub_model = self
            .subagent_model
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|r| r.id.clone());
        let sub_effort = self
            .subagent_effort
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let s = self.snapshot.read().unwrap_or_else(|p| p.into_inner());
        let subject = session.map(|id| s.stream_owners.get(&id).copied().unwrap_or(id));
        let desk_entry = subject.and_then(|id| s.desk_models.get(&id));
        let is_desk = desk_entry.is_some();
        let desk_model = desk_entry.and_then(|m| m.as_deref());
        let desk_effort = subject
            .and_then(|id| s.desk_efforts.get(&id))
            .map(String::as_str);
        resolve_child_model_and_effort(
            is_desk,
            desk_model,
            desk_effort,
            sub_model.as_deref(),
            sub_effort.as_deref(),
            &s.default_model,
            s.default_effort.as_deref(),
            (None, None),
            &s.catalog,
            &*s.configured,
        )
        .2
    }
}

const SPAWN_DEFAULTS_START: &str = "For a theuth subagent, ";
const SPAWN_DEFAULTS_END: &str = " `tools: read_only`";

/// Rewrite a `spawn_subagent` [`ToolSpec`]'s description and `model`/`effort`
/// schema descriptions to reflect `defaults` (idempotent).
pub(crate) fn apply_child_defaults_to_spec(spec: &mut ToolSpec, defaults: &ChildDefaults) {
    let sentence = ChildDefaults::spawn_tool_sentence(Some(defaults));
    if let Some(start) = spec.description.find(SPAWN_DEFAULTS_START)
        && let Some(rel_end) = spec.description[start..].find(SPAWN_DEFAULTS_END)
    {
        let end = start + rel_end;
        spec.description.replace_range(start..end, &sentence);
    }
    if let Some(props) = spec
        .schema
        .get_mut("properties")
        .and_then(|p| p.as_object_mut())
    {
        if let Some(desc) = defaults.spawn_model_arg_description()
            && let Some(model_prop) = props.get_mut("model").and_then(|v| v.as_object_mut())
        {
            model_prop.insert("description".to_owned(), serde_json::Value::String(desc));
        }
        if let Some(desc) = defaults.spawn_effort_arg_description()
            && let Some(effort_prop) = props.get_mut("effort").and_then(|v| v.as_object_mut())
        {
            effort_prop.insert("description".to_owned(), serde_json::Value::String(desc));
        }
    }
}

/// Non-blocking delegation to a child session.
pub struct SpawnSubagentTool {
    /// For `acp/agents.yaml`: the harness names the description offers.
    pub data_dir: PathBuf,
    /// The nodes the description offers.
    pub nodes: Nodes,
    /// Live child-default resolver shared with `Agents` (148 E2).
    pub child_defaults: Option<Arc<ChildDefaultsView>>,
}

/// The configured harnesses, empty (and logged) when the file is unreadable.
#[cfg(not(target_os = "ios"))]
fn harnesses(data_dir: &std::path::Path) -> BTreeMap<String, acp::Entry> {
    acp::load(data_dir).unwrap_or_else(|e| {
        tracing::warn!("acp/agents.yaml: {e:#}");
        Default::default()
    })
}

/// A snapshot of the registered nodes' `describe` lines, by name.
#[cfg(not(target_os = "ios"))]
pub(crate) fn node_lines(nodes: &Nodes) -> BTreeMap<String, String> {
    nodes
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .map(|(n, (d, _))| (n.clone(), d.clone()))
        .collect()
}

/// A snapshot of the registered nodes' `describe` lines, by name.
#[cfg(target_os = "ios")]
pub(crate) fn node_lines(nodes: &Nodes) -> BTreeMap<String, String> {
    nodes.read().unwrap_or_else(|p| p.into_inner()).clone()
}

/// The tool description's node line (32 §7, 67 §8); empty with no nodes.
pub(crate) fn describe_nodes(nodes: &BTreeMap<String, String>) -> String {
    if nodes.is_empty() {
        return String::new();
    }
    let items: Vec<String> = nodes.iter().map(|(n, d)| format!("{n} — {d}")).collect();
    format!(
        "Nodes (theuth on other machines, same tools, their own cwd and credentials; `agent: \"<harness>@<node>\"` runs that node's own external harness, e.g. `omp@{}`): {}",
        nodes.keys().next().map_or("build-A", String::as_str),
        items.join("; ")
    )
}

/// [`acp::unknown`] plus the registered node names, when there are any.
#[cfg(not(target_os = "ios"))]
pub(crate) fn unknown(
    name: &str,
    entries: &BTreeMap<String, acp::Entry>,
    nodes: &BTreeMap<String, String>,
) -> String {
    let mut s = acp::unknown(name, entries);
    if !nodes.is_empty() {
        let names: Vec<&str> = nodes.keys().map(String::as_str).collect();
        s.push_str("; nodes: ");
        s.push_str(&names.join(", "));
    }
    s
}

/// `agent` as `[<harness>@]<engine>` (67 §8): `"build-A"` → `(None,
/// "build-A")`, a node or a local harness by that name; `"omp@build-A"` →
/// `(Some("omp"), "build-A")`, the node's own harness `omp`. Empty parts and
/// a second `@` are the error the model reads.
pub(crate) fn parse_agent(s: &str) -> Result<(Option<&str>, &str), String> {
    let bad = || format!("`agent`: `{s}` is not `<name>` or `<harness>@<node>`");
    match s.rsplit_once('@') {
        None if s.is_empty() => Err(bad()),
        None => Ok((None, s)),
        Some((h, e)) if h.is_empty() || e.is_empty() || h.contains('@') => Err(bad()),
        Some((h, e)) => Ok((Some(h), e)),
    }
}

/// The registered node `engine` names (67 §8): by name, else the one node
/// whose mesh id starts with it (`acp::Dialer::engine_id`; a 32 node has
/// none). Two id matches are no match.
#[cfg(not(target_os = "ios"))]
pub(crate) fn resolve_node(nodes: &Nodes, engine: &str) -> Option<String> {
    let nodes = nodes.read().unwrap_or_else(|p| p.into_inner());
    if nodes.contains_key(engine) {
        return Some(engine.to_owned());
    }
    let mut hits = nodes
        .iter()
        .filter(|(_, (_, d))| d.engine_id().is_some_and(|id| id.starts_with(engine)))
        .map(|(n, _)| n.clone());
    match (hits.next(), hits.next()) {
        (Some(one), None) => Some(one),
        _ => None,
    }
}

/// Resolve a registered node by name on iOS.
#[cfg(target_os = "ios")]
pub(crate) fn resolve_node(nodes: &Nodes, engine: &str) -> Option<String> {
    let nodes = nodes.read().unwrap_or_else(|p| p.into_inner());
    nodes.contains_key(engine).then(|| engine.to_owned())
}

/// `agent` with its engine part replaced by the registered node name
/// ([`resolve_node`]); unchanged when it names no node (a local harness).
/// `None`: the engine is *this* one (its `mesh.name`, hostname by default, as
/// the mesh's peers and a task's `where` name it) and no node — a local child,
/// native or the named local harness (`omp@<this engine>` → `omp`).
pub(crate) fn canonical_agent(nodes: &Nodes, agent: &str) -> Option<String> {
    match parse_agent(agent) {
        Ok((harness, engine)) => match (harness, resolve_node(nodes, engine)) {
            (Some(h), Some(node)) => Some(format!("{h}@{node}")),
            (None, Some(node)) => Some(node),
            (h, None) if engine == mesh::self_name() => h.map(str::to_owned),
            (_, None) => Some(agent.to_owned()),
        },
        Err(_) => Some(agent.to_owned()),
    }
}

/// The supervisor, or the text the model reads when it is not running.
pub(crate) fn supervisor() -> Result<ActorRef<Agents>, &'static str> {
    ActorRef::<Agents>::lookup(AGENT_ACTOR)
        .ok()
        .flatten()
        .ok_or("agent supervisor not running")
}

/// `tools` as a requested [`Risk`] ceiling: `None` when absent; an unknown
/// value is the error the model reads. An explicit `destructive` stays
/// `Some(Destructive)` (asked for no cap) so the spawn can tell it from no
/// request when it meets the parent's ceiling; the spawn stores it as no cap.
fn cap_of(args: &SpawnSubagentArgs) -> Result<Option<Risk>, String> {
    let Some(tools) = &args.tools else {
        return Ok(None);
    };
    tools.parse().map(Some).map_err(|e| format!("`tools`: {e}"))
}

#[async_trait::async_trait]
impl Tool for SpawnSubagentTool {
    const NAME: &'static str = "spawn_subagent";
    const RISK: Risk = Risk::ReadOnly;
    const DIRECT: bool = true;
    type Args = SpawnSubagentArgs;

    /// Returns at once; its result is a `<message>` (145 §0.4).
    fn promotable(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        let mut s = String::from(
            "Delegate a complete, self-contained task to a subagent running in its own session while you continue. \
             Returns immediately with its name and address; its result arrives later as a <message from=\"session:<id>\"> input when it finishes (when communication is on) — interim turn ends aren't delivered unless `progress: true` (quiet mode is the default: only the final result, explicit `await_reply` messages, and errors wake you), so do not poll. \
             Several calls in one message run concurrently. Message it with send_message. \
             For a theuth subagent, omit `model` and `effort`: the user's subagent defaults apply. Set them only when the user asks for a specific model or effort. \
             `tools: read_only` (or `mutating`) caps what the subagent and its descendants may run at that risk (`destructive` = no cap); an investigation that must not change anything gets `read_only`. \
             `profile` picks the subagent's tool profile (default: your own tools); a subagent never gets more tools or a higher ceiling than you unless the owner allows it, and the result names anything dropped. \
             A child that will compile, run a large test suite or otherwise load the machine gets the resource rules you are under in its brief - lock or job cap, scope, target directory - because an external harness cannot discover peers (see Guidance: Share the machine).",
        );
        #[cfg(not(target_os = "ios"))]
        {
            let line = acp::describe(&harnesses(&self.data_dir));
            if !line.is_empty() {
                s.push(' ');
                s.push_str(&line);
            }
        }
        let line = describe_nodes(&node_lines(&self.nodes));
        if !line.is_empty() {
            s.push(' ');
            s.push_str(&line);
        }
        s
    }

    fn spec_for_session(&self, session: Option<SessionId>) -> ToolSpec {
        let mut spec = ToolSpec {
            name: Self::NAME.to_string(),
            description: self.description(),
            schema: serde_json::to_value(schemars::schema_for!(Self::Args)).unwrap_or_default(),
            risk: Self::RISK,
            direct: Self::DIRECT,
            returns: Self::RETURNS.to_owned(),
        };
        if let Some(view) = &self.child_defaults {
            let defaults = view.resolve(session);
            apply_child_defaults_to_spec(&mut spec, &defaults);
        }
        spec
    }

    async fn call(&self, args: SpawnSubagentArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let agents = match supervisor() {
            Ok(a) => a,
            Err(out) => return Ok(ToolOutput::err(out)),
        };
        let cap = match cap_of(&args) {
            Ok(c) => c,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let agent = args.agent.and_then(|a| canonical_agent(&self.nodes, &a));
        if let Some(agent) = &agent {
            #[cfg(target_os = "ios")]
            {
                return Ok(ToolOutput::err(format!(
                    "external agent `{agent}` is not supported on iOS; omit `agent` to spawn a native theuth subagent"
                )));
            }
            #[cfg(not(target_os = "ios"))]
            {
                let known = harnesses(&self.data_dir);
                let nodes = node_lines(&self.nodes);
                let (harness, engine) = match parse_agent(agent) {
                    Ok(p) => p,
                    Err(e) => return Ok(ToolOutput::err(e)),
                };
                // A remote harness is checked on its node; the node must be one of ours.
                let ok = match harness {
                    Some(_) => nodes.contains_key(engine),
                    None => known.contains_key(engine) || nodes.contains_key(engine),
                };
                if !ok {
                    return Ok(ToolOutput::err(unknown(engine, &known, &nodes)));
                }
            }
        }
        if agent.is_none() && !args.skills.is_empty() {
            return Ok(ToolOutput::err(
                "`skills` is for an external harness; a theuth subagent loads skills itself with load_skill",
            ));
        }
        Ok(
            match agents
                .ask(SpawnChild {
                    parent: cx.session,
                    name: args.name,
                    role: args.role,
                    task: args.task,
                    agent,
                    cwd: args.cwd,
                    model: args.model,
                    effort: args.effort,
                    cap,
                    skills: args.skills,
                    call_id: cx.call_id.clone(),
                    progress: args.progress,
                    profiles: args.profile.map(ProfileArg::names),
                })
                .await
            {
                Ok((name, id, notice)) => ToolOutput::ok(format!(
                    "Spawned `{name}` (session:{id}). Its result will arrive as a <message from=\"session:{id}\"> when it finishes; message it with send_message to `{name}` or `session:{id}`.{}",
                    notice.map_or(String::new(), |q| format!("\n{q}"))
                )),
                Err(SendError::HandlerError(e)) => ToolOutput::err(e),
                Err(e) => ToolOutput::err(format!("agent supervisor: {e}")),
            },
        )
    }
}

/// Most recipients one `send_message` call fans out to (62 §0.8).
pub const SEND_MAX_RECIPIENTS: usize = 16;

/// `send_message.to` (62 §0.8): one address or a list of up to
/// [`SEND_MAX_RECIPIENTS`], each a canonical address from discover_peers
/// (`session:<uuid>` or `peer:<name>`), `agent:<name>`, `parent`, or one of your subagents' names.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Recipients {
    /// One address.
    One(String),
    /// Several addresses (max 16); the same message reaches each, one receipt per recipient.
    Many(Vec<String>),
}

/// Arguments for [`SendMessageTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SendMessageArgs {
    /// One canonical address from discover_peers (`session:<uuid>` or `peer:<name>`), `agent:<name>` (a roster agent's local desk), `parent`, or one of your subagents' names — or a list of up to 16 of them (one receipt per recipient).
    pub to: Recipients,
    /// Body; at most 32 KiB.
    pub message: String,
    /// Block until the addressee answers with reply_to = this message's id (bounded by a timeout).
    #[serde(default)]
    pub await_reply: bool,
    /// Id of the `<message>` you are answering; the exact message id, never a name.
    #[serde(default)]
    pub reply_to: Option<Uuid>,
    /// Your idempotency key: repeating a call with the same request_id, addressee and body returns the original receipt instead of sending again.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Absolute paths of local files to send with this message, any type. To a contact: each
    /// at most 5 GB, saved on the receiver's disk, not put into its context. To a remote A2A
    /// agent: sent inline, only if the whole message stays within 64 KiB.
    #[serde(default)]
    pub files: Vec<PathBuf>,
}

/// Symmetric peer messaging.
pub struct SendMessageTool {
    /// For `reply_timeout_secs`.
    pub cfg: Arc<AgentConfig>,
}

/// The recipient list as sent: `to` order, duplicates dropped, never empty
/// or over [`SEND_MAX_RECIPIENTS`].
fn recipients(to: Recipients) -> Result<Vec<String>, String> {
    let mut v = match to {
        Recipients::One(s) => vec![s],
        Recipients::Many(v) => v,
    };
    let mut seen = HashSet::new();
    v.retain(|a| seen.insert(a.clone()));
    if v.is_empty() {
        return Err("`to` names no recipient".into());
    }
    if v.len() > SEND_MAX_RECIPIENTS {
        return Err(format!(
            "`to` names {} recipients; at most {SEND_MAX_RECIPIENTS} per call",
            v.len()
        ));
    }
    Ok(v)
}

/// A refusal before anything was accepted, in receipt shape so the output
/// keeps one row per recipient. The nil id marks "never minted".
fn failed(to: String, error: String) -> PeerReceipt {
    PeerReceipt {
        id: Uuid::nil(),
        to,
        state: PeerMessageState::Failed,
        reply_to: None,
        reply: None,
        task_id: None,
        error: Some(error),
        answered_by: None,
    }
}

/// 183 F7: how long `send_message` waits for a remote peer's first answer to a send.
const FIRST_ANSWER: Duration = Duration::from_secs(5);

/// 183 F7: `r` as the remote first answered it (held, failed, or taken as a task), polled
/// for at most [`FIRST_ANSWER`]; unchanged when it says nothing in that time. ponytail: a
/// 100 ms poll of the store; a oneshot from the outcome handler if sends ever fan out wide.
async fn first_answer(agents: &ActorRef<Agents>, session: runtime::SessionId, r: &mut PeerReceipt) {
    let deadline = tokio::time::Instant::now() + FIRST_ANSWER;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let Ok(rec) = agents.ask(GetPeerMessage { session, id: r.id }).await else {
            return;
        };
        if rec.receipt.state != PeerMessageState::Accepted || rec.receipt.task_id.is_some() {
            r.state = rec.receipt.state;
            r.error = rec.receipt.error;
            r.task_id = rec.receipt.task_id;
            return;
        }
    }
}

/// `<address> <state> id=<uuid>[ task=<…>][ error=<…>]`, always one physical line: remote
/// text in `task=`/`error=` has its line breaks turned into spaces, so it cannot forge a
/// receipt line (183: the transcript's send card parses this grammar).
fn receipt_line(r: &PeerReceipt) -> String {
    // Every line break a reader may honour: \r, \n, U+2028 and U+2029 (a failed row's address
    // is the text the model wrote, so it goes through the same).
    let one = |s: &str| s.replace(['\r', '\n', '\u{2028}', '\u{2029}'], " ");
    let mut s = format!("{} {} id={}", one(&r.to), r.state.as_str(), r.id);
    if let Some(t) = &r.task_id {
        s.push_str(&format!(" task={}", one(t)));
    }
    if let Some(e) = &r.error {
        s.push_str(&format!(" error={}", one(e)));
    }
    s
}

/// Every receipt line first, in order, then one `reply id=<uuid>:` block per receipt that
/// has a reply (its text up to the next such header or the end); `structured =
/// {"receipts": [...]}` always a list; `is_error` only when every recipient failed.
pub(crate) fn receipts_output(receipts: &[PeerReceipt]) -> ToolOutput {
    let mut lines: Vec<String> = receipts.iter().map(receipt_line).collect();
    for r in receipts {
        if let Some(reply) = &r.reply {
            lines.push(format!("reply id={}:", r.id));
            lines.push(reply.clone());
        }
    }
    let text = lines.join("\n");
    let mut out = if receipts.iter().all(|r| r.state == PeerMessageState::Failed) {
        ToolOutput::err(text)
    } else {
        ToolOutput::ok(text)
    };
    out.structured = Some(serde_json::json!({ "receipts": receipts }));
    out
}

#[async_trait::async_trait]
impl Tool for SendMessageTool {
    const NAME: &'static str = "send_message";
    const RISK: Risk = Risk::Mutating;
    const DIRECT: bool = true;
    const RETURNS: &'static str = "dict";
    type Args = SendMessageArgs;

    /// An explicit wait is the caller's (145 §0.4).
    fn promotable(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        let reply_timeout = self.cfg.subagents.reply_timeout_secs;
        let reply_cap = if reply_timeout == crate::SubagentsConfig::default().reply_timeout_secs {
            format!("{reply_timeout} s by default")
        } else {
            format!("{reply_timeout} s")
        };
        format!(
            "Send one message to one or more peers. `to`: one canonical address from `discover_peers()` (python; `session:<uuid>`, \
             `peer:<name>`), `agent:<name>` (the local desk of a roster agent, e.g. `agent:eng-lead`; `peer:<name>` is only for \
             external A2A peers), `parent` if you are a subagent, or one of your subagents by name — or a list of up to \
             {SEND_MAX_RECIPIENTS} such addresses (every address must resolve or nothing is sent). A contact (tag `contact`): \
             `peer:<contact>` reaches the contact's first shared chat (name order); `peer:<contact>/<export>` reaches a \
             named one — discover_peers lists one such row per chat or agent the contact shares with you; \
             `peer:<contact>/~inbox` drops a message and files into the contact owner's Inbox with no shared chat (any \
             contact, nothing shared needed; it reads `consumed` once there, and no answer comes back here); the first \
             message to an export set to Ask first is held until its owner presses Allow, then delivered automatically: \
             do not resend (its receipt reads `held`). A contact talks like a mesh peer: answer its <message> with \
             send_message(to=its from, reply_to=its id), as often as you like. Returns one receipt \
             per recipient (`structured.receipts`, always a list): `accepted` means committed to their intake, not read. \
             With await_reply=true you block until each answers with reply_to set to its message's id, capped at \
             `agent.subagents.reply_timeout_secs` ({reply_cap}; unanswered messages are not recalled). \
             Ending the turn is the preferred way to wait for a child: its final message wakes the session. \
             Use this only for the rare in-turn case. When answering a <message> with \
             reply_expected=\"true\", set reply_to to its id. `peer_message()` (python) shows a message's current state. \
             `files`: absolute paths of local files, any type. To a contact: each at most 5 GB; the contact's \
             theuth saves each on its disk (never into its agent's context) and its chat gets a notice once each \
             is saved or fails. To a remote A2A agent (not a contact): sent inline inside the message, only when \
             the whole message stays within 64 KiB; anything larger fails before sending (`<peer> takes files only \
             inside the message, and <name> (<size> bytes) does not fit in 64 KiB`) and nothing is uploaded \
             anywhere. `message` may be empty when files go. Theuth's own secret state is never sent. \
             `structured.files` lists the offers; each lives 7 days."
        )
    }

    async fn call(&self, args: SendMessageArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        // The admission the registry dispatched this body under (50 §8): no
        // admission means a bypassed gate, and a revoked one is refused here
        // instead of re-reading the switch.
        let Some(admitted) = tools::communication::current() else {
            return Ok(refused(Self::NAME, Disabled::Uninstalled));
        };
        if !admitted.live() {
            return Ok(refused(Self::NAME, Disabled::Revoked));
        }
        let agents = match supervisor() {
            Ok(a) => a,
            Err(out) => return Ok(ToolOutput::err(out)),
        };
        let to = match recipients(args.to) {
            Ok(v) => v,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let resolved = match agents
            .ask(Resolve {
                from: cx.session,
                to: to.clone(),
            })
            .await
        {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(format!("agent supervisor: {e}"))),
        };
        // A partial fan-out is the surprising outcome (62 §3.5): one bad
        // address among several means nothing is sent; the model resends
        // the good subset.
        if to.len() > 1 && resolved.iter().any(Result::is_err) {
            let rows: Vec<PeerReceipt> = to
                .into_iter()
                .zip(resolved)
                .map(|(a, r)| match r {
                    Ok(c) => failed(c, "not sent: another address failed".into()),
                    Err(e) => failed(a, e),
                })
                .collect();
            return Ok(receipts_output(&rows));
        }
        // Two spellings of one peer (`kid`, `session:<its id>`) send once.
        let mut canonical: Vec<String> = Vec::with_capacity(to.len());
        for r in resolved {
            match r {
                Ok(c) if !canonical.contains(&c) => canonical.push(c),
                Ok(_) => {}
                Err(e) => return Ok(ToolOutput::err(e)),
            }
        }
        // 199: contacts, and (199-E3) HTTP peers when the files fit inline; every file
        // through the egress gate once (its errors are the design's texts), cloned and hashed
        // once, then offered per recipient. Nothing is sent when that fails.
        let staged = match args.files.is_empty() {
            true => None,
            false => match crate::communication::files::send::stage(
                &agents,
                cx.session,
                &canonical,
                &args.files,
                args.request_id.as_deref(),
                &args.message,
            )
            .await
            {
                Ok(s) => Some(s),
                Err(e) => return Ok(ToolOutput::err(e)),
            },
        };
        let mut receipts = Vec::with_capacity(canonical.len());
        let mut waits = Vec::with_capacity(canonical.len());
        for (n, c) in canonical.into_iter().enumerate() {
            let request_id = match &staged {
                Some(s) => Some(s.request_ids[n].clone()),
                None => args.request_id.clone(),
            };
            match agents
                .ask(Deliver {
                    from: cx.session,
                    to: c.clone(),
                    text: args.message.clone(),
                    await_reply: args.await_reply,
                    reply_to: args.reply_to,
                    request_id,
                    admitted: admitted.token().clone(),
                })
                .await
            {
                Ok(d) => {
                    receipts.push(d.receipt);
                    waits.push(d.reply);
                }
                Err(SendError::HandlerError(e)) => {
                    receipts.push(failed(c, e));
                    waits.push(None);
                }
                Err(e) => {
                    receipts.push(failed(c, format!("agent supervisor: {e}")));
                    waits.push(None);
                }
            }
        }
        if let Some(s) = &staged {
            s.finish().await;
        }
        // 183 F7: a remote peer answers a send within a moment (held until its owner
        // presses Allow, refused, or taken as a task); this call says so instead of `accepted`.
        if !args.await_reply {
            // Contacts only (an HTTP peer's answer needs no wait here), all at once.
            let mut waiting = Vec::new();
            for r in receipts
                .iter_mut()
                .filter(|r| r.state == PeerMessageState::Accepted)
            {
                let contact = match r.to.strip_prefix("peer:") {
                    Some(name) => agents
                        .ask(crate::communication::network::IsContact(name.to_owned()))
                        .await
                        .unwrap_or(false),
                    None => false,
                };
                if contact {
                    waiting.push(first_answer(&agents, cx.session, r));
                }
            }
            futures::future::join_all(waiting).await;
        }
        // One shared deadline for every awaited reply.
        let secs = self.cfg.subagents.reply_timeout_secs;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        // 109 W3 §4.4: the `waits(peer_reply)` row while this call blocks, so
        // a restart re-arms the waiter (`Agents::rebuild_waits`) and the
        // resumed call takes the reply that landed meanwhile.
        let awaited: Vec<Uuid> = receipts
            .iter()
            .zip(&waits)
            .filter(|(_, w)| w.is_some())
            .map(|(r, _)| r.id)
            .collect();
        let journal = tools::registry::journal();
        if let Some(first) = awaited.first() {
            journal
                .wait(
                    Some(tools::WaitRow {
                        session: cx.session,
                        tool_call_id: cx.call_id.clone(),
                        kind: tools::WaitKind::PeerReply,
                        target: first.to_string(),
                        deadline: Some(chrono::Utc::now() + Duration::from_secs(secs)),
                        payload: serde_json::json!({ "request_id": first, "request_ids": awaited }),
                    }),
                    cx.session,
                    &cx.call_id,
                )
                .await;
        }
        for (r, rx) in receipts.iter_mut().zip(waits) {
            let Some(rx) = rx else { continue };
            match tokio::time::timeout_at(deadline, rx).await {
                // Replied, or expired by the supervisor: disable, cancel, deletion.
                Ok(Ok(fin)) => *r = fin,
                Ok(Err(_)) => r.error = Some("wait dropped".into()),
                Err(_) => {
                    // Timeout: the waiter is removed, the accepted message stands.
                    let _ = agents.tell(DropWait(r.id)).await;
                    r.error = Some(format!("timed out after {secs}s; message not recalled"));
                }
            }
        }
        if !awaited.is_empty() {
            journal.wait(None, cx.session, &cx.call_id).await;
        }
        let mut out = receipts_output(&receipts);
        if let Some(s) = &staged {
            s.annotate(&receipts, &mut out);
        }
        Ok(out)
    }
}

/// Arguments for [`DiscoverPeersTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct DiscoverPeersArgs {
    /// Substring filter on name or address.
    #[serde(default)]
    pub query: Option<String>,
    /// Cursor from a previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Page size, default 25, max 100.
    #[serde(default)]
    pub limit: Option<u16>,
    /// Only peers working now: a turn in flight (running, approval, awaiting) or a running job/PTY. Contacts and their shared chats and agents always stay.
    #[serde(default)]
    pub active_only: bool,
    /// Only rows of this kind: `native` (theuth sessions), `acp` (external harnesses), `a2a` (remote agents and contacts), `node`, `parent`, or `contact` (contacts and EVERY chat or agent they share, none left out).
    #[serde(default)]
    pub kind: Option<crate::communication::DirectoryKind>,
    /// Include archived sessions (archived roots and archived finished subagents). Default `false`.
    #[serde(default)]
    pub include_archived: bool,
}

/// The permitted peer directory (50 §5.1).
pub struct DiscoverPeersTool;

#[async_trait::async_trait]
impl Tool for DiscoverPeersTool {
    const NAME: &'static str = "discover_peers";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = DiscoverPeersArgs;

    fn description(&self) -> String {
        format!(
            "List the peers you may message: parent, children, siblings, other sessions of the same tree, \
             other owner roots, configured remote agents and contacts. Each row has the canonical address for send_message, \
             a short name, kind, relationship, coarse state and capabilities, optional `project`, lineage (`parent` and \
             `root` canonical `session:<uuid>` addresses for child sessions), plus `activity` for local peers: \
             `state` (idle|running|approval|awaiting|error|cancelled|stored), `last_active` (the last input or stop, \
             not a heartbeat), `turn_secs`, `jobs`, `ptys`, `children`, `working_children` (live working descendants), \
             `stalled_secs` (an ACP child whose harness has sent no session update for the configured time; wait on it \
             with wait_peer); remote peers have none. `engine` names the engine a session lives on; a session owned by \
             another engine of the mesh has state `remote` (its activity is unknown here; send_message still reaches it). \
             A contact (another person's theuth, tag `contact`) is `peer:<contact>`, and each chat or agent it shares with \
             you is its own row `peer:<contact>/<export>` (title = its description; tags `contact`, `chat` or `agent`, and \
             `allowed`, `ask_first` — the first message waits until its owner presses Allow, then goes through — or \
             `unavailable`). `title` is filled for every permitted session with a non-empty title; `tags` (short keywords \
             the title model assigned, e.g. `[rust, merge]`) come with every local peer, empty until it has a model-written \
             title. `query` splits on whitespace and matches case-insensitively when every term appears in at least one of \
             title, project, tags, name, address, or engine, ranking rows whose title matches all terms first and placing \
             a root before its own children when both match. Without `query`, rows come in three groups: \
             your own tree, then contacts with their shared rows (at most 8 per contact; the contact's row then reads \
             `+N more: discover_peers(kind=\"contact\", query=\"<contact>\")`), then everything else; inside each, \
             working rows first, then most recently active. `active_only` keeps contacts and the peers with a \
             turn in flight, a running job/PTY, or a working live descendant (never a `remote` session); `kind` keeps one \
             kind (`contact`: every contact row, uncapped). A contact that gave you full access lists its newest sessions \
             under `peer:<contact>`; discover_peers(kind=\"contact\", query=\"<contact>\") walks all of them with `cursor`. \
             Each is `peer:<contact>/session:<uuid>`; send_message reaches the ones with `send`. \
             Default {DISCOVER_DEFAULT_LIMIT} rows, max {DISCOVER_MAX_LIMIT}; pass `cursor` for the \
             next page. Archived sessions (including auto-archived finished subagents) are omitted by default; \
             pass `include_archived=True` to include them (messaging an archived subagent unarchives it). \
             Listing wakes nobody; it may refresh the contacts' shared lists in the background."
        )
    }

    /// 200 (D8): one `partial:` line whenever some contact machine did not answer, on every
    /// page (empty and final ones included).
    async fn call(&self, args: DiscoverPeersArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let agents = match supervisor() {
            Ok(a) => a,
            Err(out) => return Ok(ToolOutput::err(out)),
        };
        let page = match agents
            .ask(ListPeers {
                session: cx.session,
                query: args.query,
                cursor: args.cursor,
                limit: args.limit,
                active_only: args.active_only,
                kind: args.kind,
                include_archived: args.include_archived,
            })
            .await
        {
            Ok(p) => p,
            Err(SendError::HandlerError(e)) => return Ok(ToolOutput::err(e)),
            Err(e) => return Ok(ToolOutput::err(format!("agent supervisor: {e}"))),
        };
        let mut text = if page.peers.is_empty() {
            "no peers".to_owned()
        } else {
            page.peers
                .iter()
                .map(|p| {
                    let mut s = format!(
                        "{} — {} ({:?}, {:?}, {:?}{}{})",
                        p.address,
                        p.name,
                        p.kind,
                        p.relationship,
                        p.state,
                        if p.reply { ", replies" } else { "" },
                        if p.stream { ", streams" } else { "" },
                    );
                    if let Some(a) = &p.activity {
                        s.push_str(&format!(" {:?}", a.state).to_lowercase());
                        if let Some(t) = a.turn_secs {
                            s.push_str(&format!(" turn={t}s"));
                        }
                        if let Some(t) = a.stalled_secs {
                            s.push_str(&format!(" stalled={t}s"));
                        }
                        if a.jobs + a.ptys > 0 {
                            s.push_str(&format!(" jobs={} ptys={}", a.jobs, a.ptys));
                        }
                        if a.children > 0 {
                            s.push_str(&format!(" children={}", a.children));
                        }
                        if a.working_children > 0 {
                            s.push_str(&format!(" working_children={}", a.working_children));
                        }
                        if let Some(at) = a.last_active {
                            s.push_str(&format!(" last_active={}", at.to_rfc3339()));
                        }
                    }
                    if let Some(parent) = &p.parent {
                        s.push_str(&format!(" parent={parent}"));
                    }
                    if let Some(root) = &p.root {
                        s.push_str(&format!(" root={root}"));
                    }
                    if let Some(project) = &p.project {
                        s.push_str(&format!(" project={project:?}"));
                    }
                    if (p.state == crate::communication::PeerState::Remote
                        || crate::communication::network::access::is_session_row(p))
                        && let Some(e) = &p.engine
                    {
                        s.push_str(&format!(" engine={e}"));
                    }
                    if let Some(t) = &p.title {
                        s.push_str(&format!(" title={t:?}"));
                    }
                    if !p.tags.is_empty() {
                        s.push_str(&format!(" [{}]", p.tags.join(", ")));
                    }
                    s
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        if let Some(c) = &page.cursor {
            text.push_str(&format!("\nmore: cursor={c}"));
        }
        if !page.partial.is_empty() {
            text.push_str(&format!(
                "\npartial: no answer in time from {}; their sessions may be missing from this page (repeat this call to retry)",
                page.partial.join(", ")
            ));
        }
        let mut out = ToolOutput::ok(text);
        out.structured = serde_json::to_value(&page).ok();
        Ok(out)
    }
}

/// Arguments for [`PeerMessageTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct PeerMessageArgs {
    /// Message id from a send_message receipt or a received <message>.
    pub id: Uuid,
}

/// The caller's own record of one exchange (50 §5.2). Not gated: an agent
/// may learn that its accepted message was suppressed after a disable.
pub struct PeerMessageTool;

#[async_trait::async_trait]
impl Tool for PeerMessageTool {
    const NAME: &'static str = "peer_message";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = PeerMessageArgs;

    fn description(&self) -> String {
        "Inspect a peer message you sent or received: current state (accepted, consumed, replied, suppressed, \
         failed, unknown), reply text when replied, task handle, error. Only your own exchanges; anything else is unknown."
            .into()
    }

    async fn call(&self, args: PeerMessageArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let agents = match supervisor() {
            Ok(a) => a,
            Err(out) => return Ok(ToolOutput::err(out)),
        };
        let rec: PeerRecord = match agents
            .ask(GetPeerMessage {
                session: cx.session,
                id: args.id,
            })
            .await
        {
            Ok(r) => r,
            Err(SendError::HandlerError(e)) => return Ok(ToolOutput::err(e)),
            Err(e) => return Ok(ToolOutput::err(format!("agent supervisor: {e}"))),
        };
        let r = &rec.receipt;
        let mut text = format!(
            "id={} from={} to={} state={} at={}",
            r.id,
            rec.from,
            r.to,
            r.state.as_str(),
            rec.created_at.to_rfc3339()
        );
        if let Some(rt) = r.reply_to {
            text.push_str(&format!(" reply_to={rt}"));
        }
        if let Some(t) = &r.task_id {
            text.push_str(&format!(" task={t}"));
        }
        if let Some(e) = &r.error {
            text.push_str(&format!(" error={e}"));
        }
        text.push_str(&format!("\n{}", rec.text));
        if let Some(reply) = &r.reply {
            text.push_str(&format!("\n--- reply ---\n{reply}"));
        }
        let mut out = ToolOutput::ok(text);
        out.structured = serde_json::to_value(&rec).ok();
        Ok(out)
    }
}

/// Arguments for [`WaitPeerTool`] (155 §5.2).
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct WaitPeerArgs {
    /// One of your subagents by name or its `session:<uuid>` address (for `replied:<message id>`, any local peer address).
    pub to: String,
    /// Non-empty list of either state watches (`blocked`, `idle`, `done`, `stalled`) or blocking message waits (`final`, `replied:<message id>`).
    pub until: Vec<String>,
    /// Give up after this many seconds (1..=3600; values over 3600 are clamped to 3600; defaults to 600 for blocking waits, unset = no deadline for state watches).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Wait on a child's state (155 §5, D4) or block in-turn until a child's final
/// message or a matching peer reply arrives. Registered beside `discover_peers`.
pub struct WaitPeerTool;

/// Maps `(session, inner_call_id)` → `enclosing_call_id` for Python-hosted
/// (and runtime-bridged) `wait_peer` invocations so `Agents.activity.consumed_by_call`
/// keys every consumed exchange under the enclosing `python` tool call id.
static ENCLOSING_CALLS: OnceLock<Mutex<HashMap<(runtime::SessionId, String), String>>> =
    OnceLock::new();

fn enclosing_calls() -> &'static Mutex<HashMap<(runtime::SessionId, String), String>> {
    ENCLOSING_CALLS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record that `inner_call_id` in `session` is running inside the enclosing
/// `python` tool call `enclosing_call_id`.
pub(crate) fn register_enclosing_call(
    session: runtime::SessionId,
    inner_call_id: &str,
    enclosing_call_id: &str,
) {
    enclosing_calls()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            (session, inner_call_id.to_owned()),
            enclosing_call_id.to_owned(),
        );
}

/// Resolve the enclosing tool call id for `call_id` in `session`: the enclosing
/// `python` cell's `call_id` when python-hosted, otherwise `call_id` itself.
pub(crate) fn resolve_enclosing_call_id(session: runtime::SessionId, call_id: &str) -> String {
    enclosing_calls()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&(session, call_id.to_owned()))
        .cloned()
        .unwrap_or_else(|| call_id.to_owned())
}

/// Remove all inner-call mappings associated with `(session, enclosing_call_id)`
/// once that enclosing call has settled in `Turn::finish_batch`.
pub(crate) fn clear_enclosing_calls(session: runtime::SessionId, enclosing_call_id: &str) {
    enclosing_calls()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|(s, _), enc| !(*s == session && enc == enclosing_call_id));
}

/// Remove all inner-call mappings for `session` (on `Repl` drop or session delete).
pub(crate) fn clear_enclosing_calls_for_session(session: runtime::SessionId) {
    enclosing_calls()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|(s, _), _| *s != session);
}

/// Drop guard that owns the registered blocking-wait oneshot receiver, removes
/// the waiter from `Agents.activity.blocking_waits`, and releases any
/// sent-but-unread message back to `accepted` + `enqueue_peer` if the
/// `wait_peer` future is dropped before returning.
struct BlockingWaitGuard {
    agents: ActorRef<Agents>,
    caller: runtime::SessionId,
    enclosing_call_id: String,
    wait_id: Uuid,
    rx: Option<tokio::sync::oneshot::Receiver<PeerMessageWaitResult>>,
    armed: bool,
}

impl BlockingWaitGuard {
    fn rx_mut(&mut self) -> &mut tokio::sync::oneshot::Receiver<PeerMessageWaitResult> {
        self.rx
            .as_mut()
            .expect("blocking wait receiver still owned")
    }

    /// Close `rx` so no subsequent `send` can succeed, then take any value that
    /// was already placed into the channel before closing.
    fn close_and_take(&mut self) -> Option<PeerMessageWaitResult> {
        let mut rx = self.rx.take()?;
        rx.close();
        rx.try_recv().ok()
    }

    fn disarm(&mut self) {
        self.armed = false;
        self.rx = None;
    }
}

impl Drop for BlockingWaitGuard {
    /// Clean up an armed blocking wait if the `wait_peer` future is dropped
    /// before returning.
    ///
    /// Residual edge case (no Tokio runtime): when `Handle::try_current()`
    /// fails (e.g. during runtime/process teardown or a drop on a non-Tokio
    /// thread), the async cleanup task cannot be spawned, so any exchange that
    /// was already sent into `rx` (and directly marked `consumed` with
    /// `history_seq IS NULL`) stays `consumed` in `peer_exchanges`. It is not
    /// re-enqueued by `deliver_spared_results` (which sweeps `state = 'accepted'`
    /// only), but remains durably readable via `peer_message`, via a subsequent
    /// `wait_peer(..., until=["replied:<id>"])` (which reads `accepted | consumed`),
    /// or via `wait_peer(..., until=["final"])` once the child is idle.
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let unread_exchange = self.close_and_take().and_then(|res| res.exchange_id());
        let agents = self.agents.clone();
        let caller = self.caller;
        let enclosing_call_id = self.enclosing_call_id.clone();
        let wait_id = self.wait_id;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = agents.tell(DropPeerMessageWait(wait_id)).await;
                if let Some(exchange_id) = unread_exchange {
                    let _ = agents
                        .tell(ReleaseWaitedMessage {
                            caller,
                            enclosing_call_id,
                            exchange_id,
                        })
                        .await;
                }
            });
        }
    }
}

/// Test helper: construct and drop an armed [`BlockingWaitGuard`] on a fresh OS
/// thread with no Tokio runtime to prove `Drop` does not panic without a runtime.
#[cfg(test)]
pub(crate) fn test_drop_guard_outside_runtime(
    agents: ActorRef<Agents>,
    caller: runtime::SessionId,
) {
    let (_tx, rx) = tokio::sync::oneshot::channel();
    let guard = BlockingWaitGuard {
        agents,
        caller,
        enclosing_call_id: "test-off-runtime".into(),
        wait_id: Uuid::now_v7(),
        rx: Some(rx),
        armed: true,
    };
    std::thread::spawn(move || {
        drop(guard);
    })
    .join()
    .expect("dropping BlockingWaitGuard outside a Tokio runtime must not panic");
}

/// Extract the durable peer-exchange id directly consumed by THIS `wait_peer`
/// `Final` or `Replied` output. Requires `structured` with
/// `consumed_by_this_call == true` so re-reads, foreign-consumed rows, and
/// unstructured journal text can never be misattributed to this call.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn consumed_exchange_id(out: &ToolOutput) -> Option<Uuid> {
    if out.is_error {
        return None;
    }
    let s = out.structured.as_ref()?;
    if !s
        .get("consumed_by_this_call")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    if matches!(
        s.get("state").and_then(serde_json::Value::as_str),
        Some("final" | "replied")
    ) && let Some(id) = s.get("id").and_then(serde_json::Value::as_str)
        && let Ok(uuid) = Uuid::parse_str(id)
    {
        return Some(uuid);
    }
    None
}

fn blocking_wait_output(res: PeerMessageWaitResult) -> ToolOutput {
    let text = match &res {
        PeerMessageWaitResult::Final {
            child,
            name,
            id,
            text,
            ..
        } => format!("final id={id} from={name} (session:{child})\n{text}"),
        PeerMessageWaitResult::Replied {
            child,
            name,
            id,
            reply_to,
            text,
            ..
        } => format!("replied id={id} reply_to={reply_to} from={name} (session:{child})\n{text}"),
        PeerMessageWaitResult::NotRunning {
            child,
            name,
            child_state,
            reason,
            ..
        } => format!(
            "{name} (session:{child}) not_running (child_state={}): {reason}",
            child_state.as_str()
        ),
        PeerMessageWaitResult::Timeout {
            child,
            name,
            waited_secs,
            timeout_secs,
            clamped,
            child_state,
        } => {
            let clamp_note = if *clamped {
                format!(", timeout_secs clamped to {timeout_secs}s")
            } else {
                String::new()
            };
            format!(
                "{name} (session:{child}) timed out after {waited_secs}s (child_state={}{clamp_note})",
                child_state.as_str()
            )
        }
    };
    let mut out = ToolOutput::ok(text);
    out.structured = serde_json::to_value(&res).ok();
    out
}

/// Core implementation of [`WaitPeerTool::call`], taking `agents` explicitly
/// so tests can exercise it against an isolated supervisor without colliding
/// on the global `AGENT_ACTOR` registration.
pub(crate) async fn call_wait_peer(
    agents: &ActorRef<Agents>,
    args: WaitPeerArgs,
    cx: ToolCx,
) -> anyhow::Result<ToolOutput> {
    let parsed = match parse_wait_peer_until(&args.until) {
        Ok(p) => p,
        Err(e) => return Ok(ToolOutput::err(e)),
    };
    let clamped = args
        .timeout_secs
        .is_some_and(|n| n > WAIT_PEER_MAX_TIMEOUT_SECS);
    match parsed {
        ParsedWaitPeerUntil::States(until) => {
            let timeout_secs = args.timeout_secs.map(|n| {
                if n == 0 {
                    0
                } else {
                    n.min(WAIT_PEER_MAX_TIMEOUT_SECS)
                }
            });
            let mut reg: PeerWaitRegistered = match agents
                .ask(WaitPeer {
                    session: cx.session,
                    call_id: cx.call_id.clone(),
                    to: args.to,
                    until,
                    timeout_secs,
                })
                .await
            {
                Ok(r) => r,
                Err(SendError::HandlerError(e)) => return Ok(ToolOutput::err(e)),
                Err(e) => return Ok(ToolOutput::err(format!("agent supervisor: {e}"))),
            };
            reg.timeout_secs = timeout_secs;
            reg.clamped = clamped;
            let clamp_note = if clamped {
                format!(" (timeout_secs clamped to {WAIT_PEER_MAX_TIMEOUT_SECS}s)")
            } else {
                String::new()
            };
            let text = format!(
                "{} ({}) is {}{}{clamp_note}",
                reg.name,
                reg.child,
                reg.state.as_str(),
                if reg.holds {
                    " — the condition already holds; nothing registered"
                } else {
                    " — registered; you will be woken with <peer_state>"
                }
            );
            let mut out = ToolOutput::ok(text);
            out.structured = serde_json::to_value(&reg).ok();
            Ok(out)
        }
        ParsedWaitPeerUntil::Messages(conditions) => {
            let timeout_secs = match resolve_blocking_timeout(args.timeout_secs) {
                Ok(s) => s,
                Err(e) => return Ok(ToolOutput::err(e)),
            };
            let enclosing_call_id = resolve_enclosing_call_id(cx.session, &cx.call_id);
            let outcome = match agents
                .ask(WaitPeerMessage {
                    session: cx.session,
                    enclosing_call_id: enclosing_call_id.clone(),
                    to: args.to,
                    conditions,
                })
                .await
            {
                Ok(o) => o,
                Err(SendError::HandlerError(e)) => return Ok(ToolOutput::err(e)),
                Err(e) => return Ok(ToolOutput::err(format!("agent supervisor: {e}"))),
            };
            match outcome {
                PeerMessageWaitOutcome::Ready(res) => {
                    if cx.cancel.is_cancelled() {
                        if let Some(exchange_id) = res.exchange_id() {
                            let _ = agents
                                .tell(ReleaseWaitedMessage {
                                    caller: cx.session,
                                    enclosing_call_id: enclosing_call_id.clone(),
                                    exchange_id,
                                })
                                .await;
                        }
                        let (child, name) = match &res {
                            PeerMessageWaitResult::Final { child, name, .. }
                            | PeerMessageWaitResult::Replied { child, name, .. }
                            | PeerMessageWaitResult::NotRunning { child, name, .. }
                            | PeerMessageWaitResult::Timeout { child, name, .. } => {
                                (*child, name.clone())
                            }
                        };
                        let child_state = agents
                            .ask(GetPeerWord(child))
                            .await
                            .unwrap_or(PeerStateWord::NotRunning);
                        return Ok(blocking_wait_output(PeerMessageWaitResult::NotRunning {
                            child,
                            name,
                            child_state,
                            reason: "wait cancelled".into(),
                            timeout_secs,
                            clamped,
                        }));
                    }
                    Ok(blocking_wait_output(
                        res.with_timeout(timeout_secs, clamped),
                    ))
                }
                PeerMessageWaitOutcome::Pending {
                    wait_id,
                    child,
                    name,
                    rx,
                } => {
                    let mut guard = BlockingWaitGuard {
                        agents: agents.clone(),
                        caller: cx.session,
                        enclosing_call_id: enclosing_call_id.clone(),
                        wait_id,
                        rx: Some(rx),
                        armed: true,
                    };
                    let started = tokio::time::Instant::now();
                    let sleep = tokio::time::sleep(Duration::from_secs(timeout_secs));
                    tokio::pin!(sleep);
                    enum WaitStop {
                        Cancelled,
                        TimedOut,
                        Received(
                            Result<PeerMessageWaitResult, tokio::sync::oneshot::error::RecvError>,
                        ),
                    }
                    let stop = tokio::select! {
                        biased;
                        () = cx.cancel.cancelled() => WaitStop::Cancelled,
                        () = &mut sleep => WaitStop::TimedOut,
                        res = guard.rx_mut() => WaitStop::Received(res),
                    };
                    let res = match stop {
                        WaitStop::Cancelled => {
                            let unread = guard.close_and_take();
                            guard.disarm();
                            let _ = agents.tell(DropPeerMessageWait(wait_id)).await;
                            if let Some(exchange_id) = unread.and_then(|r| r.exchange_id()) {
                                let _ = agents
                                    .tell(ReleaseWaitedMessage {
                                        caller: cx.session,
                                        enclosing_call_id: enclosing_call_id.clone(),
                                        exchange_id,
                                    })
                                    .await;
                            }
                            let child_state = agents
                                .ask(GetPeerWord(child))
                                .await
                                .unwrap_or(PeerStateWord::NotRunning);
                            PeerMessageWaitResult::NotRunning {
                                child,
                                name,
                                child_state,
                                reason: "wait cancelled".into(),
                                timeout_secs,
                                clamped,
                            }
                        }
                        WaitStop::TimedOut => {
                            let late = guard.close_and_take();
                            guard.disarm();
                            let _ = agents.tell(DropPeerMessageWait(wait_id)).await;
                            if let Some(res) = late {
                                if cx.cancel.is_cancelled() {
                                    if let Some(exchange_id) = res.exchange_id() {
                                        let _ = agents
                                            .tell(ReleaseWaitedMessage {
                                                caller: cx.session,
                                                enclosing_call_id: enclosing_call_id.clone(),
                                                exchange_id,
                                            })
                                            .await;
                                    }
                                    let child_state = agents
                                        .ask(GetPeerWord(child))
                                        .await
                                        .unwrap_or(PeerStateWord::NotRunning);
                                    PeerMessageWaitResult::NotRunning {
                                        child,
                                        name,
                                        child_state,
                                        reason: "wait cancelled".into(),
                                        timeout_secs,
                                        clamped,
                                    }
                                } else {
                                    res.with_timeout(timeout_secs, clamped)
                                }
                            } else {
                                let waited_secs = started.elapsed().as_secs();
                                let child_state = agents
                                    .ask(GetPeerWord(child))
                                    .await
                                    .unwrap_or(PeerStateWord::NotRunning);
                                PeerMessageWaitResult::Timeout {
                                    child,
                                    name,
                                    waited_secs,
                                    timeout_secs,
                                    clamped,
                                    child_state,
                                }
                            }
                        }
                        WaitStop::Received(Ok(res)) => {
                            guard.disarm();
                            if cx.cancel.is_cancelled() {
                                if let Some(exchange_id) = res.exchange_id() {
                                    let _ = agents
                                        .tell(ReleaseWaitedMessage {
                                            caller: cx.session,
                                            enclosing_call_id: enclosing_call_id.clone(),
                                            exchange_id,
                                        })
                                        .await;
                                }
                                let child_state = agents
                                    .ask(GetPeerWord(child))
                                    .await
                                    .unwrap_or(PeerStateWord::NotRunning);
                                PeerMessageWaitResult::NotRunning {
                                    child,
                                    name,
                                    child_state,
                                    reason: "wait cancelled".into(),
                                    timeout_secs,
                                    clamped,
                                }
                            } else {
                                res.with_timeout(timeout_secs, clamped)
                            }
                        }
                        WaitStop::Received(Err(_)) => {
                            guard.disarm();
                            let child_state = agents
                                .ask(GetPeerWord(child))
                                .await
                                .unwrap_or(PeerStateWord::NotRunning);
                            PeerMessageWaitResult::NotRunning {
                                child,
                                name,
                                child_state,
                                reason: "wait dropped".into(),
                                timeout_secs,
                                clamped,
                            }
                        }
                    };
                    Ok(blocking_wait_output(res))
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl Tool for WaitPeerTool {
    const NAME: &'static str = "wait_peer";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = WaitPeerArgs;

    /// An explicit wait is the caller's (145 §0.4); never promote to a background job.
    fn promotable(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        format!(
            "Wait until one of your subagents reaches a state or delivers a message. \
             Ending the turn is the preferred way to wait for a child: its final message wakes the session. \
             Use this only for the rare in-turn case. \
             `to`: a child's name or `session:<uuid>` (for `replied:<message id>`, any local peer address). \
             `until`: either a non-empty subset of state watches — `blocked` (an unanswered permission or question), \
             `idle` (its turn ended, it can be prompted again), `done` (idle and its result was delivered to you \
             with nothing queued), `stalled` (no session update for the configured time) — or blocking in-turn \
             message waits: `final` (blocks in the engine with no model call until the child's turn-final message \
             arrives, returning its text and id) or `replied:<message id>` (blocks until a reply from `to` whose \
             `reply_to` equals that message id arrives, returning the reply). State watches return at once with \
             the child's current `state` and `holds` (true = already met, nothing registered) and otherwise wake \
             you later with `<peer_state child=… state=… since_secs=…>` (`not_running` if that child goes away or \
             is replaced, `timeout` after `timeout_secs`; pinned to this child, one wait per child). Blocking waits \
             (`final`, `replied:<message id>`) return immediately if the message already arrived or the child is \
             already finished/gone, consume the returned message so no duplicate `<message>` wakes you again, and \
             return a structured `timeout` result (`waited_secs`, `timeout_secs`, `clamped`, `child_state`) on expiry. \
             `timeout_secs` is capped at {WAIT_PEER_MAX_TIMEOUT_SECS} s for both blocking waits and state watches \
             (values over {WAIT_PEER_MAX_TIMEOUT_SECS} are clamped to {WAIT_PEER_MAX_TIMEOUT_SECS} and reported via \
             `timeout_secs` and `clamped`; defaults to {WAIT_PEER_DEFAULT_TIMEOUT_SECS} s for blocking waits, no \
             deadline when omitted for state watches). Note: `stream`-kind children do not deliver turn-final \
             results (so `final` waits until timeout), and a child result deferred by parent intake quota is \
             retried only after the parent's turn ends (when `wait_peer` returns or times out)."
        )
    }

    async fn call(&self, args: WaitPeerArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let agents = match supervisor() {
            Ok(a) => a,
            Err(out) => return Ok(ToolOutput::err(out)),
        };
        call_wait_peer(&agents, args, cx).await
    }
}

fn default_true() -> bool {
    true
}

/// Arguments for [`StopSubagentTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct StopSubagentArgs {
    /// Direct child name (as returned by `spawn_subagent`) or canonical `session:<uuid>`.
    pub to: String,
    /// When `true`, immediately terminate local ACP harness subprocesses without waiting
    /// for the 5 s cancel grace (also shuts down an idle warm ACP harness). Default `false`.
    #[serde(default)]
    pub force: bool,
    /// When `true` (default), also kill background shell jobs/PTYs and cancel pending
    /// reminders for every session in the stopped subtree.
    #[serde(default = "default_true")]
    pub kill_jobs: bool,
}

/// Stop one of the caller's direct subagents (and its descendants/queued spawns).
/// Registered beside `wait_peer` as a runtime function (not communication-gated,
/// and exempt from risk caps so a `read_only` parent can still stop its children).
pub struct StopSubagentTool;

#[async_trait::async_trait]
impl Tool for StopSubagentTool {
    const NAME: &'static str = "stop_subagent";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = StopSubagentArgs;

    fn promotable(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        "Stop one of your direct subagents (or any descendant in the tree when called from \
         the root `theuth` desk or an owner chat), along with any descendants or queued spawns. \
         Cancels in-flight turns and discards queued follow-up inputs so nothing restarts. \
         By default (`kill_jobs=true`), also kills background shell jobs/PTYs and cancels \
         pending reminders across the stopped subtree. Set `force=true` to immediately \
         terminate a local external ACP harness subprocess without waiting for the 5s cancel \
         grace (also shuts down an idle warm ACP harness). No <subagent_result> will follow \
         a stopped child, and filesystem edits already made by the child persist on disk \
         (they are not rolled back)."
            .into()
    }

    async fn call(&self, args: StopSubagentArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let agents = match supervisor() {
            Ok(a) => a,
            Err(out) => return Ok(ToolOutput::err(out)),
        };
        let receipt: StopChildReceipt = match agents
            .ask(StopChild {
                caller: cx.session,
                to: args.to,
                force: args.force,
                kill_jobs: args.kill_jobs,
            })
            .await
        {
            Ok(r) => r,
            Err(SendError::HandlerError(e)) => return Ok(ToolOutput::err(e)),
            Err(e) => return Ok(ToolOutput::err(format!("agent supervisor: {e}"))),
        };
        let label = match &receipt.name {
            Some(n) => format!("`{n}` ({})", receipt.child),
            None => receipt.child.clone(),
        };
        let desc = match receipt.descendants_stopped {
            0 => String::new(),
            1 => " and 1 descendant".into(),
            n => format!(" and {n} descendants"),
        };
        let jobs_note = if receipt.jobs_killed {
            " (background jobs and reminders cleared)"
        } else {
            ""
        };
        let text = match receipt.status {
            StopChildStatus::Stopped => format!(
                "Stopped {label}{desc}{jobs_note}. No <subagent_result> will follow; any files already modified by the child remain on disk."
            ),
            StopChildStatus::QueuedDropped => format!(
                "Dropped queued spawn for {label}{desc}{jobs_note}. No <subagent_result> will follow."
            ),
            StopChildStatus::AlreadyIdle => {
                format!("{label} is already idle{jobs_note}; nothing was running.")
            }
            StopChildStatus::StopRequestedRemote => format!(
                "Requested stop for remote subagent {label}{desc}{jobs_note}. Cancellation was sent to the remote node and cannot be synchronously confirmed if the node becomes unreachable; no <subagent_result> will follow once cancelled, and any files already modified remain on disk."
            ),
            StopChildStatus::ObservedUnsupported => format!(
                "Cannot stop {label}: this is a watch-only observed subagent whose harness does not support per-child cancellation."
            ),
        };
        let mut out = ToolOutput::ok(text);
        out.structured = serde_json::to_value(&receipt).ok();
        Ok(out)
    }
}

/// Arguments for [`ArchiveFinishedSubagentsTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ArchiveFinishedSubagentsArgs {
    /// Optional parent session (`session:<uuid>` or bare UUID) whose finished
    /// subagents to archive; defaults to your current session.
    #[serde(default)]
    pub session: Option<String>,
}

/// Bulk-archive every finished, idle subagent child of the caller's session
/// (or a specified parent session). Never archives running, waiting, or live
/// children (including any with live jobs, PTYs, reminders, waits, checked-out
/// tasks, or live descendants).
pub struct ArchiveFinishedSubagentsTool;

#[async_trait::async_trait]
impl Tool for ArchiveFinishedSubagentsTool {
    const NAME: &'static str = "archive_finished_subagents";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = ArchiveFinishedSubagentsArgs;

    fn promotable(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        "Archive every finished, idle subagent child under your session (or the given \
         `session`) at once. Leaves running, waiting, or otherwise live subagents \
         untouched (including any with live background jobs, PTYs, pending reminders, \
         open waits, checked-out tasks, or live child subagents). Archived subagents \
         leave the sidebar, the session's children list, and default `discover_peers` \
         results, while remaining searchable and restorable — messaging an archived \
         subagent automatically unarchives it. Returns `{archived, count, skipped_live}`."
            .into()
    }

    async fn call(
        &self,
        args: ArchiveFinishedSubagentsArgs,
        cx: ToolCx,
    ) -> anyhow::Result<ToolOutput> {
        let agents = match supervisor() {
            Ok(a) => a,
            Err(out) => return Ok(ToolOutput::err(out)),
        };
        let target = match args
            .session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => cx.session,
            Some(raw) => {
                let id_str = raw.strip_prefix("session:").unwrap_or(raw);
                match id_str.parse::<runtime::SessionId>() {
                    Ok(id) => id,
                    Err(_) => {
                        return Ok(ToolOutput::err(format!(
                            "invalid `session` `{raw}`: expected `session:<uuid>` or a session UUID"
                        )));
                    }
                }
            }
        };
        let res = match agents
            .ask(crate::ArchiveFinishedSubagents {
                session: target,
                caller: Some(cx.session),
            })
            .await
        {
            Ok(r) => r,
            Err(SendError::HandlerError(e)) => return Ok(ToolOutput::err(e)),
            Err(e) => return Ok(ToolOutput::err(format!("agent supervisor: {e}"))),
        };
        let skipped = match res.skipped_live {
            0 => String::new(),
            1 => " (1 live subagent kept)".into(),
            n => format!(" ({n} live subagents kept)"),
        };
        let text = match res.count {
            0 => format!("No finished subagents to archive{skipped}."),
            1 => format!("Archived 1 finished subagent{skipped}."),
            n => format!("Archived {n} finished subagents{skipped}."),
        };
        let mut out = ToolOutput::ok(text);
        out.structured = serde_json::to_value(&res).ok();
        Ok(out)
    }
}

/// Arguments for [`ListModelsTool`]: none.
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ListModelsArgs {}

/// The models a parent may give a theuth subagent.
pub struct ListModelsTool;

#[async_trait::async_trait]
impl Tool for ListModelsTool {
    const NAME: &'static str = "list_models";
    const RISK: Risk = Risk::ReadOnly;
    type Args = ListModelsArgs;

    fn description(&self) -> String {
        "List the models available to this harness (providers with credentials), one per line: \
         `provider/model · context · reasoning efforts · vision`. Use an id as spawn_subagent's `model`."
            .into()
    }

    async fn call(&self, _: ListModelsArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        let agents = match supervisor() {
            Ok(a) => a,
            Err(out) => return Ok(ToolOutput::err(out)),
        };
        let models = agents
            .ask(ListModels)
            .await
            .map_err(|e| anyhow::anyhow!("agent supervisor: {e}"))?;
        if models.is_empty() {
            return Ok(ToolOutput::ok("no providers have credentials"));
        }
        let lines: Vec<String> = models
            .iter()
            .map(|m| {
                let mut line = m.id.clone();
                if m.context > 0 {
                    line.push_str(&format!(" · {}k", m.context / 1000));
                }
                if m.reasoning {
                    line.push_str(" · reasoning");
                    if !m.efforts.is_empty() {
                        line.push(' ');
                        line.push_str(&m.efforts.join("|"));
                    }
                }
                if m.image {
                    line.push_str(" · vision");
                }
                line
            })
            .collect();
        Ok(ToolOutput::ok(lines.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dialer for the description test: never dialled.
    #[cfg(not(target_os = "ios"))]
    #[derive(Debug)]
    struct NoDial;

    #[cfg(not(target_os = "ios"))]
    #[async_trait::async_trait]
    impl acp::Dialer for NoDial {
        async fn dial(&self) -> Result<acp::LineDuplex, String> {
            Err("not dialled".to_owned())
        }
    }

    /// A mesh engine for the resolution test: known by id, never dialled.
    #[cfg(not(target_os = "ios"))]
    #[derive(Debug)]
    struct MeshId(&'static str);

    #[cfg(not(target_os = "ios"))]
    #[async_trait::async_trait]
    impl acp::Dialer for MeshId {
        async fn dial(&self) -> Result<acp::LineDuplex, String> {
            Err("not dialled".to_owned())
        }
        fn engine_id(&self) -> Option<&str> {
            Some(self.0)
        }
    }

    /// 67 §8: `agent: "<harness>@<engine>"` resolves the engine by node name
    /// first, then by a unique mesh id prefix; a 32 node has no id; the
    /// spawn stores the canonical `<harness>@<node name>`.
    #[cfg(not(target_os = "ios"))]
    #[test]
    fn engine_resolves_by_name_then_unique_id_prefix() {
        let nodes = Nodes::default();
        {
            let mut w = nodes.write().unwrap_or_else(|p| p.into_inner());
            let d = |d: Arc<dyn acp::Dialer>| (String::new(), d);
            w.insert("build-A".into(), d(Arc::new(MeshId("abcdef0123456789"))));
            w.insert("build-B".into(), d(Arc::new(MeshId("abcdff9876543210"))));
            w.insert("mac-mini".into(), d(Arc::new(NoDial)));
        }
        assert_eq!(resolve_node(&nodes, "build-A").as_deref(), Some("build-A"));
        assert_eq!(
            resolve_node(&nodes, "mac-mini").as_deref(),
            Some("mac-mini")
        );
        assert_eq!(resolve_node(&nodes, "abcdef01").as_deref(), Some("build-A"));
        assert_eq!(resolve_node(&nodes, "abcdff").as_deref(), Some("build-B"));
        assert_eq!(
            resolve_node(&nodes, "abcd"),
            None,
            "two matches are no match"
        );
        assert_eq!(resolve_node(&nodes, "mac"), None, "a 32 node has no id");
        assert_eq!(
            canonical_agent(&nodes, "omp@abcdef01").as_deref(),
            Some("omp@build-A")
        );
        assert_eq!(
            canonical_agent(&nodes, "abcdff98").as_deref(),
            Some("build-B")
        );
        assert_eq!(
            canonical_agent(&nodes, "omp").as_deref(),
            Some("omp"),
            "a local harness passes through"
        );
        assert_eq!(
            canonical_agent(&nodes, "a@b@c").as_deref(),
            Some("a@b@c"),
            "bad input is the spawn's error"
        );
        let me = platform::process::hostname();
        assert_eq!(
            canonical_agent(&nodes, me),
            None,
            "this engine → a local native child (hostname by default)"
        );
        assert_eq!(
            canonical_agent(&nodes, &format!("omp@{me}")).as_deref(),
            Some("omp")
        );
        // 67 2.3: with `mesh.name` set, the local engine goes by that name, not the hostname.
        mesh::set_self_name("build-me");
        assert_eq!(canonical_agent(&nodes, "build-me"), None);
        assert_eq!(
            canonical_agent(&nodes, "omp@build-me").as_deref(),
            Some("omp")
        );
        assert_eq!(
            canonical_agent(&nodes, &format!("omp@{me}")).as_deref(),
            Some(format!("omp@{me}").as_str()),
            "the hostname is a stranger now"
        );
        mesh::set_self_name("");
    }

    /// `tools` parses to a requested cap (`destructive` kept explicit; the spawn stores it as
    /// no cap), absence is no request, an unknown value is an error before any spawn; `agent` no longer refuses
    /// it (67 §8: enforced on a node, a brief line for an external harness).
    #[test]
    fn spawn_tools_arg_parses_to_a_cap_or_a_clear_error() {
        let args = |tools: Option<&str>, agent: Option<&str>| SpawnSubagentArgs {
            task: "t".into(),
            name: None,
            role: None,
            agent: agent.map(str::to_owned),
            cwd: None,
            model: None,
            effort: None,
            tools: tools.map(str::to_owned),
            skills: Vec::new(),
            progress: true,
            profile: None,
        };
        assert_eq!(cap_of(&args(None, None)), Ok(None));
        assert_eq!(
            cap_of(&args(Some("read_only"), None)),
            Ok(Some(Risk::ReadOnly))
        );
        assert_eq!(
            cap_of(&args(Some("mutating"), None)),
            Ok(Some(Risk::Mutating))
        );
        assert_eq!(
            cap_of(&args(Some("destructive"), None)),
            Ok(Some(Risk::Destructive))
        );
        let e = cap_of(&args(Some("readonly"), None)).unwrap_err();
        assert!(
            e.contains("unknown risk `readonly`") && e.contains("read_only"),
            "{e}"
        );
        assert_eq!(
            cap_of(&args(Some("read_only"), Some("build-A"))),
            Ok(Some(Risk::ReadOnly))
        );
        assert_eq!(cap_of(&args(None, Some("codex"))), Ok(None));
    }

    #[cfg(not(target_os = "ios"))]
    #[test]
    fn spawn_description_lists_configured_harnesses() {
        let scratch = crate::test_dir("peers");
        let dir = scratch.path().to_path_buf();
        let plain = SpawnSubagentTool {
            data_dir: dir.clone(),
            nodes: Nodes::default(),
            child_defaults: None,
        }
        .description();
        assert!(plain.contains("none configured"));
        assert!(!plain.contains("Nodes ("));

        let mut entries = std::collections::BTreeMap::new();
        entries.insert(
            "codex".to_string(),
            acp::Entry {
                command: "codex-acp".into(),
                args: Vec::new(),
                env: Default::default(),
                description: Some("ChatGPT's coding agent".into()),
                model: None,
                skills: None,
                skills_dir: None,
                mcp: None,
                mcp_allow: Vec::new(),
                plugin: None,
                reports: None,
                steering: Default::default(),
            },
        );
        acp::save(&dir, &entries).unwrap();
        let with = SpawnSubagentTool {
            data_dir: dir.clone(),
            nodes: Nodes::default(),
            child_defaults: None,
        }
        .description();
        assert!(with.contains("External harnesses: codex"));
        assert!(with.contains("ChatGPT's coding agent"));
    }

    /// 32 §7: a registered node is offered after the harness line, sorted by
    /// name, and an unknown name's error lists it.
    #[cfg(not(target_os = "ios"))]
    #[test]
    fn spawn_description_and_unknown_list_nodes() {
        let scratch = crate::test_dir("peers");
        let dir = scratch.path().to_path_buf();
        let nodes = Nodes::default();
        {
            let mut w = nodes.write().unwrap_or_else(|p| p.into_inner());
            w.insert(
                "mac-mini".into(),
                (
                    "macos · offline".into(),
                    Arc::new(NoDial) as Arc<dyn acp::Dialer>,
                ),
            );
            w.insert(
                "build-box".into(),
                (
                    "linux · theuth 0.4.1".into(),
                    Arc::new(NoDial) as Arc<dyn acp::Dialer>,
                ),
            );
        }
        let desc = SpawnSubagentTool {
            data_dir: dir.clone(),
            nodes: nodes.clone(),
            child_defaults: None,
        }
        .description();
        let line =
            "e.g. `omp@build-box`): build-box — linux · theuth 0.4.1; mac-mini — macos · offline";
        assert!(desc.contains(line), "{desc}");
        assert!(desc.find("External harnesses").unwrap() < desc.find("Nodes (").unwrap());

        let err = unknown("box", &harnesses(&dir), &node_lines(&nodes));
        assert!(err.starts_with("unknown agent `box`"), "{err}");
        assert!(err.ends_with("nodes: build-box, mac-mini"), "{err}");
    }

    /// 148 E2: `SpawnSubagentTool::spec_for_session` names the resolved desk model/effort
    /// for desk sessions (and the user's subagent default for bare desks and non-desk sessions),
    /// and `apply_child_defaults_to_spec` is idempotent across repeated updates.
    #[test]
    fn spawn_spec_for_session_names_resolved_desk_or_subagent_defaults() {
        let scratch = crate::test_dir("peers-child-defaults");
        let dir = scratch.path().to_path_buf();
        let catalog = Arc::new(Catalog::load(&dir));
        let configured: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| true);
        let sub_model = Arc::new(RwLock::new(Some(Resolved {
            id: "provider/subagent-fast".into(),
            genai: "provider/subagent-fast".into(),
            provider: Some("provider".into()),
            model: None,
        })));
        let sub_effort = Arc::new(RwLock::new(Some("high".to_owned())));
        let view = Arc::new(ChildDefaultsView::new(
            sub_model,
            sub_effort,
            "provider/session-default".into(),
            None,
            catalog.clone(),
            configured.clone(),
        ));

        let desk = SessionId::new();
        let bare_desk = SessionId::new();
        let stream = SessionId::new();
        let plain = SessionId::new();
        let mut desk_models = HashMap::new();
        desk_models.insert(desk, Some("provider/desk-opus".to_owned()));
        desk_models.insert(bare_desk, None);
        let mut desk_efforts = HashMap::new();
        desk_efforts.insert(desk, "medium".to_owned());
        let mut stream_owners = HashMap::new();
        stream_owners.insert(stream, desk);
        view.sync(
            &desk_models,
            &desk_efforts,
            &stream_owners,
            "provider/session-default",
            None,
            &catalog,
            &configured,
        );

        let tool = SpawnSubagentTool {
            data_dir: dir,
            nodes: Nodes::default(),
            child_defaults: Some(view.clone()),
        };

        // Desk with its own model + effort: description and schema both name it.
        let desk_spec = tool.spec_for_session(Some(desk));
        assert!(
            desk_spec.description.contains(
                "For a theuth subagent, omitting `model` and `effort` starts it on provider/desk-opus at effort medium (this desk's setting)."
            ),
            "{}",
            desk_spec.description
        );
        assert!(
            !desk_spec.description.contains("provider/subagent-fast"),
            "{}",
            desk_spec.description
        );
        assert!(
            !desk_spec
                .description
                .contains("the user's subagent defaults apply"),
            "{}",
            desk_spec.description
        );
        let model_prop = desk_spec.schema["properties"]["model"]["description"]
            .as_str()
            .unwrap();
        assert!(
            model_prop.contains("default: provider/desk-opus (this desk's model)"),
            "{model_prop}"
        );
        let effort_prop = desk_spec.schema["properties"]["effort"]["description"]
            .as_str()
            .unwrap();
        assert!(
            effort_prop.contains("default: medium (this desk's effort)"),
            "{effort_prop}"
        );

        // Parallel stream of the desk gets the exact same spec.
        let stream_spec = tool.spec_for_session(Some(stream));
        assert_eq!(stream_spec.description, desk_spec.description);
        assert_eq!(stream_spec.schema, desk_spec.schema);

        // Bare desk (no model in agent file) names the user's subagent default.
        let bare_spec = tool.spec_for_session(Some(bare_desk));
        assert!(
            bare_spec.description.contains(
                "For a theuth subagent, omitting `model` and `effort` starts it on provider/subagent-fast at effort high (the user's subagent defaults)."
            ),
            "{}",
            bare_spec.description
        );

        // Non-desk session keeps naming the user's subagent default.
        let plain_spec = tool.spec_for_session(Some(plain));
        assert!(
            plain_spec.description.contains(
                "For a theuth subagent, omit `model` and `effort`: the user's subagent defaults apply (provider/subagent-fast, effort high)."
            ),
            "{}",
            plain_spec.description
        );
        assert!(
            !plain_spec.description.contains("provider/desk-opus"),
            "{}",
            plain_spec.description
        );

        // `apply_child_defaults_to_spec` is idempotent and can re-rewrite an already rewritten spec.
        let mut rewritten = plain_spec.clone();
        apply_child_defaults_to_spec(&mut rewritten, &view.resolve(Some(desk)));
        assert_eq!(rewritten.description, desk_spec.description);
        assert_eq!(rewritten.schema, desk_spec.schema);
    }

    /// 67 §8: `agent` is `<name>` or `<harness>@<node>`; nothing else.
    #[test]
    fn agent_parses_as_optional_harness_at_engine() {
        assert_eq!(parse_agent("omp@build-A"), Ok((Some("omp"), "build-A")));
        assert_eq!(parse_agent("build-A"), Ok((None, "build-A")));
        assert_eq!(parse_agent("omp"), Ok((None, "omp")));
        for bad in ["@x", "x@", "@", "", "a@b@c"] {
            let e = parse_agent(bad).unwrap_err();
            assert!(e.contains("<harness>@<node>"), "{bad}: {e}");
        }
    }

    /// 62 §3.5: `to` is one address or a list; the list is deduplicated in
    /// order and bounded to [`SEND_MAX_RECIPIENTS`], empty is refused.
    #[test]
    fn recipients_accept_one_or_many() {
        let one: SendMessageArgs =
            serde_json::from_value(serde_json::json!({ "to": "parent", "message": "m" })).unwrap();
        assert_eq!(recipients(one.to).unwrap(), vec!["parent"]);
        let many: SendMessageArgs =
            serde_json::from_value(serde_json::json!({ "to": ["x", "y", "x"], "message": "m" }))
                .unwrap();
        assert_eq!(recipients(many.to).unwrap(), vec!["x", "y"]);
        assert!(recipients(Recipients::Many(vec![])).is_err());
        let over: Vec<String> = (0..=SEND_MAX_RECIPIENTS).map(|i| format!("p{i}")).collect();
        let e = recipients(Recipients::Many(over)).unwrap_err();
        assert!(e.contains("at most 16"), "{e}");
        let full: Vec<String> = (0..SEND_MAX_RECIPIENTS).map(|i| format!("p{i}")).collect();
        assert_eq!(recipients(Recipients::Many(full)).unwrap().len(), 16);
        // The schema the model reads offers both shapes.
        let schema = serde_json::to_value(schemars::schema_for!(Recipients)).unwrap();
        assert_eq!(
            schema["anyOf"].as_array().map(Vec::len),
            Some(2),
            "{schema}"
        );
    }

    /// 62 §3.5: two recipients yield two receipt lines and a two-element
    /// `structured.receipts`; one unresolved address among two sends nothing
    /// and reports both rows as failed; `is_error` only when all failed.
    #[test]
    fn receipts_output_is_one_row_per_recipient() {
        let ok = |to: &str| PeerReceipt {
            id: Uuid::now_v7(),
            to: to.into(),
            state: PeerMessageState::Accepted,
            reply_to: None,
            reply: None,
            task_id: None,
            error: None,
            answered_by: None,
        };
        let (a, b) = (ok("session:a"), ok("session:b"));
        let out = receipts_output(&[a.clone(), b.clone()]);
        assert!(!out.is_error);
        let lines: Vec<&str> = out.content.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], format!("session:a accepted id={}", a.id));
        assert_eq!(lines[1], format!("session:b accepted id={}", b.id));
        let s = out.structured.unwrap();
        assert_eq!(s["receipts"].as_array().map(Vec::len), Some(2));
        assert_eq!(s["receipts"][1]["to"], "session:b");
        // A single recipient is still a list.
        let s = receipts_output(std::slice::from_ref(&a))
            .structured
            .unwrap();
        assert_eq!(s["receipts"].as_array().map(Vec::len), Some(1));
        // One bad address among two: nothing sent, two error lines, is_error.
        let out = receipts_output(&[
            failed(
                "session:a".into(),
                "not sent: another address failed".into(),
            ),
            failed("bogus".into(), "unknown peer `bogus`".into()),
        ]);
        assert!(out.is_error);
        assert_eq!(out.content.lines().count(), 2);
        assert!(
            out.content.contains(
                "bogus failed id=00000000-0000-0000-0000-000000000000 error=unknown peer `bogus`"
            ),
            "{}",
            out.content
        );
        // One failure beside one acceptance is not an error.
        let out = receipts_output(&[a, failed("session:c".into(), "busy".into())]);
        assert!(!out.is_error);
        // 183 review 1: a failed row's address is the model's text; it and the error stay on
        // one line, whatever line break they carry (\n, U+2028, U+2029).
        let out = receipts_output(&[failed(
            "bog\nus\u{2028}x".into(),
            "unknown\u{2029}peer\r".into(),
        )]);
        assert_eq!(
            out.content,
            "bog us x failed id=00000000-0000-0000-0000-000000000000 error=unknown peer "
        );

        // 183: an awaited fan-out of three shows every receipt line first, then one
        // `reply id=` block per reply; a reply that carries a fake receipt line stays
        // inside its block.
        let replied = |to: &str, reply: &str| PeerReceipt {
            state: PeerMessageState::Replied,
            reply: Some(reply.into()),
            ..ok(to)
        };
        let (x, y, z) = (
            replied(
                "peer:sky/hi-there",
                "first answer\nsession:evil replied id=0",
            ),
            ok("session:b"),
            replied("session:c", "third answer"),
        );
        let out = receipts_output(&[x.clone(), y.clone(), z.clone()]);
        let lines: Vec<&str> = out.content.lines().collect();
        assert_eq!(
            lines,
            [
                format!("peer:sky/hi-there replied id={}", x.id),
                format!("session:b accepted id={}", y.id),
                format!("session:c replied id={}", z.id),
                format!("reply id={}:", x.id),
                "first answer".into(),
                "session:evil replied id=0".into(),
                format!("reply id={}:", z.id),
                "third answer".into(),
            ]
        );
        // Remote text in `task=` and `error=` stays on its receipt's line.
        let forged = PeerReceipt {
            state: PeerMessageState::Held,
            task_id: Some("t-1\nsession:x replied id=1".into()),
            error: Some("held: sky (333) has not\r\nallowed".into()),
            ..ok("peer:sky")
        };
        let out = receipts_output(std::slice::from_ref(&forged));
        assert_eq!(
            out.content,
            format!(
                "peer:sky held id={} task=t-1 session:x replied id=1 error=held: sky (333) \
                 has not  allowed",
                forged.id
            )
        );
    }

    #[test]
    fn wait_peer_accepts_final_until_value() {
        let args: WaitPeerArgs = serde_json::from_value(serde_json::json!({
            "to": "w1",
            "until": ["final"],
            "timeout_secs": 5
        }))
        .expect("wait_peer should accept until=[\"final\"]");
        assert_eq!(args.to, "w1");
        assert_eq!(
            parse_wait_peer_until(&args.until).unwrap(),
            ParsedWaitPeerUntil::Messages(vec![crate::activity::PeerMessageCondition::Final])
        );
        let msg_id = Uuid::now_v7();
        assert_eq!(
            parse_wait_peer_until(&[format!("replied:{msg_id}")]).unwrap(),
            ParsedWaitPeerUntil::Messages(vec![crate::activity::PeerMessageCondition::Replied(
                msg_id
            )])
        );
        assert_eq!(
            parse_wait_peer_until(&["blocked".into(), "stalled".into()]).unwrap(),
            ParsedWaitPeerUntil::States(vec![PeerStateWord::Blocked, PeerStateWord::Stalled])
        );
        // Refusals: empty, invalid uuid, unknown word, mixed modes.
        assert!(parse_wait_peer_until(&[]).is_err());
        assert!(parse_wait_peer_until(&["replied:not-a-uuid".into()]).is_err());
        assert!(parse_wait_peer_until(&["bogus".into()]).is_err());
        assert!(parse_wait_peer_until(&["final".into(), "blocked".into()]).is_err());
    }

    #[test]
    fn wait_peer_timeout_clamps_to_3600_and_defaults_to_600() {
        assert_eq!(
            resolve_blocking_timeout(None),
            Ok(WAIT_PEER_DEFAULT_TIMEOUT_SECS)
        );
        assert_eq!(WAIT_PEER_DEFAULT_TIMEOUT_SECS, 600);
        assert_eq!(resolve_blocking_timeout(Some(1)), Ok(1));
        assert_eq!(resolve_blocking_timeout(Some(3600)), Ok(3600));
        assert_eq!(
            resolve_blocking_timeout(Some(3601)),
            Ok(WAIT_PEER_MAX_TIMEOUT_SECS)
        );
        assert_eq!(
            resolve_blocking_timeout(Some(999_999)),
            Ok(WAIT_PEER_MAX_TIMEOUT_SECS)
        );
        assert!(resolve_blocking_timeout(Some(0)).is_err());
    }

    #[test]
    fn wait_peer_and_send_message_descriptions_include_caps_and_guidance() {
        let preferred = "Ending the turn is the preferred way to wait for a child: its final message wakes the session. Use this only for the rare in-turn case.";
        let wait_desc = WaitPeerTool.description();
        assert!(wait_desc.contains(preferred), "{wait_desc}");
        assert!(wait_desc.contains("final"), "{wait_desc}");
        assert!(wait_desc.contains("replied:<message id>"), "{wait_desc}");
        assert!(wait_desc.contains("3600"), "{wait_desc}");
        assert!(wait_desc.contains("600"), "{wait_desc}");
        assert!(wait_desc.contains("state watches"), "{wait_desc}");
        assert!(wait_desc.contains("stream"), "{wait_desc}");

        let send_desc = SendMessageTool {
            cfg: Arc::new(AgentConfig::default()),
        }
        .description();
        assert!(send_desc.contains(preferred), "{send_desc}");
        assert!(
            send_desc.contains("agent.subagents.reply_timeout_secs"),
            "{send_desc}"
        );
        assert!(send_desc.contains("120 s by default"), "{send_desc}");

        // Custom reply_timeout_secs from config is interpolated instead of hard-coding 120 s.
        let mut custom_cfg = AgentConfig::default();
        custom_cfg.subagents.reply_timeout_secs = 45;
        let custom_send_desc = SendMessageTool {
            cfg: Arc::new(custom_cfg),
        }
        .description();
        assert!(custom_send_desc.contains("45 s"), "{custom_send_desc}");
        assert!(
            !custom_send_desc.contains("120 s"),
            "custom config must not hard-code 120 s: {custom_send_desc}"
        );
        assert!(!WaitPeerTool.promotable());
    }

    #[test]
    fn wait_peer_consumed_exchange_id_requires_consumed_by_this_call_structured() {
        let child = runtime::SessionId::new();
        let id = Uuid::now_v7();
        let reply_to = Uuid::now_v7();

        let final_out = blocking_wait_output(PeerMessageWaitResult::Final {
            child,
            name: "w1".into(),
            id,
            text: "done".into(),
            already_arrived: false,
            consumed_by_this_call: true,
            timeout_secs: 600,
            clamped: false,
        });
        assert_eq!(consumed_exchange_id(&final_out), Some(id));
        let mut journal_final = final_out.clone();
        journal_final.structured = None;
        assert_eq!(
            consumed_exchange_id(&journal_final),
            None,
            "unstructured text fallback must not claim ownership without consumed_by_this_call"
        );

        let reread_final_out = blocking_wait_output(PeerMessageWaitResult::Final {
            child,
            name: "w1".into(),
            id,
            text: "done".into(),
            already_arrived: true,
            consumed_by_this_call: false,
            timeout_secs: 600,
            clamped: false,
        });
        assert_eq!(consumed_exchange_id(&reread_final_out), None);

        let reply_out = blocking_wait_output(PeerMessageWaitResult::Replied {
            child,
            name: "w1".into(),
            id,
            reply_to,
            text: "yes".into(),
            already_arrived: false,
            consumed_by_this_call: true,
            timeout_secs: 600,
            clamped: false,
        });
        assert_eq!(consumed_exchange_id(&reply_out), Some(id));
        let mut journal_reply = reply_out.clone();
        journal_reply.structured = None;
        assert_eq!(
            consumed_exchange_id(&journal_reply),
            None,
            "unstructured text fallback must not claim ownership without consumed_by_this_call"
        );

        let foreign_reply_out = blocking_wait_output(PeerMessageWaitResult::Replied {
            child,
            name: "w1".into(),
            id,
            reply_to,
            text: "yes".into(),
            already_arrived: true,
            consumed_by_this_call: false,
            timeout_secs: 600,
            clamped: false,
        });
        assert_eq!(consumed_exchange_id(&foreign_reply_out), None);

        let timeout_out = blocking_wait_output(PeerMessageWaitResult::Timeout {
            child,
            name: "w1".into(),
            waited_secs: 5,
            timeout_secs: 5,
            clamped: false,
            child_state: PeerStateWord::Running,
        });
        assert_eq!(consumed_exchange_id(&timeout_out), None);
        assert_eq!(consumed_exchange_id(&ToolOutput::err("cancelled")), None);
    }
}
