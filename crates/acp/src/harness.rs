//! One external harness bound to one ACP session (design doc 06 §3.2, §3.7,
//! §8.1–§8.3; 32 §6.5). [`Harness::connect`] opens the [`Transport`] — a
//! subprocess, or a [`Dialer`]'s line duplex (a node over a link conn) — runs
//! `initialize` → auth → `session/load` | `session/new`, and hands back a
//! handle; `session/update` notifications and `session/request_permission`
//! requests arrive on the caller's channel as [`Update`]s in wire order.
//!
//! The SDK connection lives inside one `tokio::spawn`ed future; the child
//! process (its whole process group) or the dialled duplex dies when that
//! future ends, which happens on [`Harness::close`], when the last handle is
//! dropped, or when the transport's incoming side hits EOF.

use std::fmt;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AgentRequest, AuthCapabilities, AuthMethod, AuthMethodTerminal, AuthenticateRequest,
    CancelNotification, ClientCapabilities, ContentBlock, Implementation, InitializeRequest,
    InitializeResponse, LoadSessionRequest, McpServer, Meta, NewSessionRequest, PermissionOption,
    PromptRequest, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SessionConfigId, SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigOptionValue, SessionConfigSelectOptions, SessionConfigValueId, SessionId,
    SessionNotification, SessionUpdate, SetSessionConfigOptionRequest, StopReason,
    SubagentCapabilities, ToolCallUpdate, Usage,
};
use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, Client, Error, ErrorCode, JsonRpcRequest, LineDirection,
    Lines, UntypedMessage, is_incoming_transport_closed,
};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::{AuthMethodInfo, AuthMethodKind, PeerMessage};

pub mod opencode;
mod process;
pub mod rfd;

use process::{ChildProcess, EXIT_GRACE, ExitSlot};

/// [`probe`] gives up on `initialize` + `session/new` after this long.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// [`login`] waits this long for `authenticate` (the user is signing in via browser).
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);

/// What the caller gets from the connection: `session/update` notifications,
/// `session/request_permission` requests, subagent announces (141 §7.1) and
/// `_theuth/peer_message` extension notifications (67 §8), in wire order.
pub enum Update {
    /// A `session/update`. `session` is the wire `params.sessionId`: the
    /// harness's own id for the driven session ([`Harness::session_id`]), or a
    /// child's external id for RFD child traffic / an opencode
    /// `child_update{type:"update"}` (141 §6.1, §6.2).
    Session {
        /// Wire `params.sessionId`.
        session: String,
        /// The notification's payload.
        update: SessionUpdate,
    },
    /// A subagent announce/upsert from any source (141 §6): identity, state
    /// and detail of a watch-only child the harness runs inside itself.
    Subagent(ChildAnnounce),
    /// A `session/request_permission` request; answer it exactly once.
    /// [`Permission::session`] is the asking session (a child's id for RFD
    /// child asks).
    Permission(Permission),
    /// A remote theuth child's `send_message{to: "parent"}` ([`crate::PEER_MESSAGE_METHOD`]).
    Peer(PeerMessage),
    /// stdout EOF / process exit: the exit error text (with the stderr tail on
    /// a non-zero status) or `process exited`.
    Closed(String),
}

impl fmt::Debug for Update {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Update::Session { session, update } => f
                .debug_struct("Session")
                .field("session", session)
                .field("update", update)
                .finish(),
            Update::Subagent(a) => f.debug_tuple("Subagent").field(a).finish(),
            Update::Permission(p) => f
                .debug_struct("Permission")
                .field("session", &p.session)
                .field("tool_call", &p.tool_call)
                .finish(),
            Update::Peer(m) => f.debug_tuple("Peer").field(&m.id).finish(),
            Update::Closed(why) => f.debug_tuple("Closed").field(why).finish(),
        }
    }
}

/// Which feed produced a [`ChildAnnounce`] (141 §3 "Source"). The agent
/// crate stores it as `ObservedSource` with the same `snake_case` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildSource {
    /// ACP RFD `subagent_update` + child-addressed `session/update`s (any compliant agent).
    Rfd,
    /// opencode 2.x `opencode/session/child_update`.
    OpencodeExt,
    /// opencode 1.x `task` tool-call lifecycle only (no child traffic).
    OpencodeTask,
    /// omp `task` progress rows + on-disk transcript tail.
    OmpTask,
}

/// How a watch-only child's cost relates to its parent's (141 §7.6, D8).
/// Chosen by the adapter that sees the frame; stored by the agent crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CostRule {
    /// The child's cost is its own meter rows and rolls up (omp background
    /// spawns: excluded from the harness's `usage_update`).
    Counted,
    /// Already inside the parent's meter; display-only (omp sync spawns).
    InsideParent,
    /// Reported by the harness, not aggregated (RFD `idle.usage`).
    DisplayOnly,
    /// Not on the wire ("—"): opencode 1.x / 2.x.
    Unreported,
}

impl CostRule {
    /// The stored string form (`sessions.observed_cost_rule`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Counted => "counted",
            Self::InsideParent => "inside_parent",
            Self::DisplayOnly => "display_only",
            Self::Unreported => "unreported",
        }
    }
}

impl fmt::Display for CostRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for CostRule {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "counted" => Ok(Self::Counted),
            "inside_parent" => Ok(Self::InsideParent),
            "display_only" => Ok(Self::DisplayOnly),
            "unreported" => Ok(Self::Unreported),
            _ => Err(format!("unknown CostRule: {s:?}")),
        }
    }
}

/// Lifecycle of a watch-only child as one source reports it (141 §5.2).
/// `Idle` carries the RFD stop reason and display-only usage; `Failed`
/// carries the harness's error text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ChildState {
    /// Announced, not started (omp `pending`, opencode `created`).
    Pending,
    /// The harness is working on it.
    Running,
    /// Waits on a human (permission/elicitation).
    RequiresAction,
    /// Turn ended; the harness may prompt it again (RFD `idle`).
    Idle {
        /// RFD `stopReason`; `"cancelled"` maps to the cancelled state downstream.
        stop_reason: Option<String>,
        /// RFD `idle.usage`, display-only (141 D8).
        usage: Option<Usage>,
    },
    /// Finished successfully.
    Completed,
    /// Finished with an error.
    Failed {
        /// Error text (opencode `error.message`, omp `retryFailure.errorMessage`).
        error: Option<String>,
    },
    /// Stopped by a cancel (opencode `interrupted`, omp `aborted`).
    Cancelled,
    /// Lost contact / activity unobservable (RFD `unknown`).
    Unknown,
}

/// A subagent announce/upsert normalized from any source (141 §3 "Announce",
/// §7.1). Identity is `(parent, source, child)`; every `Option` field is
/// `None` = unchanged, so a status-only frame touches only `state`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChildAnnounce {
    /// Which feed produced this announce.
    pub source: ChildSource,
    /// The harness's own id for the child (RFD `subagentUpdate.sessionId`,
    /// opencode `childSessionId`, omp `progress[].id`, opencode 1.x
    /// `task:<toolCallId>` until the real id is known).
    pub child: String,
    /// External id of the parent; `None` = the driven session (depth 1).
    /// omp nested `a.b` → `Some("a")`; opencode `parentSessionId != root`.
    pub parent: Option<String>,
    /// Display name / title; `None` = unchanged.
    pub title: Option<String>,
    /// Roster card second line (RFD `description`, opencode prompt head, omp `assignment` head).
    pub description: Option<String>,
    /// The child's own model when the source reports one (omp `resolvedModel`,
    /// opencode 1.x `metadata.model`).
    pub model: Option<String>,
    /// Lifecycle; `None` = unchanged.
    pub state: Option<ChildState>,
    /// The harness accepts `session/cancel` for this child (RFD `capabilities.cancel`); `None` = unchanged.
    pub can_cancel: Option<bool>,
    /// The spawning tool call id in the parent's transcript, when known.
    pub tool_call: Option<String>,
    /// Cost rule (141 §7.6); `None` = unchanged (the store defaults per source).
    pub cost_rule: Option<CostRule>,
    /// Source-specific live fields, merged shallowly into `observed_detail`
    /// (141 §6 mapping tables). Empty = unchanged.
    #[serde(default)]
    pub detail: serde_json::Map<String, serde_json::Value>,
}

impl ChildAnnounce {
    /// Identity only; every other field unchanged.
    #[must_use]
    pub fn new(source: ChildSource, child: impl Into<String>) -> Self {
        Self {
            source,
            child: child.into(),
            parent: None,
            title: None,
            description: None,
            model: None,
            state: None,
            can_cancel: None,
            tool_call: None,
            cost_rule: None,
            detail: serde_json::Map::new(),
        }
    }
}

/// A permission request; answer exactly once via [`Permission::respond`].
pub struct Permission {
    /// Wire `params.sessionId`: the driven session, or an RFD child's
    /// external id when the child itself asks (141 §6.1).
    pub session: String,
    /// The tool call asking (title/kind/raw_input live under `.fields`).
    pub tool_call: ToolCallUpdate,
    /// Options offered by the harness (`allow_once`, `reject_once`, …).
    pub options: Vec<PermissionOption>,
    responder: Responder<RequestPermissionResponse>,
}

impl Permission {
    /// Send the outcome back to the harness.
    pub fn respond(self, outcome: RequestPermissionOutcome) {
        if let Err(e) = self
            .responder
            .respond(RequestPermissionResponse::new(outcome))
        {
            tracing::warn!("acp permission response: {e}");
        }
    }
}

/// Outgoing half of a [`LineDuplex`]: one JSON-RPC message per `String`, no newline.
pub type LineSink = Pin<Box<dyn futures::Sink<String, Error = std::io::Error> + Send>>;
/// Incoming half of a [`LineDuplex`]: one JSON-RPC message per `String`, no newline.
pub type LineStream = Pin<Box<dyn futures::Stream<Item = std::io::Result<String>> + Send>>;

/// A dialled connection to a harness (32 §4.3): one JSON-RPC message per
/// `String`, no line framing — the record is the frame.
pub struct LineDuplex {
    /// Client → agent.
    pub outgoing: LineSink,
    /// Agent → client; the stream ending is the connection closing.
    pub incoming: LineStream,
}

/// Opens a fresh [`LineDuplex`] per connection (32 §6.5: one link conn per
/// remote child). `Err` is the text the model and the user see.
#[async_trait::async_trait]
pub trait Dialer: Send + Sync + fmt::Debug {
    /// Open a new connection.
    async fn dial(&self) -> Result<LineDuplex, String>;
    /// How the dialled side names this caller (a node's view of the parent:
    /// its device id, 32 §4.1); `None` when the transport has no such notion.
    fn caller_id(&self) -> Option<String> {
        None
    }
    /// The dialled engine's mesh id (67 §4.1), so `agent: "<id prefix>"`
    /// resolves too; `None` for a transport without one (a 32 node).
    fn engine_id(&self) -> Option<&str> {
        None
    }
}

/// How the harness is reached (32 §6.5).
#[derive(Clone, Debug)]
pub enum Transport {
    /// Spawn a process ([`crate::Entry::config`]) and speak ACP on its stdio.
    Process(AcpAgentConfig),
    /// Dial a running harness (a node) and speak ACP over the returned duplex.
    Dial(Arc<dyn Dialer>),
}

impl Transport {
    /// The process configuration, for the `login` command line; `None` for a dial.
    fn config(&self) -> Option<&AcpAgentConfig> {
        match self {
            Self::Process(c) => Some(c),
            Self::Dial(_) => None,
        }
    }
}

/// How to connect.
pub struct Connect {
    /// Process to spawn or harness to dial.
    pub transport: Transport,
    /// Working directory for `session/new` / `session/load` (a process itself
    /// inherits theuth's cwd, 06 §8.4; for a node it is a path on the node).
    pub cwd: PathBuf,
    /// Existing ACP session id to `session/load` when the agent advertises
    /// `loadSession`; else a new session.
    pub resume: Option<String>,
    /// Where a child process's stderr lines are appended (created and left
    /// empty for a dial transport).
    pub stderr_log: PathBuf,
    /// theuth-to-theuth instructions for `session/new` `_meta` (67 §8);
    /// `None` for a harness that is not theuth. Not sent on `session/load`.
    pub meta: Option<crate::SessionMeta>,
    /// Switch the harness to this model after `session/new` | `session/load`
    /// through its `category: "model"` config option (67 §8; omp and
    /// opencode announce one; opencode reads no `_meta`, 06 §8.4). A
    /// harness without the option keeps its own and the pick is logged.
    pub model: Option<String>,
    /// Switch the harness to this effort after the model through its
    /// `category: "thought_level"` option (75 §8, 06 §8.4): applied when the
    /// option exists and lists the value; otherwise the harness keeps its
    /// default and the miss is logged once (opencode announces `effort` only
    /// for models with variants, so a miss is ordinary).
    pub effort: Option<String>,
    /// MCP servers for `session/new` / `session/load` `mcpServers` (75 §9):
    /// the theuth shim, or nothing.
    pub mcp_servers: Vec<McpServer>,
    /// `agents.yaml` key for harness detection in `Link::open` (alongside command,
    /// args, and `initialize.agentInfo.name`).
    pub harness_key: Option<String>,
    /// Extracted Claude Code plugin directory; when the harness is detected as
    /// Claude Code, merged into `_meta.claudeCode.options.plugins` on both
    /// `session/new` and `session/load`.
    pub claude_plugin_dir: Option<PathBuf>,
}

/// One selectable value of a [`ConfigOption`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ConfigValue {
    /// What `set_config_option` sends.
    pub value: String,
    /// Display name.
    pub name: String,
    /// Optional description.
    pub description: Option<String>,
}

/// A harness's session config option (75 §8): theuth's flat, wire-ready view
/// of the SDK's `SessionConfigOption`. `category` is the SDK's serde name
/// (`model`, `thought_level`, `mode`, …); grouped selects are flattened; a
/// boolean option lists `true`/`false`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ConfigOption {
    /// The `configId` to set it with.
    pub id: String,
    /// Display name.
    pub name: String,
    /// `model`, `thought_level`, `mode`, `model_config`, or the harness's own word.
    pub category: Option<String>,
    /// Current value (`options[].value`).
    pub current: String,
    /// Selectable values, in the harness's order.
    pub options: Vec<ConfigValue>,
}

/// Reply of `set_harness_option` (75 §8): the option list after the change,
/// or the list as it stands when the change is queued behind the turn in flight.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SetOptionResult {
    /// The harness's options now.
    pub options: Vec<ConfigOption>,
    /// The change is queued and lands when the current turn ends.
    pub pending: bool,
}

impl From<&SessionConfigOption> for ConfigOption {
    fn from(o: &SessionConfigOption) -> Self {
        let (current, options) = match &o.kind {
            SessionConfigKind::Select(s) => {
                let flat: Vec<&agent_client_protocol::v1::schema::SessionConfigSelectOption> =
                    match &s.options {
                        SessionConfigSelectOptions::Ungrouped(v) => v.iter().collect(),
                        SessionConfigSelectOptions::Grouped(g) => {
                            g.iter().flat_map(|g| g.options.iter()).collect()
                        }
                        _ => Vec::new(),
                    };
                (
                    s.current_value.0.to_string(),
                    flat.into_iter()
                        .map(|v| ConfigValue {
                            value: v.value.0.to_string(),
                            name: v.name.clone(),
                            description: v.description.clone(),
                        })
                        .collect(),
                )
            }
            SessionConfigKind::Boolean(b) => (
                b.current_value.to_string(),
                ["true", "false"]
                    .into_iter()
                    .map(|v| ConfigValue {
                        value: v.into(),
                        name: v.into(),
                        description: None,
                    })
                    .collect(),
            ),
            _ => (String::new(), Vec::new()),
        };
        Self {
            id: o.id.0.to_string(),
            name: o.name.clone(),
            category: o.category.as_ref().and_then(|c| {
                serde_json::to_value(c)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
            }),
            current,
            options,
        }
    }
}

/// One in-flight `session/prompt`: resolves with the stop reason (serde name,
/// `end_turn` …) and the response's `usage` when the harness sent one
/// (`unstable_end_turn_token_usage`, 75 §7 — raw as sent: omp and opencode ≥ 2
/// a per-turn sum, opencode 1.x the last request's tokens; see
/// [`Harness::usage_is_lower_bound`]), or `Err(text)` on transport failure.
/// `'static`, so it can be awaited from a spawned task while the [`Harness`]
/// stays with its owner.
pub type Turn = BoxFuture<'static, Result<(String, Option<Usage>), String>>;

/// The session's `configOptions`, shared by every [`Harness`] clone and the
/// connection's notification handler.
type Options = Arc<Mutex<Vec<SessionConfigOption>>>;

/// The harness's session id once `session/new` | `session/load` returned,
/// shared with the connection's notification handler (141 §6.1 nesting).
type Own = Arc<Mutex<Option<String>>>;

/// A live connection to one harness process with one ACP session. Cheap to
/// clone; every clone shares the connection, and [`Harness::close`] on any of
/// them (or dropping the last one) ends it and kills the process group.
#[derive(Clone)]
pub struct Harness {
    cx: ConnectionTo<Agent>,
    session: SessionId,
    resumed: bool,
    /// `initialize.agentInfo` (name/version), when the harness sent one.
    agent: Option<Implementation>,
    /// Detected Antigravity server variant, when applicable.
    antigravity: Option<crate::antigravity::Variant>,
    /// Optional subscription tier name from `_meta.antigravity.tier.name` (e.g. `"Google AI Ultra"`).
    antigravity_tier: Option<String>,
    /// Harness-native mid-turn steering capability detected at `initialize`.
    native_steer: Option<crate::steer_native::NativeSteer>,
    /// `initialize.agentCapabilities.promptCapabilities`.
    prompt_capabilities: agent_client_protocol::v1::schema::PromptCapabilities,
    /// The harness's `configOptions` (75 §8): from `session/new` | `session/load`,
    /// every `config_option_update`, every `set_config_option` response.
    options: Options,
    shutdown: Arc<Mutex<Option<oneshot::Sender<()>>>>,
}

impl fmt::Debug for Harness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Harness")
            .field("session", &self.session)
            .field("resumed", &self.resumed)
            .finish_non_exhaustive()
    }
}

/// Result of [`probe`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeResult {
    /// `initialize` and `session/new` succeeded.
    pub ok: bool,
    /// `ok` | `login required: <cmd>` | `spawn failed: <why>` (the
    /// [`crate::EntryInfo::status`] strings).
    pub status: String,
    /// Authentication methods advertised in `initialize.authMethods`, if `initialize` succeeded.
    pub auth_methods: Vec<AuthMethodInfo>,
}

/// The spawned connection before a session exists: the handle, the shutdown
/// trigger, and the connection task (its result is the process exit text).
/// Dropping it ends the connection.
struct Link {
    cx: ConnectionTo<Agent>,
    shutdown: oneshot::Sender<()>,
    done: Option<JoinHandle<Result<(), Error>>>,
    /// What a clean end of the connection task is called: `process exited`
    /// for a subprocess, `connection closed` for a dial.
    closed: &'static str,
    /// See [`Harness::options`]; the notification handler writes it.
    options: Options,
    /// The harness's session id once opened; the typed handler reads it to
    /// tell a depth-1 RFD announce (`parent: None`) from a nested one.
    own: Own,
    /// Authentication methods advertised in `initialize.authMethods`.
    auth_methods: Vec<AuthMethod>,
}

/// Why the handshake could not open a session.
enum Fail {
    /// Authentication required and not doable from here: `cmd` is what to
    /// run in a terminal (terminal-type method) or the method's name.
    Login(String),
    /// Anything else, already rendered.
    Other(String),
}

/// What [`Link::open`] established.
struct Opened {
    session: SessionId,
    /// `session/load` succeeded (resume honoured).
    resumed: bool,
    options: Vec<SessionConfigOption>,
    /// `initialize.agentInfo`.
    agent: Option<Implementation>,
    /// Detected Antigravity variant.
    antigravity: Option<crate::antigravity::Variant>,
    /// Optional Antigravity subscription tier name from session `_meta`.
    antigravity_tier: Option<String>,
    /// Detected native steering capability.
    native_steer: Option<crate::steer_native::NativeSteer>,
    /// `initialize.agentCapabilities.promptCapabilities`.
    prompt_capabilities: agent_client_protocol::v1::schema::PromptCapabilities,
}

/// Extract `_meta.antigravity.tier.name` from a `session/new` or `session/load`
/// response when present and non-empty.
fn antigravity_tier_name(meta: Option<&Meta>) -> Option<String> {
    meta?
        .get("antigravity")?
        .get("tier")?
        .get("name")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl Link {
    /// Open the transport and wait for the connection handle.
    async fn spawn(
        transport: Transport,
        stderr_log: &Path,
        tx: UnboundedSender<Update>,
    ) -> Result<Link, String> {
        let (cx_tx, cx_rx) = oneshot::channel::<ConnectionTo<Agent>>();
        let (shutdown, shutdown_rx) = oneshot::channel::<()>();
        let notify_tx = tx.clone();
        let peer_tx = tx.clone();
        let permission_tx = tx;
        let shared: Options = Arc::default();
        let options = shared.clone();
        let own: Own = Arc::default();
        let own_typed = own.clone();
        // 141 §6.2: one memory per connection, shared by the two notification
        // handlers (child_update announces; the parent's spawn join reads them).
        let children: Arc<Mutex<opencode::Children>> = Arc::default();
        let children_typed = children.clone();
        let builder = Client
            .v1()
            .on_receive_notification(
                async move |n: SessionNotification, _cx| {
                    // 75 §8: the option list is a session fact; keep it
                    // current before the actor sees the update.
                    if let SessionUpdate::ConfigOptionUpdate(u) = &n.update
                        && let Ok(mut o) = options.lock()
                    {
                        o.clone_from(&u.config_options);
                    }
                    match n.update {
                        // 141 §6.1: an RFD announce on the parent session.
                        SessionUpdate::SubagentUpdate(u) => {
                            let own = own_typed.lock().unwrap_or_else(|p| p.into_inner()).clone();
                            let _ = notify_tx.send(Update::Subagent(rfd::announce(
                                &n.session_id,
                                own.as_deref(),
                                u,
                            )));
                        }
                        // Everything else — the driven session's own traffic,
                        // an RFD child's traffic, `session_message*` — keeps
                        // its wire session id. The opencode 2.x spawn join
                        // (141 §6.2) precedes the parent's tool event.
                        update => {
                            let join = children_typed
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .spawn_join(&update);
                            if let Some(a) = join {
                                let _ = notify_tx.send(Update::Subagent(a));
                            }
                            let _ = notify_tx.send(Update::Session {
                                session: n.session_id.0.to_string(),
                                update,
                            });
                        }
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            // Every other notification: the peer-message extension is ours
            // (67 §8); opencode 2.x's `child_update` becomes announces and
            // child traffic (141 §6.2); anything else is dropped, as the SDK
            // would drop it.
            .on_receive_notification(
                async move |n: UntypedMessage, _cx| {
                    if let Some(m) = PeerMessage::parse(&n) {
                        let _ = peer_tx.send(Update::Peer(m));
                    } else {
                        let updates = children
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .child_update(&n);
                        for u in updates {
                            let _ = peer_tx.send(u);
                        }
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |r: RequestPermissionRequest, responder, _cx| {
                    let _ = permission_tx.send(Update::Permission(Permission {
                        session: r.session_id.0.to_string(),
                        tool_call: r.tool_call,
                        options: r.options,
                        responder,
                    }));
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            // Mandatory catch-all (06 §8.3): the SDK would otherwise queue any
            // unhandled session-scoped request (`fs/*`, `terminal/*`) forever.
            .on_receive_request(
                async |_r: AgentRequest, responder, _cx| {
                    let _ = responder.respond_with_error(Error::method_not_found());
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            );
        // 141 §4.3: a subprocess publishes its driver's exit result here.
        let exit: Option<Arc<ExitSlot>> = match &transport {
            Transport::Process(_) => Some(Arc::default()),
            Transport::Dial(_) => None,
        };
        let slot = exit.clone();
        let main = |cx: ConnectionTo<Agent>| async move {
            let _ = cx_tx.send(cx.clone());
            // The connection (and the child) lives until `close`, the last
            // handle drop, or the transport's incoming EOF.
            tokio::select! {
                // theuth is closing: the kill is ours, nothing to report.
                _ = shutdown_rx => Ok(()),
                // 141 §4.3: the SDK no longer awaits the owned transport once
                // `main` returns, so give the driver `EXIT_GRACE` to report
                // the child's exit status and stderr tail; its `Err` is ours.
                () = cx.incoming_closed() => match &slot {
                    Some(slot) => slot.wait().await.unwrap_or(Ok(())),
                    None => Ok(()),
                },
            }
        };
        let log = Mutex::new(open_log(stderr_log));
        let (connection, closed): (BoxFuture<'static, Result<(), Error>>, &'static str) =
            match transport {
                Transport::Process(config) => {
                    let agent = AcpAgent::new(config).with_debug(move |line, dir| {
                        if dir == LineDirection::Stderr
                            && let Ok(mut guard) = log.lock()
                            && let Some(f) = guard.as_mut()
                        {
                            let _ = writeln!(f, "{line}");
                        }
                    });
                    let agent = ChildProcess::new(agent, exit.unwrap_or_default());
                    (
                        Box::pin(builder.connect_with(agent, main)),
                        "process exited",
                    )
                }
                Transport::Dial(dialer) => {
                    let duplex = dialer.dial().await?;
                    let lines = Lines::new(duplex.outgoing, duplex.incoming);
                    (
                        Box::pin(builder.connect_with(lines, main)),
                        "connection closed",
                    )
                }
            };
        let done = tokio::spawn(connection);
        match cx_rx.await {
            Ok(cx) => Ok(Link {
                cx,
                shutdown,
                done: Some(done),
                closed,
                options: shared,
                own,
                auth_methods: Vec::new(),
            }),
            Err(_) => Err(format!("spawn failed: {}", exit_text(done.await, closed))),
        }
    }

    async fn request<R: JsonRpcRequest>(&self, req: R) -> Result<R::Response, Error> {
        self.cx.send_request(req).block_task().await
    }

    /// Text for a failed request: when the connection task ends within
    /// [`EXIT_GRACE`] (transport EOF, or a child that died before answering
    /// — on SDK 3.1 that surfaces as `response … never received`, not as
    /// incoming-closed, 141 §4.3) its result is the text, carrying the exit
    /// status and stderr tail; otherwise the request's own error.
    async fn explain(&mut self, e: Error) -> String {
        if let Some(mut done) = self.done.take() {
            match tokio::time::timeout(EXIT_GRACE, &mut done).await {
                Ok(r) => return exit_text(r, self.closed),
                Err(_) => self.done = Some(done),
            }
        }
        error_text(&e)
    }

    /// `initialize`, then `session/load` (when `resume` is set and the agent
    /// advertises `loadSession`; a failing load falls back to a new session)
    /// or `session/new`. `auth_required` → `authenticate` once with an
    /// agent-type method when `authenticate`, else [`Fail::Login`]. A
    /// `session/new` | `session/load` that fails while carrying `mcp` (the
    /// theuth skills back-channel, 141 D14) is retried once without it, with
    /// a warning naming the harness. Returns the session, whether it was
    /// loaded, its `configOptions` and the agent's `agentInfo`.
    #[allow(clippy::too_many_arguments)]
    async fn open(
        &mut self,
        config: Option<&AcpAgentConfig>,
        cwd: &Path,
        resume: Option<String>,
        meta: Option<Meta>,
        mcp: &[McpServer],
        authenticate: bool,
        harness_key: Option<&str>,
        claude_plugin_dir: Option<&Path>,
        disable_inner_sandbox: bool,
    ) -> Result<Opened, Fail> {
        let init: InitializeResponse = match self.request(initialize_request()).await {
            Ok(i) => i,
            Err(e) => return Err(Fail::Other(self.explain(e).await)),
        };
        let cmd_str = config.map(|c| c.command().to_string_lossy().into_owned());
        let cmd_args = config.map_or(&[][..], |c| c.arguments());
        let native_steer = crate::steer_native::detect(&init, cmd_str.as_deref(), cmd_args);
        let antigravity = crate::antigravity::detect(crate::antigravity::Probe {
            key: harness_key,
            command: cmd_str.as_deref(),
            args: cmd_args,
            agent_name: init.agent_info.as_ref().map(|a| a.name.as_str()),
            agent_version: init.agent_info.as_ref().map(|a| a.version.as_str()),
        });
        self.auth_methods = init.auth_methods.clone();
        let mut load = resume.filter(|_| init.agent_capabilities.load_session);
        let mut authenticated = false;
        let mut with_mcp = !mcp.is_empty();
        let harness = init
            .agent_info
            .as_ref()
            .map(|a| a.name.clone())
            .or_else(|| config.map(|c| c.command().display().to_string()))
            .unwrap_or_else(|| "dialled harness".to_owned());
        let cmd_str = config.map(|c| c.command().to_string_lossy().into_owned());
        let args_slice: &[String] = config.map_or(&[], |c| c.arguments());
        let is_claude = crate::HarnessKind::detect(
            harness_key,
            cmd_str.as_deref(),
            args_slice,
            init.agent_info.as_ref().map(|a| a.name.as_str()),
        ) == Some(crate::HarnessKind::Claude);
        let (new_meta, load_meta) = if is_claude {
            let (mut nm, mut lm) = if let Some(plugin_dir) = claude_plugin_dir {
                (
                    Some(merge_claude_plugin_meta(meta, plugin_dir)),
                    Some(merge_claude_plugin_meta(None, plugin_dir)),
                )
            } else {
                (meta, None)
            };
            if disable_inner_sandbox {
                nm = Some(merge_claude_disable_sandbox_meta(nm));
                lm = Some(merge_claude_disable_sandbox_meta(lm));
            }
            (nm, lm)
        } else {
            (meta, None)
        };
        loop {
            let servers = if with_mcp { mcp.to_vec() } else { Vec::new() };
            let opened = match &load {
                Some(sid) => self
                    .request(
                        LoadSessionRequest::new(SessionId::new(sid.as_str()), cwd)
                            .meta(load_meta.clone())
                            .mcp_servers(servers),
                    )
                    .await
                    .map(|r| {
                        (
                            SessionId::new(sid.as_str()),
                            true,
                            r.config_options.unwrap_or_default(),
                            antigravity_tier_name(r.meta.as_ref()),
                        )
                    }),
                None => self
                    .request(
                        NewSessionRequest::new(cwd)
                            .meta(new_meta.clone())
                            .mcp_servers(servers),
                    )
                    .await
                    .map(|r| {
                        (
                            r.session_id,
                            false,
                            r.config_options.unwrap_or_default(),
                            antigravity_tier_name(r.meta.as_ref()),
                        )
                    }),
            };
            match opened {
                Ok((session, resumed, options, antigravity_tier)) => {
                    return Ok(Opened {
                        session,
                        resumed,
                        options,
                        agent: init.agent_info,
                        antigravity,
                        antigravity_tier,
                        native_steer,
                        prompt_capabilities: init.agent_capabilities.prompt_capabilities,
                    });
                }
                Err(e) if e.code == ErrorCode::AUTH_REQUIRED && !authenticated => {
                    let agent_method = init.auth_methods.iter().find_map(|m| match m {
                        AuthMethod::Agent(a) => Some(a),
                        _ => None,
                    });
                    match agent_method {
                        Some(m) if authenticate => {
                            if let Err(e) =
                                self.request(AuthenticateRequest::new(m.id.clone())).await
                            {
                                let why = self.explain(e).await;
                                return Err(Fail::Other(format!(
                                    "authenticate ({}): {why}",
                                    m.name
                                )));
                            }
                            authenticated = true;
                        }
                        Some(m) => return Err(Fail::Login(m.name.clone())),
                        None => return Err(Fail::Login(login_command(config, &init.auth_methods))),
                    }
                }
                // 141 D14: the back-channel must never cost the session.
                Err(e)
                    if with_mcp
                        && e.code != ErrorCode::AUTH_REQUIRED
                        && !is_incoming_transport_closed(&e) =>
                {
                    tracing::warn!(
                        "acp {harness}: session/{} with the theuth MCP back-channel failed ({e}); retrying without it",
                        if load.is_some() { "load" } else { "new" }
                    );
                    with_mcp = false;
                }
                Err(e) if load.is_some() && !is_incoming_transport_closed(&e) => {
                    tracing::warn!("acp session/load failed, starting a new session: {e}");
                    load = None;
                    with_mcp = !mcp.is_empty();
                }
                Err(e) => return Err(Fail::Other(self.explain(e).await)),
            }
        }
    }
}

impl Harness {
    /// Open the transport, `initialize` (client capabilities: no `fs`, no
    /// `terminal`, `auth.terminal: true`; client info `theuth`/version), authenticate
    /// per 06 §3.7 (agent-type method → `authenticate` once and retry; only a
    /// terminal-type method → `Err("not logged in — run `<cmd>` in a terminal, then retry")`),
    /// then `session/load` (when `resume` is set and `loadSession` is advertised)
    /// or `session/new {cwd}`. Updates flow to `tx`. The `Err` text is what the
    /// model and the user see; on process exit it includes the last stderr lines.
    pub async fn connect(c: Connect, tx: UnboundedSender<Update>) -> Result<Harness, String> {
        Self::connect_with_disable_inner_sandbox(c, tx, false).await
    }

    /// Variant of [`Self::connect`] that disables the external harness's inner sandbox when
    /// running inside theuth's outer OS guard (232 §8):
    /// - Claude Code (`claude-agent-acp`): merges `_meta.claudeCode.options.settings.sandbox.enabled = false`
    ///   and `_meta.claudeCode.options.sandbox.enabled = false` into `session/new` and `session/load`.
    /// - Codex (`codex-acp`): selects the full-access mode (`agent-full-access` / `danger-full-access`)
    ///   via `set_config_option` if advertised.
    pub async fn connect_with_disable_inner_sandbox(
        c: Connect,
        tx: UnboundedSender<Update>,
        disable_inner_sandbox: bool,
    ) -> Result<Harness, String> {
        let Connect {
            transport,
            cwd,
            resume,
            stderr_log,
            meta,
            model: want,
            effort,
            mcp_servers,
            harness_key,
            claude_plugin_dir,
        } = c;
        let config = transport.config().cloned();
        let meta = meta.as_ref().and_then(crate::SessionMeta::to_meta);
        let mut link = Link::spawn(transport, &stderr_log, tx.clone()).await?;
        let Opened {
            session,
            resumed,
            mut options,
            agent,
            antigravity,
            antigravity_tier,
            native_steer,
            prompt_capabilities,
        } = match link
            .open(
                config.as_ref(),
                &cwd,
                resume,
                meta,
                &mcp_servers,
                true,
                harness_key.as_deref(),
                claude_plugin_dir.as_deref(),
                disable_inner_sandbox,
            )
            .await
        {
            Ok(s) => s,
            Err(Fail::Login(cmd)) => {
                return Err(format!(
                    "not logged in — run `{cmd}` in a terminal, then retry"
                ));
            }
            Err(Fail::Other(why)) => return Err(why),
        };
        // 141 §6.1: the handler now knows which announces are depth 1.
        *link.own.lock().unwrap_or_else(|p| p.into_inner()) = Some(session.0.to_string());
        // 06 §8.4: the version decides the usage semantics; say it once per child.
        match &agent {
            Some(a) => tracing::info!(session = %session.0, "acp harness {} {}", a.name, a.version),
            None => tracing::info!(session = %session.0, "acp harness (no agentInfo)"),
        }
        // 06 §8.4: `session/new` `_meta` sets nothing on opencode; the model
        // and effort go through `set_config_option`, after `session/load` too.
        let want = want.map(|w| {
            if antigravity.is_some() {
                crate::antigravity::normalize_model_for_options(&w, &options).to_owned()
            } else {
                w
            }
        });
        if let Some(want) = want {
            let matched = resolve_model_value(&options, &want);
            let target = matched.as_deref().unwrap_or(want.as_str());
            if current_model(&options).as_deref() == Some(target) {
                tracing::info!(
                    requested = %want,
                    applied = %target,
                    "acp model already active"
                );
            } else {
                match set_option(&link.cx, &session, &options, "model", target).await {
                    Ok(o) => {
                        let applied = current_model(&o).unwrap_or_else(|| target.to_owned());
                        tracing::info!(
                            requested = %want,
                            applied = %applied,
                            "acp model applied"
                        );
                        options = o;
                    }
                    Err(e) => tracing::warn!("acp model `{want}` not applied: {e}"),
                }
            }
        }
        // The effort option may only exist once the model is set (opencode
        // announces it for models with variants); a miss keeps the default.
        if let Some(effort) = effort
            && current_value(&options, "effort").as_deref() != Some(effort.as_str())
        {
            match set_option(&link.cx, &session, &options, "effort", &effort).await {
                Ok(o) => options = o,
                Err(e) => tracing::warn!("acp effort `{effort}` not applied: {e}"),
            }
        }
        // 232 §8: under theuth's outer OS guard, switch Codex ACP to full-access mode so its
        // inner Seatbelt/Landlock sandbox does not nest (macOS exit 71).
        if disable_inner_sandbox {
            let cmd_str = config
                .as_ref()
                .map(|c| c.command().to_string_lossy().into_owned());
            let args_slice: &[String] = config.as_ref().map_or(&[], |c| c.arguments());
            let is_codex = crate::HarnessKind::detect(
                harness_key.as_deref(),
                cmd_str.as_deref(),
                args_slice,
                agent.as_ref().map(|a| a.name.as_str()),
            ) == Some(crate::HarnessKind::Codex);
            if is_codex
                && let Some((opt_id, val)) =
                    options.iter().map(ConfigOption::from).find_map(|opt| {
                        let is_mode = opt.category.as_deref() == Some("mode") || opt.id == "mode";
                        if !is_mode {
                            return None;
                        }
                        opt.options.into_iter().find_map(|v| {
                            matches!(
                                v.value.as_str(),
                                "agent-full-access" | "danger-full-access" | "full-access"
                            )
                            .then(|| (opt.id.clone(), v.value))
                        })
                    })
                && current_value(&options, &opt_id).as_deref() != Some(val.as_str())
            {
                match set_option(&link.cx, &session, &options, &opt_id, &val).await {
                    Ok(o) => options = o,
                    Err(e) => tracing::warn!(
                        "acp codex inner-sandbox disable (`{opt_id}={val}`) not applied: {e}"
                    ),
                }
            }
        }
        let Link {
            cx,
            shutdown,
            done,
            closed,
            options: shared,
            own: _,
            auth_methods: _,
        } = link;
        *shared.lock().unwrap_or_else(|p| p.into_inner()) = options;
        if let Some(done) = done {
            tokio::spawn(async move {
                let _ = tx.send(Update::Closed(exit_text(done.await, closed)));
            });
        }
        Ok(Harness {
            cx,
            session,
            resumed,
            agent,
            antigravity,
            antigravity_tier,
            native_steer,
            prompt_capabilities,
            options: shared,
            shutdown: Arc::new(Mutex::new(Some(shutdown))),
        })
    }

    /// Detected Antigravity server variant (`Legacy` or `Cli`), when applicable.
    #[must_use]
    pub fn antigravity_variant(&self) -> Option<crate::antigravity::Variant> {
        self.antigravity
    }

    /// Optional Antigravity subscription tier name reported in session `_meta`
    /// (e.g. `"Google AI Ultra"`), when sent by the harness.
    #[must_use]
    pub fn antigravity_tier(&self) -> Option<&str> {
        self.antigravity_tier.as_deref()
    }

    /// `initialize.agentInfo` as `(name, version)`, when sent.
    #[must_use]
    pub fn agent_info(&self) -> Option<(&str, &str)> {
        self.agent
            .as_ref()
            .map(|a| (a.name.as_str(), a.version.as_str()))
    }

    /// 06 §8.4: `PromptResponse.usage` from this harness is the last
    /// request's tokens, not the turn's sum — opencode before 2.0 (upstream
    /// #1860). Everything else (omp, opencode ≥ 2, unknown) is taken per turn.
    #[must_use]
    pub fn usage_is_lower_bound(&self) -> bool {
        usage_is_lower_bound(self.agent.as_ref())
    }

    /// The model the harness runs on now ([`current_model`] of its live
    /// option list); `None` when it reports none.
    #[must_use]
    pub fn model(&self) -> Option<String> {
        current_model(&self.options.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// The harness's session config options as they stand (75 §8).
    #[must_use]
    pub fn options(&self) -> Vec<ConfigOption> {
        self.options
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(ConfigOption::from)
            .collect()
    }

    /// Would [`Self::set_config_option`]`(key, value)` pass the local checks
    /// now (the option exists, the value is listed)? The refusal text otherwise.
    pub fn check_option(&self, key: &str, value: &str) -> Result<(), String> {
        let opts = self.options.lock().unwrap_or_else(|p| p.into_inner());
        let value = if self.antigravity.is_some() && key == "model" {
            crate::antigravity::normalize_model_for_options(value, &opts)
        } else {
            value
        };
        resolve(&opts, key, value).map(drop)
    }

    /// `session/set_config_option` (75 §8): `key` is an option id or the
    /// alias `model` / `effort` (see [`resolve`]). A missing option or an
    /// unlisted value is refused with the list before anything reaches the
    /// harness; a harness error carries the option's values. The response
    /// refreshes [`Self::options`], which is returned.
    pub async fn set_config_option(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Vec<ConfigOption>, String> {
        let current = self
            .options
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let value = if self.antigravity.is_some() && key == "model" {
            crate::antigravity::normalize_model_for_options(value, &current)
        } else {
            value
        };
        let fresh = set_option(&self.cx, &self.session, &current, key, value).await?;
        *self.options.lock().unwrap_or_else(|p| p.into_inner()) = fresh;
        Ok(self.options())
    }

    /// The harness's session id.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session.0
    }

    /// Whether `session/load` was used (resume honoured).
    #[must_use]
    pub fn resumed(&self) -> bool {
        self.resumed
    }

    /// `initialize.agentCapabilities.promptCapabilities` advertised by the harness.
    #[must_use]
    pub fn prompt_capabilities(&self) -> &agent_client_protocol::v1::schema::PromptCapabilities {
        &self.prompt_capabilities
    }

    /// One `session/prompt` with a single text block; see [`Self::prompt_blocks`].
    pub fn prompt(&self, text: String) -> Turn {
        self.prompt_blocks(vec![ContentBlock::from(text)])
    }

    /// One `session/prompt` carrying arbitrary ACP `ContentBlock`s; the returned
    /// future resolves with the stop reason string (`end_turn` …) and the
    /// response's token usage, or `Err(text)` on transport failure. Await it
    /// from a task, never from inside an SDK handler. Dropping it cancels the
    /// request.
    pub fn prompt_blocks(&self, blocks: Vec<ContentBlock>) -> Turn {
        let cx = self.cx.clone();
        let session = self.session.clone();
        Box::pin(async move {
            let r = cx
                .send_request(PromptRequest::new(session, blocks))
                .block_task()
                .await
                .map_err(|e| error_text(&e))?;
            Ok((stop_reason(r.stop_reason), r.usage))
        })
    }

    /// Harness-native mid-turn steering capability detected at `initialize`.
    #[must_use]
    pub fn native_steer(&self) -> Option<crate::steer_native::NativeSteer> {
        self.native_steer
    }

    /// Deliver a mid-turn steer without `session/cancel` when supported by the
    /// connected harness; returns `None` if the harness does not support native
    /// steering (caller falls back to cancel + re-prompt).
    #[must_use]
    pub fn steer(&self, text: String) -> Option<crate::steer_native::SteerDelivery> {
        match self.native_steer? {
            crate::steer_native::NativeSteer::ExtensionMethod => {
                Some(crate::steer_native::SteerDelivery::Extension(
                    crate::steer_native::send_extension_steer(
                        self.cx.clone(),
                        self.session.clone(),
                        text,
                    ),
                ))
            }
            crate::steer_native::NativeSteer::ClaudePromptQueueing
            | crate::steer_native::NativeSteer::AntigravityConcurrentPrompt => Some(
                crate::steer_native::SteerDelivery::ConcurrentPrompt(self.prompt(text)),
            ),
        }
    }

    /// `session/cancel` notification; the in-flight prompt then resolves `cancelled`.
    pub fn cancel(&self) -> Result<(), String> {
        self.cx
            .send_notification(CancelNotification::new(self.session.clone()))
            .map_err(|e| error_text(&e))
    }

    /// `session/cancel` for a child session the harness announced with
    /// `capabilities.cancel` (141 §7.1, RFD); `child` is its external id.
    /// The harness decides what cancelling means for it; theuth only asks.
    pub fn cancel_session(&self, child: &str) -> Result<(), String> {
        self.cx
            .send_notification(CancelNotification::new(SessionId::new(child)))
            .map_err(|e| error_text(&e))
    }

    /// End the connection; kills the process group.
    pub fn close(self) {
        if let Ok(mut guard) = self.shutdown.lock() {
            guard.take();
        }
    }
}

/// The active model in a harness's session `configOptions` (06 §8.2): the
/// current value of the `model`-category select, else of the first select
/// whose id or name mentions "model" (a harness without categories). The raw
/// value (`anthropic/claude-opus-4-8`), not its display name. Both omp and
/// opencode report `{"id":"model","category":"model","type":"select"}`.
#[must_use]
pub fn current_model(options: &[SessionConfigOption]) -> Option<String> {
    model_select(options).and_then(select_value)
}

/// The current value of the select option `key` names (see [`find_option`]);
/// `None` when the option is missing or not a select.
fn current_value(options: &[SessionConfigOption], key: &str) -> Option<String> {
    find_option(options, key).ok().and_then(select_value)
}

fn select_value(o: &SessionConfigOption) -> Option<String> {
    match &o.kind {
        SessionConfigKind::Select(s) => Some(s.current_value.0.to_string()),
        _ => None,
    }
}

/// See [`Harness::usage_is_lower_bound`]: `agentInfo.name` contains
/// `opencode` and the version's major part parses below 2.
#[must_use]
pub fn usage_is_lower_bound(agent: Option<&Implementation>) -> bool {
    agent.is_some_and(|a| {
        a.name.to_ascii_lowercase().contains("opencode")
            && a.version
                .trim_start_matches(|c: char| !c.is_ascii_digit())
                .split('.')
                .next()
                .and_then(|major| major.parse::<u32>().ok())
                .is_some_and(|major| major < 2)
    })
}

/// The model select itself (see [`current_model`]).
fn model_select(options: &[SessionConfigOption]) -> Option<&SessionConfigOption> {
    options
        .iter()
        .find(|o| o.category == Some(SessionConfigOptionCategory::Model))
        .or_else(|| {
            options.iter().find(|o| {
                o.id.0.to_ascii_lowercase().contains("model")
                    || o.name.to_ascii_lowercase().contains("model")
            })
        })
}

/// 75 §8: the option `key` names in `options`, by exact id, else by alias —
/// `model` → the model select ([`model_select`]), `effort` | `thought_level` |
/// `thinking` → the `thought_level`-category option (omp `thinking`,
/// opencode `effort`). `Err` names the ids on offer.
fn find_option<'a>(
    options: &'a [SessionConfigOption],
    key: &str,
) -> Result<&'a SessionConfigOption, String> {
    let by_id = options.iter().find(|o| &*o.id.0 == key);
    let (label, found) = match key {
        "model" => ("model", by_id.or_else(|| model_select(options))),
        "effort" | "thought_level" | "thinking" => (
            "effort",
            by_id.or_else(|| {
                options
                    .iter()
                    .find(|o| o.category == Some(SessionConfigOptionCategory::ThoughtLevel))
            }),
        ),
        _ => (key, by_id),
    };
    found.ok_or_else(|| {
        let ids: Vec<&str> = options.iter().map(|o| &*o.id.0).collect();
        format!(
            "this harness offers no {label} option (has: {})",
            ids.join(", ")
        )
    })
}

/// Match a requested model id `want` against a harness's `offered` model values:
/// 1. Exact match (`v == want`).
/// 2. If `want` has a leading `<provider>/` prefix, match an offered value equal
///    to the bare suffix after `/`.
/// 3. Symmetrically, match an offered value whose suffix after leading `<provider>/`
///    equals `want`.
///
/// Fallback matches only succeed when exactly one candidate in `offered` matches;
/// ambiguous or unmatched requests return `None`.
#[must_use]
pub fn match_model_option<'a>(want: &str, offered: &[&'a str]) -> Option<&'a str> {
    if let Some(&exact) = offered.iter().find(|&&v| v == want) {
        return Some(exact);
    }
    let bare = want
        .split_once('/')
        .filter(|(provider, suffix)| !provider.is_empty() && !suffix.is_empty())
        .map(|(_, suffix)| suffix);
    let mut matched: Option<&'a str> = None;
    for &v in offered {
        let stripped_want_match = bare.is_some_and(|b| v == b);
        let stripped_offered_match = v
            .split_once('/')
            .filter(|(provider, suffix)| !provider.is_empty() && !suffix.is_empty())
            .is_some_and(|(_, suffix)| suffix == want);
        if stripped_want_match || stripped_offered_match {
            if matched.is_some() {
                return None;
            }
            matched = Some(v);
        }
    }
    matched
}

/// Resolve `want` against the offered values of the `model` option in `options`,
/// if the harness advertises a select list for it.
fn resolve_model_value(options: &[SessionConfigOption], want: &str) -> Option<String> {
    let o = find_option(options, "model").ok()?;
    let view = ConfigOption::from(o);
    if view.options.is_empty() {
        return None;
    }
    let offered: Vec<&str> = view.options.iter().map(|v| v.value.as_str()).collect();
    match_model_option(want, &offered).map(str::to_owned)
}

/// The request setting `key` to `value` (75 §8), or the refusal: a missing
/// option or a value the option does not list, each naming the list. A
/// boolean option takes `true`/`false`; a select with no listed values takes
/// anything (the harness decides).
fn resolve(
    options: &[SessionConfigOption],
    key: &str,
    value: &str,
) -> Result<(SessionConfigId, SessionConfigOptionValue, String), String> {
    let o = find_option(options, key)?;
    let view = ConfigOption::from(o);
    let offered: Vec<&str> = view.options.iter().map(|v| v.value.as_str()).collect();
    let values = offered.join(", ");
    let v = match &o.kind {
        SessionConfigKind::Boolean(_) => match value {
            "true" | "false" => SessionConfigOptionValue::Boolean {
                value: value == "true",
            },
            _ => {
                return Err(format!(
                    "unknown value `{value}` for {} (has: {values})",
                    view.id
                ));
            }
        },
        _ => {
            let matched = if !offered.is_empty() {
                let is_model =
                    o.category == Some(SessionConfigOptionCategory::Model) || key == "model";
                let found = if is_model {
                    match_model_option(value, &offered)
                } else {
                    offered.iter().copied().find(|&v| v == value)
                };
                found.ok_or_else(|| {
                    format!("unknown value `{value}` for {} (has: {values})", view.id)
                })?
            } else {
                value
            };
            SessionConfigOptionValue::value_id(SessionConfigValueId::new(matched))
        }
    };
    Ok((o.id.clone(), v, values))
}

/// One `session/set_config_option` for `key = value` against `options` (see
/// [`resolve`]); the harness's error text gains the option's values. The
/// response's full option list.
async fn set_option(
    cx: &ConnectionTo<Agent>,
    session: &SessionId,
    options: &[SessionConfigOption],
    key: &str,
    value: &str,
) -> Result<Vec<SessionConfigOption>, String> {
    let (id, v, values) = resolve(options, key, value)?;
    cx.send_request(SetSessionConfigOptionRequest::new(session.clone(), id, v))
        .block_task()
        .await
        .map(|r| r.config_options)
        .map_err(|e| format!("{} (has: {values})", error_text(&e)))
}

/// Wire view of `initialize.authMethods`.
fn auth_methods_info(methods: &[AuthMethod]) -> Vec<AuthMethodInfo> {
    methods
        .iter()
        .filter_map(|m| match m {
            AuthMethod::Agent(a) => Some(AuthMethodInfo {
                id: a.id.0.to_string(),
                name: a.name.clone(),
                kind: AuthMethodKind::Agent,
            }),
            AuthMethod::Terminal(t) => Some(AuthMethodInfo {
                id: t.id.0.to_string(),
                name: t.name.clone(),
                kind: AuthMethodKind::Terminal,
            }),
            _ => None,
        })
        .collect()
}

/// Outcome of choosing an authentication method from `initialize.authMethods`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectedAuth {
    /// Agent-type method: send JSON-RPC `authenticate { methodId }`.
    Agent {
        /// Method id for `AuthenticateRequest`.
        id: String,
        /// Human-readable label for error reporting.
        name: String,
    },
    /// Terminal-type method: the user runs this command in a terminal.
    Terminal {
        /// Full command line to show the user.
        command: String,
    },
}

/// Choose an auth method from `methods`:
/// - An explicit `requested` id wins (and errors if not advertised).
/// - Otherwise the first agent-type method is preferred over terminal methods.
/// - If only terminal methods are advertised, returns [`SelectedAuth::Terminal`]
///   with the command line the user must run.
pub(crate) fn select_auth_method(
    config: Option<&AcpAgentConfig>,
    methods: &[AuthMethod],
    requested: Option<&str>,
) -> Result<SelectedAuth, String> {
    if let Some(id) = requested {
        let Some(found) = methods.iter().find(|m| &*m.id().0 == id) else {
            if methods.is_empty() {
                return Err(format!(
                    "unknown auth method `{id}` (harness advertises no auth methods)"
                ));
            }
            let available: Vec<&str> = methods.iter().map(|m| &*m.id().0).collect();
            return Err(format!(
                "unknown auth method `{id}` (available: {})",
                available.join(", ")
            ));
        };
        return match found {
            AuthMethod::Agent(a) => Ok(SelectedAuth::Agent {
                id: a.id.0.to_string(),
                name: a.name.clone(),
            }),
            AuthMethod::Terminal(t) => Ok(SelectedAuth::Terminal {
                command: terminal_command(config, Some(t)),
            }),
            _ => Err(format!("unsupported auth method `{id}`")),
        };
    }
    if let Some(a) = methods.iter().find_map(|m| match m {
        AuthMethod::Agent(a) => Some(a),
        _ => None,
    }) {
        return Ok(SelectedAuth::Agent {
            id: a.id.0.to_string(),
            name: a.name.clone(),
        });
    }
    if let Some(t) = methods.iter().find_map(|m| match m {
        AuthMethod::Terminal(t) => Some(t),
        _ => None,
    }) {
        return Ok(SelectedAuth::Terminal {
            command: terminal_command(config, Some(t)),
        });
    }
    Err("harness advertises no auth methods".to_owned())
}

/// Open, `initialize`, `session/new`, report, close. Never authenticates.
/// [`PROBE_TIMEOUT`] → `spawn failed: timeout`.
pub async fn probe(transport: Transport, stderr_log: PathBuf) -> ProbeResult {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let attempt = async {
        let config = transport.config().cloned();
        let mut link = match Link::spawn(transport, &stderr_log, tx).await {
            Ok(l) => l,
            Err(status) => return Err((status, Vec::new())),
        };
        let r = link
            .open(
                config.as_ref(),
                &cwd,
                None,
                None,
                &[],
                false,
                None,
                None,
                false,
            )
            .await;
        let auth_methods = auth_methods_info(&link.auth_methods);
        match r {
            Ok(_) => Ok(auth_methods),
            Err(Fail::Login(cmd)) => Err((format!("login required: {cmd}"), auth_methods)),
            Err(Fail::Other(why)) => Err((format!("spawn failed: {why}"), auth_methods)),
        }
    };
    match tokio::time::timeout(PROBE_TIMEOUT, attempt).await {
        Ok(Ok(auth_methods)) => ProbeResult {
            ok: true,
            status: "ok".to_owned(),
            auth_methods,
        },
        Ok(Err((status, auth_methods))) => ProbeResult {
            ok: false,
            status,
            auth_methods,
        },
        Err(_) => ProbeResult {
            ok: false,
            status: "spawn failed: timeout".to_owned(),
            auth_methods: Vec::new(),
        },
    }
}

/// Spawn the transport, `initialize`, pick `method` (or the first agent-type
/// method), send `authenticate` with [`LOGIN_TIMEOUT`], then re-probe and
/// return the fresh status string (the same shape [`probe`] reports).
/// A terminal-only harness returns `login required: <cmd>` so the UI can show
/// the command to run.
pub async fn login(
    transport: Transport,
    stderr_log: PathBuf,
    method: Option<&str>,
) -> Result<String, String> {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let config = transport.config().cloned();
    let (mut link, init) = tokio::time::timeout(PROBE_TIMEOUT, async {
        let mut link = Link::spawn(transport.clone(), &stderr_log, tx).await?;
        let init: InitializeResponse = match link.request(initialize_request()).await {
            Ok(i) => i,
            Err(e) => return Err(format!("initialize failed: {}", link.explain(e).await)),
        };
        Ok((link, init))
    })
    .await
    .map_err(|_| "initialize timed out".to_owned())??;

    match select_auth_method(config.as_ref(), &init.auth_methods, method)? {
        SelectedAuth::Terminal { command } => {
            drop(link);
            Ok(format!("login required: {command}"))
        }
        SelectedAuth::Agent { id, name } => {
            match tokio::time::timeout(LOGIN_TIMEOUT, link.request(AuthenticateRequest::new(id)))
                .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    let why = link.explain(e).await;
                    return Err(format!("authenticate ({name}) failed: {why}"));
                }
                Err(_) => {
                    return Err(format!(
                        "authenticate ({name}) timed out after {} minutes",
                        LOGIN_TIMEOUT.as_secs() / 60
                    ));
                }
            }
            drop(link);
            let fresh = probe(transport, stderr_log).await;
            Ok(fresh.status)
        }
    }
}

/// 06 §8.4: client capabilities — no `fs`, no `terminal`, `auth.terminal`,
/// no `elicitation` (theuth renders no forms; advertising `form` makes
/// opencode cancel the question), `_meta["opencode/child-session-updates"]`
/// so opencode ≥ 2 forwards sub-agent updates (toolCallIds `<child>:<id>`),
/// and `subagents: {}` so an RFD agent announces its children (141 D4, F10).
fn initialize_request() -> InitializeRequest {
    InitializeRequest::new(ProtocolVersion::V1)
        .client_capabilities(
            ClientCapabilities::new()
                .terminal(false)
                .auth(AuthCapabilities::new().terminal(true))
                .subagents(SubagentCapabilities::new())
                .meta(Meta::from_iter([(
                    "opencode/child-session-updates".to_owned(),
                    serde_json::Value::Bool(true),
                )])),
        )
        .client_info(Implementation::new("theuth", platform::version::get()))
}

/// The command line the user must run for one terminal-type auth method: our
/// configured invocation plus the method's `args`, prefixed by its `env`.
/// Without a process (a dial transport) there is nothing to run here: the
/// method's name, or `login`.
fn terminal_command(
    config: Option<&AcpAgentConfig>,
    terminal: Option<&AuthMethodTerminal>,
) -> String {
    let Some(config) = config else {
        return terminal.map_or_else(|| "login".to_owned(), |t| t.name.clone());
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(t) = terminal {
        let mut env: Vec<(&String, &String)> = t.env.iter().collect();
        env.sort_by_key(|(k, _)| *k);
        parts.extend(env.into_iter().map(|(k, v)| format!("{k}={v}")));
    }
    parts.push(config.command().display().to_string());
    parts.extend(config.arguments().iter().cloned());
    if let Some(t) = terminal {
        parts.extend(t.args.iter().cloned());
    }
    parts.join(" ")
}

/// The command line the user must run for the first terminal-type auth method
/// in `methods`.
fn login_command(config: Option<&AcpAgentConfig>, methods: &[AuthMethod]) -> String {
    let terminal = methods.iter().find_map(|m| match m {
        AuthMethod::Terminal(t) => Some(t),
        _ => None,
    });
    terminal_command(config, terminal)
}

/// Serde name of a stop reason (`end_turn`, `cancelled`, …).
/// Merge `_meta.claudeCode.options.plugins = [{"type": "local", "path": "<plugin_dir>"}]`
/// into an existing `_meta` map, preserving all unrelated keys and any existing
/// `claudeCode` options or plugins (idempotent on duplicate path).
#[must_use]
pub fn merge_claude_plugin_meta(base: Option<Meta>, plugin_dir: &Path) -> Meta {
    let mut meta = base.unwrap_or_default();
    let path_str = plugin_dir.to_string_lossy().into_owned();
    let entry = serde_json::json!({
        "type": "local",
        "path": path_str,
    });
    let claude = meta
        .entry("claudeCode".to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !claude.is_object() {
        *claude = serde_json::Value::Object(serde_json::Map::new());
    }
    let options = claude
        .as_object_mut()
        .expect("object")
        .entry("options".to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !options.is_object() {
        *options = serde_json::Value::Object(serde_json::Map::new());
    }
    let plugins = options
        .as_object_mut()
        .expect("object")
        .entry("plugins".to_owned())
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    if !plugins.is_array() {
        *plugins = serde_json::Value::Array(Vec::new());
    }
    let arr = plugins.as_array_mut().expect("array");
    if !arr.contains(&entry) {
        arr.push(entry);
    }
    meta
}

/// Merge `_meta.claudeCode.options.settings.sandbox.enabled = false` and
/// `_meta.claudeCode.options.sandbox.enabled = false` into `_meta` so `claude-agent-acp`
/// passes `{"sandbox":{"enabled":false}}` to Claude Code (via `--settings` or `initialize`)
/// when running inside theuth's outer OS guard (232 §8). Preserves unrelated keys.
#[must_use]
pub fn merge_claude_disable_sandbox_meta(base: Option<Meta>) -> Meta {
    let mut meta = base.unwrap_or_default();
    let claude = meta
        .entry("claudeCode".to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !claude.is_object() {
        *claude = serde_json::Value::Object(serde_json::Map::new());
    }
    let options = claude
        .as_object_mut()
        .expect("object")
        .entry("options".to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !options.is_object() {
        *options = serde_json::Value::Object(serde_json::Map::new());
    }
    let opts_obj = options.as_object_mut().expect("object");

    // 1. `options.sandbox.enabled = false` (Claude Agent SDK direct option)
    let sandbox = opts_obj
        .entry("sandbox".to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !sandbox.is_object() {
        *sandbox = serde_json::Value::Object(serde_json::Map::new());
    }
    sandbox
        .as_object_mut()
        .expect("object")
        .insert("enabled".to_owned(), serde_json::Value::Bool(false));

    // 2. `options.settings.sandbox.enabled = false` (passed as Claude Code `--settings` JSON)
    let settings = opts_obj
        .entry("settings".to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !settings.is_object() {
        *settings = serde_json::Value::Object(serde_json::Map::new());
    }
    let settings_sandbox = settings
        .as_object_mut()
        .expect("object")
        .entry("sandbox".to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !settings_sandbox.is_object() {
        *settings_sandbox = serde_json::Value::Object(serde_json::Map::new());
    }
    settings_sandbox
        .as_object_mut()
        .expect("object")
        .insert("enabled".to_owned(), serde_json::Value::Bool(false));

    meta
}

pub(crate) fn stop_reason(s: StopReason) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "end_turn".to_owned())
}

/// What the connection task's result says about the transport.
fn exit_text(r: Result<Result<(), Error>, tokio::task::JoinError>, closed: &str) -> String {
    match r {
        Ok(Ok(())) => closed.to_owned(),
        Ok(Err(e)) => error_text(&e),
        Err(e) => format!("connection task failed: {e}"),
    }
}

/// `message: data` for the SDK's internal errors, whose `data` is either a
/// string or `{spawned_at, data}` (the spawn failure carries the OS error
/// there); the plain `Display` otherwise.
fn error_text(e: &Error) -> String {
    let detail = match &e.data {
        Some(serde_json::Value::String(s)) => Some(s.as_str()),
        Some(serde_json::Value::Object(o)) => o.get("data").and_then(|d| d.as_str()),
        _ => None,
    };
    match detail {
        Some(d) => format!("{}: {d}", e.message),
        None => e.to_string(),
    }
}

fn open_log(path: &Path) -> Option<File> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match File::options().append(true).create(true).open(path) {
        Ok(f) => Some(f),
        Err(e) => {
            tracing::warn!("acp stderr log {}: {e}", path.display());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{AuthMethodAgent, AuthMethodTerminal};

    #[test]
    fn stop_reasons_are_serde_names() {
        assert_eq!(stop_reason(StopReason::EndTurn), "end_turn");
        assert_eq!(
            stop_reason(StopReason::MaxTurnRequests),
            "max_turn_requests"
        );
        assert_eq!(stop_reason(StopReason::Cancelled), "cancelled");
    }

    /// omp/opencode shape: `category: model` wins over an earlier `mode`
    /// select; without categories the id/name fallback picks the model
    /// select; a boolean or unrelated option yields nothing.
    #[test]
    fn current_model_reads_the_model_select() {
        let opts: Vec<SessionConfigOption> = serde_json::from_value(serde_json::json!([
            {"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":"default",
             "options":[{"value":"default","name":"Default"}]},
            {"id":"model","name":"Model","category":"model","type":"select",
             "currentValue":"anthropic/claude-opus-4-8",
             "options":[{"value":"anthropic/claude-opus-4-8","name":"Claude Opus 4.8"}]}
        ]))
        .unwrap();
        assert_eq!(
            current_model(&opts).as_deref(),
            Some("anthropic/claude-opus-4-8")
        );
        let uncategorised: Vec<SessionConfigOption> = serde_json::from_value(serde_json::json!([
            {"id":"fast","name":"Fast mode","type":"boolean","currentValue":true},
            {"id":"llm","name":"Active model","type":"select","currentValue":"gpt-5.4",
             "options":[{"value":"gpt-5.4","name":"GPT-5.4"}]}
        ]))
        .unwrap();
        assert_eq!(current_model(&uncategorised).as_deref(), Some("gpt-5.4"));
        assert_eq!(current_model(&uncategorised[..1]), None);
        assert_eq!(current_model(&[]), None);
    }

    /// 75 §8: `effort` reaches omp's `thinking` by category; a boolean takes
    /// `true`/`false` only; grouped selects flatten into the view; missing
    /// options and unlisted values are refused naming the list.
    #[test]
    fn resolve_finds_options_by_id_or_alias_and_checks_values() {
        let opts: Vec<SessionConfigOption> = serde_json::from_value(serde_json::json!([
            {"id":"model","name":"Model","category":"model","type":"select","currentValue":"a/x",
             "options":[{"group":"a","name":"A","options":[{"value":"a/x","name":"X"}]},
                        {"group":"b","name":"B","options":[{"value":"b/y","name":"Y","description":"why"}]}]},
            {"id":"thinking","name":"Thinking","category":"thought_level","type":"select","currentValue":"medium",
             "options":[{"value":"low","name":"Low"},{"value":"medium","name":"Medium"}]},
            {"id":"fast","name":"Fast","type":"boolean","currentValue":false}
        ]))
        .unwrap();
        let view: Vec<ConfigOption> = opts.iter().map(ConfigOption::from).collect();
        assert_eq!(view[0].category.as_deref(), Some("model"));
        assert_eq!(
            view[0]
                .options
                .iter()
                .map(|v| v.value.as_str())
                .collect::<Vec<_>>(),
            ["a/x", "b/y"]
        );
        assert_eq!(view[1].category.as_deref(), Some("thought_level"));
        assert_eq!(
            (view[2].current.as_str(), view[2].category.as_deref()),
            ("false", None)
        );

        let (id, v, values) = resolve(&opts, "effort", "low").unwrap();
        assert_eq!((&*id.0, values.as_str()), ("thinking", "low, medium"));
        assert!(matches!(v, SessionConfigOptionValue::ValueId { value } if &*value.0 == "low"));
        assert!(matches!(
            resolve(&opts, "fast", "true").unwrap().1,
            SessionConfigOptionValue::Boolean { value: true }
        ));
        assert_eq!(
            resolve(&opts, "fast", "yes").unwrap_err(),
            "unknown value `yes` for fast (has: true, false)"
        );
        assert_eq!(
            resolve(&opts, "model", "c/z").unwrap_err(),
            "unknown value `c/z` for model (has: a/x, b/y)"
        );
        assert_eq!(
            resolve(&opts[..1], "effort", "low").unwrap_err(),
            "this harness offers no effort option (has: model)"
        );
        assert_eq!(
            resolve(&opts, "mode", "x").unwrap_err(),
            "this harness offers no mode option (has: model, thinking, fast)"
        );
    }

    /// Item C: model option matching handles exact ids, `<provider>/model` against
    /// bare offered ids (agy), bare ids against `<provider>/model` offered ids,
    /// rejects ambiguous bare ids, and never panics on UTF-8 ids.
    #[test]
    fn resolve_model_matches_exact_prefixed_bare_ambiguous_and_utf8() {
        let model_opts = |values: &[&str]| -> Vec<SessionConfigOption> {
            let items: Vec<_> = values
                .iter()
                .map(|v| serde_json::json!({"value": v, "name": v}))
                .collect();
            serde_json::from_value(serde_json::json!([{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": values[0],
                "options": items
            }]))
            .unwrap()
        };
        let resolved_val = |opts: &[SessionConfigOption], want: &str| -> Result<String, String> {
            resolve(opts, "model", want).map(|(_, v, _)| match v {
                SessionConfigOptionValue::ValueId { value } => value.0.to_string(),
                _ => panic!("expected ValueId"),
            })
        };

        // 1. Exact match (both bare and prefixed)
        let agy = model_opts(&["gemini-4-neon", "claude-opus-5-5"]);
        assert_eq!(
            resolved_val(&agy, "gemini-4-neon").unwrap(),
            "gemini-4-neon"
        );
        let mixed = model_opts(&["google/gemini-4-neon", "gemini-4-neon"]);
        assert_eq!(
            resolved_val(&mixed, "google/gemini-4-neon").unwrap(),
            "google/gemini-4-neon"
        );

        // 2. Prefixed request against bare offered (the agy friction)
        assert_eq!(
            resolved_val(&agy, "google/gemini-4-neon").unwrap(),
            "gemini-4-neon"
        );

        // 3. Bare request against prefixed offered (symmetric)
        let prefixed = model_opts(&["google/gemini-4-neon", "anthropic/claude-opus-5-5"]);
        assert_eq!(
            resolved_val(&prefixed, "gemini-4-neon").unwrap(),
            "google/gemini-4-neon"
        );

        // 4. Ambiguous bare request -> refused (None)
        let ambiguous = model_opts(&["google/gemini-4-neon", "vertex/gemini-4-neon"]);
        assert!(
            resolved_val(&ambiguous, "gemini-4-neon").is_err(),
            "ambiguous bare model id must not match"
        );
        // Wrong provider prefix must not cross-match a different provider
        assert!(
            resolved_val(&prefixed, "vertex/gemini-4-neon").is_err(),
            "wrong provider prefix must not match"
        );

        // 5. UTF-8 ids and malformed slash edge cases never panic
        let utf8_bare = model_opts(&["モデル-α", "élan-β"]);
        assert_eq!(
            resolved_val(&utf8_bare, "日本語/モデル-α").unwrap(),
            "モデル-α"
        );
        let utf8_prefixed = model_opts(&["プロバイダ/モデル-α", "🔥/élan-β"]);
        assert_eq!(
            resolved_val(&utf8_prefixed, "モデル-α").unwrap(),
            "プロバイダ/モデル-α"
        );
        assert!(resolved_val(&utf8_prefixed, "日本語/モデル-α").is_err());
        assert!(resolved_val(&utf8_bare, "/モデル-α").is_err());
        assert!(resolved_val(&utf8_bare, "日本語/").is_err());
        assert!(resolved_val(&utf8_bare, "").is_err());
    }

    #[test]
    fn match_model_option_exact_prefixed_bare_ambiguous_utf8() {
        assert_eq!(
            match_model_option("gemini-4-neon", &["gemini-4-neon", "claude-opus-5-5"]),
            Some("gemini-4-neon")
        );
        assert_eq!(
            match_model_option(
                "google/gemini-4-neon",
                &["google/gemini-4-neon", "gemini-4-neon"]
            ),
            Some("google/gemini-4-neon")
        );
        assert_eq!(
            match_model_option(
                "google/gemini-4-neon",
                &["gemini-4-neon", "claude-opus-5-5"]
            ),
            Some("gemini-4-neon")
        );
        assert_eq!(
            match_model_option(
                "gemini-4-neon",
                &["google/gemini-4-neon", "anthropic/claude-opus-5-5"]
            ),
            Some("google/gemini-4-neon")
        );
        assert_eq!(
            match_model_option(
                "gemini-4-neon",
                &["google/gemini-4-neon", "vertex/gemini-4-neon"]
            ),
            None
        );
        assert_eq!(
            match_model_option("日本語/モデル-α", &["モデル-α", "élan-β"]),
            Some("モデル-α")
        );
        assert_eq!(
            match_model_option("モデル-α", &["プロバイダ/モデル-α", "🔥/élan-β"]),
            Some("プロバイダ/モデル-α")
        );
        assert_eq!(
            match_model_option("モデル-α", &["プロバイダ/モデル-α", "別/モデル-α"]),
            None
        );
        assert_eq!(match_model_option("/モデル-α", &["モデル-α"]), None);
        assert_eq!(match_model_option("日本語/", &["モデル-α"]), None);
        assert_eq!(match_model_option("", &["モデル-α"]), None);
        assert_eq!(match_model_option("gemini-4-neon", &[]), None);
    }

    /// A recorded frame (crates/acp/fixtures, live smoke 2026-10-03).
    fn fixture(version: &str, name: &str) -> serde_json::Value {
        let path = format!(
            "{}/fixtures/opencode-{version}/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(&path).expect(&path)).expect(&path)
    }

    fn options_of(result: &serde_json::Value) -> Vec<SessionConfigOption> {
        serde_json::from_value(result["configOptions"].clone()).unwrap()
    }

    /// 06 §8.4, recorded from `opencode acp` 2.0.22 and 1.18.30: `agentInfo`
    /// decides the usage semantics (2.x a turn sum, 1.x a lower bound);
    /// `session/new` announces `model` + `mode` on both, `effort` on 2.x from
    /// the start and on 1.x only once the model has variants; the model is
    /// set with `set_config_option {configId: "model"}` and the effort
    /// `high` resolves on both after that, while `medium` (a theuth effort
    /// no variant matches) is a refusal naming the list — the connect logs
    /// it and keeps the default.
    #[test]
    fn opencode_fixtures_initialize_and_config_options() {
        for (version, lower) in [("2.0.22", false), ("1.18.30", true)] {
            let init: InitializeResponse =
                serde_json::from_value(fixture(version, "initialize.result.json")).unwrap();
            let agent = init.agent_info.as_ref().unwrap();
            assert_eq!(
                (agent.name.as_str(), agent.version.as_str()),
                ("OpenCode", version)
            );
            assert_eq!(usage_is_lower_bound(Some(agent)), lower, "{version}");
            assert!(init.agent_capabilities.load_session);

            let fresh = options_of(&fixture(version, "session_new.result.json"));
            let ids: Vec<&str> = fresh.iter().map(|o| &*o.id.0).collect();
            assert!(
                ids.starts_with(&["model"]) && ids.contains(&"mode"),
                "{ids:?}"
            );
            assert_eq!(ids.contains(&"effort"), version == "2.0.22", "{version}");
            assert_ne!(
                current_model(&fresh).as_deref(),
                Some("anthropic/claude-haiku-4-5")
            );
            let (id, v, _) = resolve(&fresh, "model", "anthropic/claude-haiku-4-5").unwrap();
            assert_eq!(&*id.0, "model");
            let sent = fixture(version, "set_config_option.model.request.json");
            assert_eq!(serde_json::to_value(&v).unwrap()["value"], sent["value"]);
            assert_eq!(sent["configId"], "model");

            let switched = options_of(&fixture(version, "set_config_option.model.result.json"));
            assert_eq!(
                current_model(&switched).as_deref(),
                Some("anthropic/claude-haiku-4-5")
            );
            let (id, _, values) = resolve(&switched, "effort", "high").unwrap();
            assert_eq!(&*id.0, "effort");
            assert!(
                values.contains("high") && values.contains("max"),
                "{values}"
            );
            assert_eq!(
                resolve(&switched, "effort", "medium").unwrap_err(),
                format!("unknown value `medium` for effort (has: {values})")
            );
            assert_eq!(current_value(&switched, "mode").as_deref(), Some("build"));
        }
        // 2.x asked for `high` from `default`; 1.x already sat on `high`
        // after the model switch, so no request went out (see connect).
        let after = options_of(&fixture("2.0.22", "set_config_option.effort.result.json"));
        assert_eq!(current_value(&after, "effort").as_deref(), Some("high"));
        assert_eq!(
            fixture("2.0.22", "set_config_option.effort.request.json")["value"],
            "high"
        );
        let v1 = options_of(&fixture("1.18.30", "set_config_option.model.result.json"));
        assert_eq!(current_value(&v1, "effort").as_deref(), Some("high"));
    }

    /// 141 D4, parity row 1: `initialize` advertises `subagents: {}` next to
    /// the opencode `_meta` flag; still no `fs`, `terminal` or `elicitation`.
    #[test]
    fn initialize_advertises_subagents_and_opencode_child_updates() {
        let v = serde_json::to_value(initialize_request()).unwrap();
        let caps = &v["clientCapabilities"];
        assert_eq!(caps["subagents"], serde_json::json!({}));
        assert_eq!(caps["_meta"]["opencode/child-session-updates"], true);
        assert_eq!(caps["terminal"], false);
        assert_eq!(caps["auth"]["terminal"], true);
        assert!(
            caps.get("elicitation")
                .is_none_or(serde_json::Value::is_null)
        );
        assert!(caps.get("fs").is_none_or(|fs| fs["readTextFile"] != true));
        assert_eq!(v["clientInfo"]["name"], "theuth");
    }

    /// 2.x permission asks carry `diff` content and `locations` (06 §8.4)
    /// and may name a sub-agent's call; option ids are unchanged since 1.x.
    #[test]
    fn permission_fixtures_deserialize_with_diff_and_locations() {
        let v2 = fixture("2.0.22", "request_permission.diff.json");
        let r: RequestPermissionRequest = serde_json::from_value(v2["params"].clone()).unwrap();
        assert!(r.tool_call.tool_call_id.0.contains(':'));
        assert_eq!(
            r.tool_call.fields.kind,
            Some(agent_client_protocol::v1::schema::ToolKind::Edit)
        );
        let content = r.tool_call.fields.content.as_deref().unwrap();
        assert!(matches!(
            content[0],
            agent_client_protocol::v1::schema::ToolCallContent::Diff { .. }
        ));
        assert_eq!(
            r.tool_call.fields.locations.as_deref().unwrap()[0].path,
            Path::new("/tmp/oc2-smoke/work/hello.txt")
        );
        for version in ["2.0.22", "1.18.30"] {
            let v = fixture(version, "request_permission.execute.json");
            let r: RequestPermissionRequest = serde_json::from_value(v["params"].clone()).unwrap();
            let ids: Vec<&str> = r.options.iter().map(|o| &*o.option_id.0).collect();
            assert_eq!(ids, ["once", "always", "reject"], "{version}");
            assert_eq!(
                r.tool_call.fields.kind,
                Some(agent_client_protocol::v1::schema::ToolKind::Execute)
            );
        }
    }

    /// The recorded `PromptResponse.usage` of both versions deserializes with
    /// the unstable feature on and sums to `totalTokens`; `usage_update`
    /// carries `used`/`size`/`cost` on both.
    #[test]
    fn usage_fixtures_deserialize() {
        use agent_client_protocol::v1::schema::{PromptResponse, UsageUpdate};
        for version in ["2.0.22", "1.18.30"] {
            let r: PromptResponse =
                serde_json::from_value(fixture(version, "prompt.result.json")).unwrap();
            assert_eq!(stop_reason(r.stop_reason), "end_turn");
            let u = r.usage.unwrap();
            assert_eq!(
                u.input_tokens
                    + u.output_tokens
                    + u.thought_tokens.unwrap_or(0)
                    + u.cached_read_tokens.unwrap_or(0)
                    + u.cached_write_tokens.unwrap_or(0),
                u.total_tokens,
                "{version}"
            );
            let n: SessionNotification = serde_json::from_value(
                fixture(version, "usage_update.notification.json")["params"].clone(),
            )
            .unwrap();
            let SessionUpdate::UsageUpdate(UsageUpdate {
                used, size, cost, ..
            }) = n.update
            else {
                panic!("usage_update expected");
            };
            assert!(used > 0 && size == 200_000, "{version}: {used}/{size}");
            assert_eq!(cost.unwrap().currency, "USD");
        }
    }

    #[test]
    fn login_command_appends_terminal_method() {
        let config = AcpAgentConfig::new("codex-acp").arg("--acp");
        let mut term = AuthMethodTerminal::new("login", "Log in");
        term.args = vec!["--login".into()];
        term.env = [("A".to_owned(), "1".to_owned())].into();
        let methods = vec![
            AuthMethod::Agent(AuthMethodAgent::new("oauth", "OAuth")),
            AuthMethod::Terminal(term),
        ];
        assert_eq!(
            login_command(Some(&config), &methods),
            "A=1 codex-acp --acp --login"
        );
        assert_eq!(login_command(Some(&config), &[]), "codex-acp --acp");
        assert_eq!(login_command(None, &methods), "Log in");
        assert_eq!(login_command(None, &[]), "login");
    }

    #[test]
    fn select_auth_method_prefers_explicit_then_agent_then_terminal() {
        let config = AcpAgentConfig::new("codex-acp").arg("--acp");
        let mut term = AuthMethodTerminal::new("cli-login", "Terminal login");
        term.args = vec!["--login".into()];
        term.env = [("A".to_owned(), "1".to_owned())].into();
        let mixed = vec![
            AuthMethod::Terminal(term.clone()),
            AuthMethod::Agent(AuthMethodAgent::new("oauth", "OAuth")),
            AuthMethod::Agent(AuthMethodAgent::new("sso", "Enterprise SSO")),
        ];

        // Agent-type preferred over terminal even when terminal is listed first.
        assert_eq!(
            select_auth_method(Some(&config), &mixed, None),
            Ok(SelectedAuth::Agent {
                id: "oauth".into(),
                name: "OAuth".into(),
            })
        );

        // Explicit id wins — both for a non-first agent method and for a terminal method.
        assert_eq!(
            select_auth_method(Some(&config), &mixed, Some("sso")),
            Ok(SelectedAuth::Agent {
                id: "sso".into(),
                name: "Enterprise SSO".into(),
            })
        );
        assert_eq!(
            select_auth_method(Some(&config), &mixed, Some("cli-login")),
            Ok(SelectedAuth::Terminal {
                command: "A=1 codex-acp --acp --login".into(),
            })
        );

        // Unknown explicit id names the requested id and available methods.
        assert_eq!(
            select_auth_method(Some(&config), &mixed, Some("nope")),
            Err("unknown auth method `nope` (available: cli-login, oauth, sso)".into())
        );

        // Terminal-only returns the command text.
        let terminal_only = vec![AuthMethod::Terminal(term)];
        assert_eq!(
            select_auth_method(Some(&config), &terminal_only, None),
            Ok(SelectedAuth::Terminal {
                command: "A=1 codex-acp --acp --login".into(),
            })
        );

        // Empty list returns a clear error.
        assert_eq!(
            select_auth_method(Some(&config), &[], None),
            Err("harness advertises no auth methods".into())
        );
        assert_eq!(
            select_auth_method(Some(&config), &[], Some("oauth")),
            Err("unknown auth method `oauth` (harness advertises no auth methods)".into())
        );

        // Wire view preserves id, name, and kind.
        assert_eq!(
            auth_methods_info(&mixed),
            vec![
                AuthMethodInfo {
                    id: "cli-login".into(),
                    name: "Terminal login".into(),
                    kind: AuthMethodKind::Terminal,
                },
                AuthMethodInfo {
                    id: "oauth".into(),
                    name: "OAuth".into(),
                    kind: AuthMethodKind::Agent,
                },
                AuthMethodInfo {
                    id: "sso".into(),
                    name: "Enterprise SSO".into(),
                    kind: AuthMethodKind::Agent,
                },
            ]
        );
    }

    /// A dialer that fails never reaches the SDK: no process, the dial text is the error.
    #[derive(Debug)]
    struct Offline;

    #[async_trait::async_trait]
    impl Dialer for Offline {
        async fn dial(&self) -> Result<LineDuplex, String> {
            Err("offline".to_owned())
        }
    }

    #[tokio::test]
    async fn dial_failure_is_the_connect_error() {
        let dir = std::env::temp_dir().join(format!("theuth-acp-dial-{}", std::process::id()));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let r = Harness::connect(
            Connect {
                transport: Transport::Dial(Arc::new(Offline)),
                cwd: dir.clone(),
                resume: None,
                stderr_log: dir.join("acp-offline.log"),
                meta: None,
                model: None,
                effort: None,
                mcp_servers: Vec::new(),
                harness_key: None,
                claude_plugin_dir: None,
            },
            tx,
        )
        .await;
        assert!(r.as_ref().is_err_and(|e| e.contains("offline")), "{r:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn scratch(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("theuth-acp-{tag}-{}", std::process::id()))
    }

    fn connect_to(transport: Transport, dir: &Path, mcp_servers: Vec<McpServer>) -> Connect {
        Connect {
            transport,
            cwd: dir.to_path_buf(),
            resume: None,
            stderr_log: dir.join("acp.log"),
            meta: None,
            model: None,
            effort: None,
            mcp_servers,
            harness_key: None,
            claude_plugin_dir: None,
        }
    }

    /// 141 §4.3 / §4.5 test 1, parity rows 24–25: a child that exits before
    /// answering `initialize` → the connect error names the status; a child
    /// that answers `initialize` + `session/new` then exits 3 with stderr →
    /// `Update::Closed` carries `exit status: 3` and the stderr tail; a
    /// missing executable is `spawn failed: … No such file …`, never the
    /// bare `process exited`.
    #[cfg(unix)]
    #[tokio::test]
    async fn process_exit_status_and_stderr_reach_the_text() {
        let dir = scratch("exit");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let sh = |script: &str| Transport::Process(AcpAgentConfig::new("sh").arg("-c").arg(script));
        let r = Harness::connect(connect_to(sh("exit 17"), &dir, Vec::new()), tx).await;
        let why = r.as_ref().err().cloned().unwrap_or_default();
        assert!(why.contains("exit status: 17"), "{r:?}");

        // Answer two requests by echoing their ids back, then wait for the
        // sentinel before dying loudly so process exit cannot race `session/new`.
        const SCRIPT: &str = r#"
reply() { i=${1##*\"id\":}; i=${i%%,*}; i=${i%%\}*}; printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$i" "$2"; }
read -r l; reply "$l" '{"protocolVersion":1,"agentCapabilities":{},"authMethods":[]}'
read -r l; reply "$l" '{"sessionId":"s1"}'
while [ ! -e "$1" ]; do sleep 0.01; done
echo "harness fell over" >&2
exit 3
"#;
        let die = dir.join("die");
        let dying = Transport::Process(
            AcpAgentConfig::new("sh")
                .arg("-c")
                .arg(SCRIPT)
                .arg("_")
                .arg(die.to_string_lossy().as_ref()),
        );
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let h = Harness::connect(connect_to(dying, &dir, Vec::new()), tx)
            .await
            .unwrap();
        assert_eq!(h.session_id(), "s1");
        std::fs::write(&die, b"").unwrap();
        let closed = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("closed within 10 s")
            .expect("an update");
        let Update::Closed(text) = closed else {
            panic!("Closed expected, got {closed:?}");
        };
        assert!(
            text.contains("exit status: 3") && text.contains("harness fell over"),
            "{text}"
        );

        let bogus = Transport::Process(AcpAgentConfig::new("/nonexistent/theuth-bogus-harness"));
        let p = probe(bogus, dir.join("acp-bogus.log")).await;
        assert!(!p.ok);
        assert!(
            p.status.starts_with("spawn failed:") && p.status.contains("No such file"),
            "{}",
            p.status
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A scripted harness over an in-memory duplex: answers `initialize`
    /// (with `loadSession`) and refuses any `session/new` | `session/load`
    /// that carries `mcpServers`; records every request it saw.
    #[derive(Debug)]
    struct McpAverse {
        seen: Arc<Mutex<Vec<(String, usize)>>>,
    }

    #[async_trait::async_trait]
    impl Dialer for McpAverse {
        async fn dial(&self) -> Result<LineDuplex, String> {
            use futures::{SinkExt, StreamExt};
            let (ours, theirs) = tokio::io::duplex(1 << 16);
            let seen = self.seen.clone();
            tokio::spawn(async move {
                let mut d = crate::mesh::line_duplex(Box::new(theirs));
                while let Some(Ok(line)) = d.incoming.next().await {
                    let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                        continue;
                    };
                    let (Some(id), Some(method)) = (v.get("id"), v["method"].as_str()) else {
                        continue;
                    };
                    let mcp = v["params"]["mcpServers"].as_array().map_or(0, Vec::len);
                    seen.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push((method.to_owned(), mcp));
                    let body = match method {
                        "initialize" => serde_json::json!({"result": {
                            "protocolVersion": 1,
                            "agentCapabilities": {"loadSession": true},
                            "authMethods": [],
                            "agentInfo": {"name": "averse", "version": "0.1"}
                        }}),
                        "session/new" | "session/load" if mcp > 0 => serde_json::json!({"error": {
                            "code": -32603, "message": "mcp servers are not supported here"
                        }}),
                        "session/new" => serde_json::json!({"result": {"sessionId": "fresh"}}),
                        "session/load" => serde_json::json!({"result": {}}),
                        _ => serde_json::json!({"error": {"code": -32601, "message": "nope"}}),
                    };
                    let mut reply = serde_json::json!({"jsonrpc": "2.0", "id": id});
                    reply
                        .as_object_mut()
                        .unwrap()
                        .extend(body.as_object().unwrap().clone());
                    if d.outgoing.send(reply.to_string()).await.is_err() {
                        break;
                    }
                }
            });
            Ok(crate::mesh::line_duplex(Box::new(ours)))
        }
    }

    fn shim() -> McpServer {
        use agent_client_protocol::v1::schema::McpServerStdio;
        McpServer::Stdio(McpServerStdio::new("theuth", "/usr/bin/true"))
    }

    fn requests(seen: &Mutex<Vec<(String, usize)>>) -> Vec<(String, usize)> {
        seen.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// 141 D14: a `session/new` refused with the back-channel is retried
    /// once without it and the session opens; a `session/load` likewise.
    #[tokio::test]
    async fn mcp_back_channel_is_retried_without_on_failure() {
        let dir = scratch("mcp");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let dialer = Arc::new(McpAverse { seen: seen.clone() });
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let h = Harness::connect(
            connect_to(Transport::Dial(dialer.clone()), &dir, vec![shim()]),
            tx,
        )
        .await
        .unwrap();
        assert_eq!(h.session_id(), "fresh");
        assert_eq!(
            requests(&seen),
            [
                ("initialize".to_owned(), 0),
                ("session/new".to_owned(), 1),
                ("session/new".to_owned(), 0)
            ]
        );
        h.close();

        seen.lock().unwrap_or_else(|p| p.into_inner()).clear();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = connect_to(Transport::Dial(dialer), &dir, vec![shim()]);
        c.resume = Some("old".to_owned());
        let h = Harness::connect(c, tx).await.unwrap();
        assert!(h.resumed());
        assert_eq!(h.session_id(), "old");
        assert_eq!(
            requests(&seen),
            [
                ("initialize".to_owned(), 0),
                ("session/load".to_owned(), 1),
                ("session/load".to_owned(), 0)
            ]
        );
        h.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_plugin_meta_merges_and_preserves_existing() {
        let dir = Path::new("/data/harness-plugins/claude-code");
        let fresh = merge_claude_plugin_meta(None, dir);
        assert_eq!(
            serde_json::Value::Object(fresh.clone()),
            serde_json::json!({
                "claudeCode": {
                    "options": {
                        "plugins": [{ "type": "local", "path": "/data/harness-plugins/claude-code" }]
                    }
                }
            })
        );
        // Idempotent when merged a second time.
        let again = merge_claude_plugin_meta(Some(fresh), dir);
        assert_eq!(
            again["claudeCode"]["options"]["plugins"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // Preserves unrelated `_meta` keys, `claudeCode.options` fields, and existing plugins.
        let mut base: Meta = serde_json::from_value(serde_json::json!({
            "theuth": { "model": "opus" },
            "claudeCode": {
                "options": {
                    "strictMcpConfig": true,
                    "plugins": [{ "type": "local", "path": "/other/plugin" }]
                }
            }
        }))
        .unwrap();
        base = merge_claude_plugin_meta(Some(base), dir);
        assert_eq!(base["theuth"]["model"], "opus");
        assert_eq!(base["claudeCode"]["options"]["strictMcpConfig"], true);
        let plugins = base["claudeCode"]["options"]["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 2);
        assert_eq!(plugins[0]["path"], "/other/plugin");
        assert_eq!(plugins[1]["path"], "/data/harness-plugins/claude-code");
    }

    #[derive(Debug)]
    struct ClaudeMetaSpy {
        seen: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    #[async_trait::async_trait]
    impl Dialer for ClaudeMetaSpy {
        async fn dial(&self) -> Result<LineDuplex, String> {
            use futures::{SinkExt, StreamExt};
            let (ours, theirs) = tokio::io::duplex(1 << 16);
            let seen = self.seen.clone();
            tokio::spawn(async move {
                let mut d = crate::mesh::line_duplex(Box::new(theirs));
                while let Some(Ok(line)) = d.incoming.next().await {
                    let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) else {
                        continue;
                    };
                    seen.lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(req.clone());
                    let Some(id) = req.get("id").cloned() else {
                        continue;
                    };
                    let reply = match req["method"].as_str().unwrap_or("") {
                        "initialize" => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": 1,
                                "agentCapabilities": {"loadSession": true},
                                "authMethods": [],
                                "agentInfo": {"name": "claude-agent-acp", "version": "0.113.0"}
                            }
                        }),
                        "session/new" => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {"sessionId": "claude-s1"}
                        }),
                        "session/load" => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {}
                        }),
                        _ => continue,
                    };
                    if d.outgoing.send(reply.to_string()).await.is_err() {
                        break;
                    }
                }
            });
            Ok(crate::mesh::line_duplex(Box::new(ours)))
        }
    }

    #[tokio::test]
    async fn claude_plugin_meta_sent_on_session_new_and_load_via_agent_info() {
        let dir = scratch("claude-meta");
        let plugin_dir = dir.join("harness-plugins/claude-code");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let dialer = Arc::new(ClaudeMetaSpy { seen: seen.clone() });

        // session/new with existing SessionMeta
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = connect_to(Transport::Dial(dialer.clone()), &dir, Vec::new());
        c.meta = Some(crate::SessionMeta {
            model: Some("opus".into()),
            ..Default::default()
        });
        c.claude_plugin_dir = Some(plugin_dir.clone());
        let h = Harness::connect(c, tx).await.unwrap();
        h.close();

        {
            let reqs = seen.lock().unwrap_or_else(|p| p.into_inner());
            let new_req = reqs.iter().find(|r| r["method"] == "session/new").unwrap();
            assert_eq!(new_req["params"]["_meta"]["theuth"]["model"], "opus");
            assert_eq!(
                new_req["params"]["_meta"]["claudeCode"]["options"]["plugins"][0]["path"],
                plugin_dir.to_string_lossy().as_ref()
            );
        }

        // session/load also carries _meta.claudeCode.options.plugins
        seen.lock().unwrap_or_else(|p| p.into_inner()).clear();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = connect_to(Transport::Dial(dialer), &dir, Vec::new());
        c.resume = Some("claude-s1".into());
        c.claude_plugin_dir = Some(plugin_dir.clone());
        let h = Harness::connect(c, tx).await.unwrap();
        assert!(h.resumed());
        h.close();

        {
            let reqs = seen.lock().unwrap_or_else(|p| p.into_inner());
            let load_req = reqs.iter().find(|r| r["method"] == "session/load").unwrap();
            assert_eq!(
                load_req["params"]["_meta"]["claudeCode"]["options"]["plugins"][0]["path"],
                plugin_dir.to_string_lossy().as_ref()
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn claude_disable_inner_sandbox_meta_sent_on_new_and_load() {
        let dir = scratch("claude-nosandbox");
        let plugin_dir = dir.join("harness-plugins/claude-code");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let dialer = Arc::new(ClaudeMetaSpy { seen: seen.clone() });

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = connect_to(Transport::Dial(dialer.clone()), &dir, Vec::new());
        c.claude_plugin_dir = Some(plugin_dir.clone());
        let h = Harness::connect_with_disable_inner_sandbox(c, tx, true)
            .await
            .unwrap();
        h.close();

        {
            let reqs = seen.lock().unwrap_or_else(|p| p.into_inner());
            let new_req = reqs.iter().find(|r| r["method"] == "session/new").unwrap();
            assert_eq!(
                new_req["params"]["_meta"]["claudeCode"]["options"]["settings"]["sandbox"]["enabled"],
                serde_json::json!(false)
            );
            assert_eq!(
                new_req["params"]["_meta"]["claudeCode"]["options"]["sandbox"]["enabled"],
                serde_json::json!(false)
            );
            assert_eq!(
                new_req["params"]["_meta"]["claudeCode"]["options"]["plugins"][0]["path"],
                plugin_dir.to_string_lossy().as_ref()
            );
        }

        seen.lock().unwrap_or_else(|p| p.into_inner()).clear();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = connect_to(Transport::Dial(dialer), &dir, Vec::new());
        c.resume = Some("claude-s1".into());
        let h = Harness::connect_with_disable_inner_sandbox(c, tx, true)
            .await
            .unwrap();
        h.close();

        {
            let reqs = seen.lock().unwrap_or_else(|p| p.into_inner());
            let load_req = reqs.iter().find(|r| r["method"] == "session/load").unwrap();
            assert_eq!(
                load_req["params"]["_meta"]["claudeCode"]["options"]["settings"]["sandbox"]["enabled"],
                serde_json::json!(false)
            );
            assert_eq!(
                load_req["params"]["_meta"]["claudeCode"]["options"]["sandbox"]["enabled"],
                serde_json::json!(false)
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
