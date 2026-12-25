//! Tools plugin: the registry every tool lives in, the single approval
//! contract (`Risk → PolicyAction`, 12 §5) every invocation passes through,
//! builtin tools, and MCP-sourced tools (drop-in `<data_dir>/mcp/*.json`,
//! hot-reloaded; `mcp/config.yaml` overrides a tool's [`Risk`] with a [`Gate`]).
//!
//! Public surface consumed by other plugins:
//! - commands on the `"tools"` actor ([`ToolRegistry`]): [`ListTools`], [`Invoke`], [`AppInvoke`], [`InspectTool`], [`DescribeTools`], [`ExternalApproval`], [`RegisterTool`], [`UnregisterTool`], [`RegisterActivity`], [`ActivityRecipient`], [`InstallCommunicationAccess`], [`InstallJournal`], [`RegisterLifecycle`], [`ExpectParticipants`], [`ParticipantsReady`], [`OpenTree`], [`CloseTreeAll`]
//! - commands on the `"approval"` actor ([`Approval`]): [`Resolve`]
//! - commands on the `"ask"` actor ([`AskUser`]): [`AnswerAsk`]
//! - commands on the `"mcp"` actor ([`Mcp`]): [`ListServers`], [`SetGate`], [`Restart`], [`StartServer`], [`AddServer`], [`RemoveServer`], [`AddRepo`], [`SyncMcp`], [`McpLogin`], [`McpLogout`]
//! - commands on the `"jobs"` actor ([`Jobs`]): [`ListJobs`], [`CancelJob`], [`ListTerminals`], [`PtyScreen`], [`PtyInput`], [`CloseSessions`]
//! - events: [`ApprovalRequested`], [`ApprovalResolved`], [`AskRequested`], [`AskResolved`], [`JobEvent`]
//! - activity protocol (47 §4, [`activity`]): the supervisor implements [`Admit`], [`Settle`] and
//!   [`Notice`] and registers an [`ActivitySink`]; producers hold an [`Activity`] guard for the real
//!   lifetime of admitted work and read [`activity::current`] inside an invocation.

use std::sync::Arc;

use futures::future::BoxFuture;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Settings RPC methods and typed clients.
pub mod rpc_settings;
/// Tooling RPC methods and typed clients.
pub mod rpc_tooling;

/// Assemble this plugin's RPC methods.
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([
        rpc_tooling::rpc_module(server.clone()),
        rpc_settings::rpc_module(server),
    ])
    .expect("tools RPC composition")
}

pub mod activity;
pub mod approval;
pub mod approval_describe;
pub mod archive_read;
pub mod ask;
pub mod builtin_profiles;
pub mod builtins;
pub mod categories;
pub mod communication;
pub mod doc;
pub mod docsearch;
pub mod edit;
pub mod effective_tools;
pub mod egress;
mod email;
pub mod fs;
pub mod git;
pub mod glob;
pub mod guard_gate;
pub mod identify;
pub mod images;
pub mod jobs;
pub mod journal;
pub mod mcp;
mod notebook;
pub mod osc_hooks;
pub mod osc_segment;
pub mod proctree;
pub mod profile_offers;
pub mod profiles;
pub mod project_gate;
pub mod pty;
pub mod registry;
pub mod reminder;
pub mod render;
pub mod resources;
mod schema;
pub mod seat;
pub mod secrets;
#[cfg(not(target_os = "ios"))]
pub mod shell;
pub mod shell_registry;
pub mod spawn_wrap;
pub mod terminal_history;
pub mod terminal_log;
#[cfg(all(test, not(target_os = "ios")))]
mod terminal_parity_tests;
pub mod text;
pub mod textref;
pub mod tx;

pub use activity::{
    Activity, ActivitySink, Admission, Admit, Kind, Notice, Operation, OperationId, Rejected,
    Settle, Tracked,
};
pub use approval::{
    AlwaysAskWhy, Approval, ApprovalExplainState, ApprovalExplained, ApprovalId, ApprovalOutlier,
    ApprovalRequested, ApprovalResolved, ApprovalsChanged, Approved, ChatGuest, Decision, Dismiss,
    ForgetSession, GuestOf, IsHumanOnly, PendingApprovals, PendingHumanOnly, RequestHumanOnly,
    Resolve, ResolveBy, ResolveWithReason, SetSubagentGuest, SetTurnGuest, approved,
    approved_scope, ask_human_only, ask_human_only_on, guest_of, pending_human_only,
    set_subagent_guest, set_turn_guest,
};
pub use approval_describe::{describe_approval_args, is_obvious_approval};
pub use ask::{
    Answer, AnswerAsk, AnswerAskBy, AskId, AskRequested, AskResolved, AskUser, Choice, LeaveAsk,
    PendingAsks, Question, late_answer_text,
};
pub use builtin_profiles::{
    BUILTIN_PROFILES, BUNDLED_SKILLS, BuiltinProfileDef, ListedProfile, ProfileSource,
    builtin_profile, builtin_profiles, is_builtin_profile,
};
pub use builtins::{
    BUILTIN_CATEGORY_PREFIX, BuiltinCategory, BuiltinTool, BuiltinsConfig, CATEGORY_ALIASES,
    CategoryAlias, category_alias, category_key, category_of, expand_category_key, guest_turn_deny,
    is_known_category_or_alias, set_hides_group, set_hides_tool,
};
pub use categories::{
    CustomCategoryDef, TOOL_CATEGORY_PREFIX, ToolCategoriesConfig, ToolCategoryInfo,
    default_category_for_group, tool_category_key,
};
pub use communication::{CommunicationAccess, Disabled};
pub use effective_tools::{
    ASK_GROUP_PREFIX, ASK_MCP_PREFIX, CategorySwitchState, ComputedEffectiveTools, DraftToolsInput,
    EffectiveCategorySection, EffectiveGroupRow, EffectiveMcpRow, GroupOverride, McpOverride,
    ON_GROUP_PREFIX, ON_MCP_PREFIX, ON_TOOL_PREFIX, ResolvedEntryState, SessionEffectiveTools,
    ToolEffectiveReason, ToolOverrideKind, ask_group_key, ask_mcp_key, is_override_key,
    on_group_key, on_mcp_key, on_tool_key,
};
pub use jobs::CloseSessions;
#[cfg(not(target_os = "ios"))]
pub use jobs::SetOwnerIdle;
pub use jobs::{
    Adopt, CancelJob, CancelOrigin, InstallActivity, InstallTerminalMesh, JOBS_ACTOR, JobCounts,
    JobEvent, JobExit, JobId, JobView, JobWaitingDetails, Jobs, KillEnvJobs, ListJobs, LiveCounts,
    LiveCountsRow, PauseAllJobs, SessionWaitingDetails, format_terminal_rows,
};
pub use journal::{
    Answerer, InstallJournal, JobKind, JobRow, JobState, Journal, NoopJournal, PtyScreenRow,
    QuestionKind, QuestionRow, QuestionState, WaitKind, WaitRow,
};
pub use mcp::apps::{
    MAX_MCP_APP_HTML_BYTES, MAX_MCP_APP_RESOURCE_BYTES, MCP_APP_MAX_CALLS_PER_WINDOW,
    MCP_APP_MAX_CONCURRENT_CALLS, MCP_APP_MIME_TYPE, MCP_APP_RATE_WINDOW, MCP_APPS_EXTENSION_ID,
    McpAppApprovalPermit, McpAppCallCapture, McpAppCallPermit, McpAppCsp, McpAppRateLimiter,
    McpAppReadResourceResult, McpAppResource, McpAppResourceCache, McpAppToolMeta,
    contains_secret_placeholder as mcp_app_contains_secret_placeholder,
    sanitize_csp as sanitize_mcp_app_csp, take_mcp_app_capture,
    validate_csp_domain as validate_mcp_app_csp_domain,
};
pub use mcp::{
    AddRepo, AddServer, CloseSessionEnvMcp, ListServers, Mcp, McpAuth, McpHomeAction, McpLogin,
    McpLogout, McpProgress, McpServer, McpState, McpTestResult, McpTestStatus, McpToolInfo,
    Progress, ReadAppResource, RemoveServer, RepoInfo, ResolveAppTool, Restart, SetGate,
    SetMcpHome, StartServer, SyncMcp, TestServer, invalidate_session_env_mcp, peers_changed,
    set_machine, set_paired_check,
};
pub use proctree::{PtyThresholds, TreeQuiet};
pub use profile_offers::{
    OFFERS_FILE, OfferRecordOutcome, ProfileOffer, accept_profile_offer, dismiss_profile_offer,
    list_profile_offers, normalize_suggested_profile, offers_path, record_profile_offer,
};
pub use profiles::{
    BASE_TOOLS, GroupState, LoadGroupOutcome, LoadGroupResult, LoadedGroupEvent, PROFILES_DIR,
    Profile, SessionLoadout, SessionSubject, is_base_tool, on_request_menu,
};
pub use pty::{
    AttachWatcher, Cell, CloseOwnerTerminal, Color, DetachWatchers, Key, ListAllTerminals,
    ListRunningOwnerTerminals, ListTerminals, LookupTerminal, OpenOwnerTerminal,
    OwnerTerminalAttach, OwnerTerminalCwd, OwnerTerminalInput, OwnerTerminalResize, PtyAttach,
    PtyAttached, PtyChunk, PtyInput, PtyOut, PtyPage, PtyResize, PtyScreen, PtyScreenReply,
    PtyViewport, ScreenArgs, SendArgs, Signal, Style, StyledRun, TerminalInfo, TerminalMesh,
    TerminalMeta, TerminalOpener, TerminalSummary, TerminalWake, TerminalWatch, WaitArgs,
    parse_terminal_target,
};
pub use registry::{
    ActivityRecipient, AppInvoke, AppInvoked, ApprovalsState, CheckFence, DescribeTools,
    ExternalApproval, ExternalVerdict, FenceChecker, FenceError, GetApprovalUxSettings,
    GetApprovals, GetPtyIdle, HiddenGroups, HiddenTools, InspectTool, InstallCommunicationAccess,
    InstallMcpAccess, Invoke, IsCapRoot, ListPrompts, ListTools, McpAccess, RegisterActivity,
    RegisterFenceChecker, RegisterPrompt, RegisterTool, SetApprovalUxSettings, SetApprovals,
    SetCap, SetCapRoot, SetHidden, SetParent, SetPtyIdle, ToolInspection, ToolRegistry,
    UnregisterPrompt, UnregisterTool, UserActivation,
};
pub use registry::{
    AllowSecretsForSession, AlwaysAskError, AlwaysAskState, BuiltinsSwitchError, BumpHiddenEpoch,
    CheckMcpServerAdmitted, CloseTreeAll, DefaultHiddenCategories, DeleteToolCategory,
    ExpectParticipants, GetAlwaysAsk, HarnessInvoke, HiddenEpoch, InvokeHumanOnly, InvokeMcpApp,
    LOOP_LOCAL_TOOLS, ListBuiltins, ListToolCategories, MCP_SERVER_HIDE_PREFIX, OpenTree,
    ParticipantsReady, RegisterLifecycle, RestoreAlwaysAsk, SetAlwaysAsk, SetBuiltinsDisabled,
    SetDefaultToolCategories, SetMcpCategory, SetToolCategory, UpsertToolCategory, mcp_server_key,
};
pub use registry::{
    Allowlisted, CancelCalls, ComputeEffectiveTools, ContactScoped, EffectiveCap, EffectiveDeny,
    GetEffectiveLoadout, GetLoadout, InstallResources, IsOwnerAbsent, ListToolCatalog, LoadGroup,
    RemoveResources, ResetSessionToolOverrides, RestoreApprovals, RestoreHidden, SetAllowOnly,
    SetDeny, SetLoadout, SetNoLan, SetNonOwnerThread, SetPromoteAfter, SetSessionToolOverride,
    SetTurnCap, SetTurnDeny, mark_non_owner_thread,
};
pub use reminder::{
    CancelReminder, CancelReminders, RearmReminder, ReminderEvent, ReminderView, SetReminder,
};
pub use resources::{CloseAck, CloseTree, TreeOpened};
pub use resources::{Retention, SessionResources};
pub use seat::Seat;
pub use terminal_history::{
    Actor, OscMarkKind, TerminalCommand, TerminalEvent, TerminalFinalize, TerminalHistoryConfig,
    TerminalKind, TerminalRecord, TerminalRecordId, TerminalState, TerminalsConfig,
};
/// 145 §0.5: the cancellation token every [`ToolCx`] carries, re-exported so
/// crates that build a `ToolCx` need no `tokio-util` dependency of their own.
pub use tokio_util::sync::CancellationToken;

/// What a tool body fails with (`Tool::call`'s error); the type a promoted
/// call's future resolves to (145 §2.2).
pub type ToolError = anyhow::Error;

/// Registry name of the [`ToolRegistry`] actor.
pub const REGISTRY_ACTOR: &str = "tools";
/// Registry name of the [`Approval`] actor.
pub const APPROVAL_ACTOR: &str = "approval";
/// Registry name of the [`AskUser`] actor.
pub const ASK_ACTOR: &str = "ask";
/// Registry name of the [`Mcp`] actor.
pub const MCP_ACTOR: &str = "mcp";

/// How much damage a tool can do; the only input to the approval policy.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// Observes only.
    ReadOnly,
    /// Changes state that can be undone or is scoped.
    Mutating,
    /// Irreversible or unbounded (arbitrary shell, delete, network writes).
    Destructive,
}

impl Risk {
    /// The serde name: `read_only` | `mutating` | `destructive`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Mutating => "mutating",
            Self::Destructive => "destructive",
        }
    }
}

impl std::fmt::Display for Risk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Risk {
    type Err = String;

    /// The serde names; anything else names them in the error.
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "read_only" => Ok(Self::ReadOnly),
            "mutating" => Ok(Self::Mutating),
            "destructive" => Ok(Self::Destructive),
            _ => Err(format!(
                "unknown risk `{s}`; use read_only | mutating | destructive"
            )),
        }
    }
}

/// What the model sees for a tool.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ToolSpec {
    /// Unique name. MCP tools register under their remote name, no prefix (01 §1.4).
    pub name: String,
    /// Shown to the model.
    pub description: String,
    /// JSON Schema for the arguments object.
    pub schema: serde_json::Value,
    /// Drives the approval policy.
    pub risk: Risk,
    /// Offered as a direct tool definition even when the runtime is on
    /// (08 §0.4): the floor is the tools that talk to the user or to other
    /// agents; everything that returns data is a runtime function only.
    pub direct: bool,
    /// Python annotation of what the runtime function returns (`ToolOutput::
    /// structured` when set, else the text): `str`, `list[dict]`, `Any`, ...
    pub returns: String,
}

/// Where a registered tool comes from, as an app may *show* it (46 §3.2).
/// Display only: no credential value is in it, and it is not what the tool's
/// identity hashes — that is [`ErasedTool::origin`], which the registry
/// reports as `ToolInspection::identity`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolSource {
    /// Built into this harness or one of its plugins.
    Native {
        /// Harness package version that compiled the tool: a rebuilt native
        /// with the same name and schema is a new binding.
        version: String,
    },
    /// A server entry under `<data_dir>/mcp`.
    Mcp {
        /// Server name (file stem or wrapper key).
        server: String,
        /// The entry, scrubbed ([`McpEntry`]).
        entry: McpEntry,
    },
    /// 216 §8: declared in an external plugin's manifest.
    Plugin {
        /// Plugin name (its folder).
        name: String,
        /// The manifest's `version:`.
        version: String,
    },
}

impl ToolSource {
    /// This build's native origin.
    pub fn native() -> Self {
        Self::Native {
            version: platform::version::get().to_owned(),
        }
    }

    /// Whether this tool comes from an MCP server.
    pub fn is_mcp(&self) -> bool {
        matches!(self, Self::Mcp { .. })
    }
}

/// An MCP server entry as an app may inspect it: what runs / where it is,
/// never credentials. Scrubbed at construction and lossy by design (two
/// entries can display alike and still be different backends; identity
/// tells them apart): vault values → placeholders (37); `env` carries
/// variable *names* only; HTTP headers are omitted entirely; the URL keeps
/// scheme/host/port/path (no userinfo, query or fragment); argv values that
/// follow a credential-looking flag (`--token x`, `--api-key=x`, `-p x`)
/// are masked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum McpEntry {
    /// A child process.
    Stdio {
        /// Unexpanded `command` as written in the entry.
        command: String,
        /// Unexpanded `args`, credential values masked.
        args: Vec<String>,
        /// Absolute working directory; a clone under `mcp/repos/` for a
        /// model-authored integration (46 §5).
        cwd: Option<std::path::PathBuf>,
        /// Environment variable names the entry sets, sorted.
        env: Vec<String>,
        /// Name of the clone under `mcp/repos/` that holds `cwd`, if any:
        /// where an app's source snapshot of a model-authored integration
        /// comes from.
        repo: Option<String>,
    },
    /// A remote server.
    Http {
        /// Endpoint origin and path; userinfo, query and fragment removed.
        url: String,
    },
}

/// A model-requested invocation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCall {
    /// Provider call id, echoed back in the tool response.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Arguments object.
    pub args: serde_json::Value,
    /// Session the call belongs to (persistent shell, cwd, approvals).
    pub session: SessionId,
    /// The caller consumes the output itself (`secret_capture`, 37 §3.2):
    /// publish no events, keep no log, and wait for completion instead of
    /// handing back a background job.
    #[serde(default)]
    pub quiet: bool,
}

/// Result returned to the model. Errors are content, not `Err`: the model
/// must see them.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, kameo::Reply)]
pub struct ToolOutput {
    /// Text handed back to the model.
    pub content: String,
    /// Marks the output as a failure for providers that distinguish.
    pub is_error: bool,
    /// Machine-readable result (MCP `structuredContent`); `None` for text-only tools.
    pub structured: Option<serde_json::Value>,
    /// Files handed to the model as image parts of the tool result (23 §5):
    /// paths, not bytes, like `files` on inputs (17 §2). Empty for most tools.
    #[serde(default)]
    pub files: Vec<std::path::PathBuf>,
}

impl ToolOutput {
    /// Successful output.
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            structured: None,
            files: Vec::new(),
        }
    }
    /// Failed output the model should read.
    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            structured: None,
            files: Vec::new(),
        }
    }
}

/// Per-invocation context.
#[derive(Clone, Debug)]
pub struct ToolCx {
    /// Owning session.
    pub session: SessionId,
    /// Provider call id.
    pub call_id: String,
    /// [`ToolCall::quiet`], copied from the call.
    pub quiet: bool,
    /// Where this session's owners put files (51 §4.5); durable unless the
    /// supervisor installed a private root.
    pub resources: Arc<SessionResources>,
    /// 145 §0.5: cancelled when the turn or the promoted job is cancelled.
    pub cancel: tokio_util::sync::CancellationToken,
    /// 145 §0.4: promote to a job after this long; `None` never.
    pub promote_after: Option<std::time::Duration>,
}

/// What [`Tool::approval_preview`] knows of the call: the key a tool keeps its preview under, so
/// that its [`Tool::call`] (same `session` and `call_id` in [`ToolCx`]) acts on exactly what the
/// card showed.
#[derive(Clone, Debug)]
pub struct PreviewCx {
    /// Owning session.
    pub session: SessionId,
    /// Provider call id.
    pub call_id: String,
}

/// One struct per tool; the schema is derived from `Args`.
#[async_trait::async_trait]
pub trait Tool: Send + Sync + 'static {
    /// Unique tool name.
    const NAME: &'static str;
    /// Risk class for the approval policy.
    const RISK: Risk;
    /// Argument type; its `JsonSchema` is what the model sees.
    type Args: DeserializeOwned + JsonSchema + Send;
    /// Python annotation of the value the runtime hands back: the text unless
    /// `call` fills `ToolOutput::structured`, in which case name its shape.
    const RETURNS: &'static str = "str";
    /// Stay a direct tool definition when the runtime is on (08 §0.4). Only
    /// for tools whose result is not data the model would work on: talking to
    /// the user, spawning and messaging agents.
    const DIRECT: bool = false;
    /// Whether a `{{secret:NAME}}` placeholder in the args is credential
    /// use *by this call*: the gate raises it to `Ask` and the registry
    /// expands it to the value just before `call` (37 §0.4). `false` for a
    /// tool whose arguments are data, not commands to run: `app` commits
    /// source text as an inert artifact, where the placeholder stays literal
    /// until the terminal tool call the artifact later makes consumes it
    /// (46 §6); a search query naming a placeholder must match the literal
    /// text, never expand into the secret and hand it to the matcher (49
    /// §4.4). Expanding earlier would persist the secret and prompt for a
    /// call that never touches it. Output redaction applies either way.
    const CONSUMES_SECRETS: bool = true;

    /// Description shown to the model.
    fn description(&self) -> String;

    /// Session-aware tool spec (defaults to [`ErasedTool::spec`]). Override when a
    /// tool's description or schema depends on the viewing session (for example,
    /// `spawn_subagent` naming the actual child default model for a desk session).
    fn spec_for_session(&self, session: Option<SessionId>) -> ToolSpec {
        let _ = session;
        ToolSpec {
            name: Self::NAME.to_string(),
            description: self.description(),
            schema: serde_json::to_value(schemars::schema_for!(Self::Args)).unwrap_or_default(),
            risk: Self::RISK,
            direct: Self::DIRECT,
            returns: Self::RETURNS.to_owned(),
        }
    }

    /// A call may be promoted to a background job (145 §0.4). `false` for
    /// shell/start/send/wait/screen/jobs/cancel_job (job-shaped), ask_user,
    /// desktop_handoff, secret_request, secret_request_form, approval-shaped
    /// tools, spawn_subagent, send_message (an explicit wait is the caller's).
    fn promotable(&self) -> bool {
        true
    }

    /// Whether [`Tool::credentialed`] can ever answer `true` for this tool
    /// (209 D14): only then are a call's arguments deserialised to ask it, so
    /// every other tool's call costs nothing. Default `false`.
    const CREDENTIALED: bool = false;

    /// Whether this call acts with the user's credentials: the browser
    /// tools answer `true` for an acting call on a site whose sign-in came
    /// from the shared browser profile, or on the user's own tile (209 D14,
    /// §9). The registry then gates the call as at least
    /// [`Risk::Mutating`], so a session capped at `read_only` is refused and
    /// the policy for mutating calls applies. Must be cheap and synchronous;
    /// default `false`. Asked only when [`Tool::CREDENTIALED`] is set.
    fn credentialed(&self, session: SessionId, args: &Self::Args) -> bool {
        let _ = (session, args);
        false
    }

    /// Whether the tool's own card in the transcript is the user's approval (209 §9): the
    /// session's cap still sees [`Tool::RISK`] (a `read_only` cap hides and refuses the tool),
    /// then the policy lookup uses [`Risk::ReadOnly`], so no separate prompt comes before the
    /// card. Only `browser_show_element` sets it: pressing Submit on its card is the approval.
    /// Default `false`.
    const APPROVED_BY_CARD: bool = false;

    /// 210 §7.2 (D10): only the owner, in person, on a surface the owner controls may approve
    /// a call of this tool. The gate keeps it at least `Ask` whatever `tools.approvals`, a
    /// session pin or the policy say (`Deny` still denies); an app activation, the double
    /// ([`approval::ResolveBy`] with a non-human answerer) and a non-owner chat user can never
    /// answer it; it is refused outright in contact turns and in sessions bound to a non-owner
    /// chat thread ([`registry::SetNonOwnerThread`]). Default `false`.
    const HUMAN_ONLY: bool = false;

    /// [`Tool::HUMAN_ONLY`] as the gate reads it when it has no call: a tool may answer from a
    /// setting (221 D17, `send_owner_only`). Must be cheap and synchronous. Default: the constant.
    fn human_only(&self) -> bool {
        Self::HUMAN_ONLY
    }

    /// Whether [`Tool::risk_for`] reads the call's session/arguments to escalate risk above
    /// [`Tool::RISK`]. Default `false`.
    const RISK_PER_CALL: bool = false;

    /// Effective risk for one call: a tool may escalate above [`Tool::RISK`] based on the
    /// calling `session` and `args` (e.g. `cancel_job` closing a terminal the calling session
    /// did not open). Asked only when [`Tool::RISK_PER_CALL`] is set. Must be cheap and
    /// synchronous. Default: [`Tool::RISK`].
    fn risk_for(&self, session: SessionId, args: &Self::Args) -> Risk {
        let _ = (session, args);
        Self::RISK
    }

    /// Whether [`Tool::human_only_for`] / [`Tool::human_only_for_session`] reads the call's
    /// arguments: only then are they deserialised at the gate. Default `false`.
    const HUMAN_ONLY_PER_CALL: bool = false;

    /// [`Tool::human_only`] for one call: a tool may decide from its arguments (221 D17:
    /// `secret_send_create` reads the named connection's `send_owner_only`). Asked only when
    /// [`Tool::HUMAN_ONLY_PER_CALL`] is set. Must be cheap and synchronous. Default:
    /// [`Tool::human_only`].
    fn human_only_for(&self, args: &Self::Args) -> bool {
        let _ = args;
        self.human_only()
    }

    /// Session-aware form of [`Tool::human_only_for`]: used when owner-only gating depends on
    /// whether the calling `session` owns the target (e.g. `cancel_job` on a foreign terminal).
    /// Asked only when [`Tool::HUMAN_ONLY_PER_CALL`] is set. Default: [`Tool::human_only_for`].
    fn human_only_for_session(&self, session: Option<SessionId>, args: &Self::Args) -> bool {
        let _ = session;
        self.human_only_for(args)
    }

    /// Whether [`Tool::approval_preview`] has anything to add: only then are a call's arguments
    /// deserialised for it, so every other tool's ask costs nothing. Default `false`.
    const APPROVAL_PREVIEW: bool = false;

    /// Card details computed before the registry raises this call's approval card (210 §7.3):
    /// `Ok(Some(map))` is merged key by key into the card's args (what every surface renders);
    /// `Err` refuses the call before any card. [`Tool::call`] still gets the model's own args;
    /// a tool that must act on exactly what the card showed keeps the preview under
    /// ([`PreviewCx::session`], [`PreviewCx::call_id`]) and looks it up from [`ToolCx`]. A denied,
    /// timed out or withdrawn card never reaches `call`, so a preview must claim nothing.
    /// Asked only when [`Tool::APPROVAL_PREVIEW`] is set; default none.
    async fn approval_preview(
        &self,
        args: Self::Args,
        cx: PreviewCx,
    ) -> anyhow::Result<Option<serde_json::Map<String, serde_json::Value>>> {
        let _ = (args, cx);
        Ok(None)
    }

    /// Run it.
    async fn call(&self, args: Self::Args, cx: ToolCx) -> anyhow::Result<ToolOutput>;
}

/// Object-safe form stored in the registry; MCP tools implement this directly.
/// The registry's only permission input is `spec().risk` (12 §5).
pub trait ErasedTool: Send + Sync + 'static {
    /// Spec for the model.
    fn spec(&self) -> ToolSpec;
    /// Spec for the model when viewed by `session` (`None` = global/sessionless).
    /// Defaults to [`Self::spec`].
    fn spec_for_session(&self, session: Option<SessionId>) -> ToolSpec {
        let _ = session;
        self.spec()
    }
    /// Origin for display. Natives and plugin tools keep the default.
    fn source(&self) -> ToolSource {
        ToolSource::native()
    }
    /// Opaque fingerprint of where the tool actually runs, hashed with the
    /// name and schema into the identity an app binds to (46 §3.2). Never
    /// exposed, so it may cover the *raw* configuration: MCP hashes the whole
    /// server entry (URL with query, argv, env, headers), so two same-named
    /// tools on different endpoints never share an identity and a rotated
    /// credential conservatively rebinds. Natives: this build's version, so
    /// a rebuilt native with the same name and schema is a new binding.
    fn origin(&self) -> String {
        format!("native:{}", platform::version::get())
    }
    /// [`Tool::CONSUMES_SECRETS`]: `false` only for tools that take an
    /// inert artifact as arguments. MCP tools always consume.
    fn consumes_secrets(&self) -> bool {
        true
    }
    /// [`Tool::promotable`]: `false` for interactive or job-shaped tools.
    /// MCP tools may be promoted.
    fn promotable(&self) -> bool {
        true
    }
    /// [`Tool::credentialed`] on raw args (209 §9); args that do not parse
    /// are not credentialed (the call fails on them anyway). MCP tools keep
    /// the default `false`.
    fn credentialed(&self, session: SessionId, args: &serde_json::Value) -> bool {
        let _ = (session, args);
        false
    }
    /// [`Tool::risk_for`] on raw args; args that do not parse fall back to `base`.
    fn risk_for(&self, session: SessionId, base: Risk, args: &serde_json::Value) -> Risk {
        let _ = (session, args);
        base
    }
    /// [`Tool::APPROVED_BY_CARD`]. MCP tools keep the default `false`.
    fn approved_by_card(&self) -> bool {
        false
    }
    /// [`Tool::human_only`]. MCP tools keep the default `false`.
    fn human_only(&self) -> bool {
        false
    }
    /// [`Tool::human_only_for`] on raw args; args that do not parse fall back to
    /// [`Self::human_only`] (the call fails on them anyway). Default: [`Self::human_only`].
    fn human_only_for(&self, args: &serde_json::Value) -> bool {
        let _ = args;
        self.human_only()
    }
    /// Whether this tool is exposed to the LLM (`ListTools`). MCP tools whose
    /// `_meta.ui.visibility` omits `"model"` (design 246) return `false`.
    fn model_visible(&self) -> bool {
        true
    }
    /// Whether this tool may be invoked by an embedded MCP App view (`tools/call`).
    /// Only MCP tools whose `_meta.ui.visibility` includes `"app"` (or omits it) return `true`.
    fn app_callable(&self) -> bool {
        false
    }
    /// Optional `ui://` resource URI declared on an MCP tool (`_meta.ui.resourceUri`).
    fn mcp_app_resource_uri(&self) -> Option<&str> {
        None
    }
    /// [`Tool::human_only_for_session`] on raw args. Default: [`Self::human_only_for`].
    fn human_only_for_session(&self, session: Option<SessionId>, args: &serde_json::Value) -> bool {
        let _ = session;
        self.human_only_for(args)
    }
    /// [`Tool::approval_preview`] on raw args; args that do not parse have none (the call fails
    /// on them anyway). MCP tools keep the default: none.
    fn approval_preview(
        &self,
        args: &serde_json::Value,
        cx: PreviewCx,
    ) -> BoxFuture<'_, anyhow::Result<Option<serde_json::Map<String, serde_json::Value>>>> {
        let _ = (args, cx);
        Box::pin(std::future::ready(Ok(None)))
    }
    /// Invoke with raw args.
    fn call(
        &self,
        args: serde_json::Value,
        cx: ToolCx,
    ) -> BoxFuture<'_, anyhow::Result<ToolOutput>>;
}

impl<T: Tool> ErasedTool for T {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: T::NAME.to_string(),
            description: self.description(),
            schema: serde_json::to_value(schemars::schema_for!(T::Args)).unwrap_or_default(),
            risk: T::RISK,
            direct: T::DIRECT,
            returns: T::RETURNS.to_owned(),
        }
    }

    fn spec_for_session(&self, session: Option<SessionId>) -> ToolSpec {
        Tool::spec_for_session(self, session)
    }

    fn consumes_secrets(&self) -> bool {
        T::CONSUMES_SECRETS
    }

    fn promotable(&self) -> bool {
        Tool::promotable(self)
    }

    fn credentialed(&self, session: SessionId, args: &serde_json::Value) -> bool {
        T::CREDENTIALED
            && <T::Args as serde::Deserialize>::deserialize(args)
                .is_ok_and(|a| Tool::credentialed(self, session, &a))
    }

    fn risk_for(&self, session: SessionId, base: Risk, args: &serde_json::Value) -> Risk {
        if !T::RISK_PER_CALL {
            return base;
        }
        match <T::Args as serde::Deserialize>::deserialize(args) {
            Ok(a) => base.max(Tool::risk_for(self, session, &a)),
            Err(_) => base,
        }
    }

    fn approved_by_card(&self) -> bool {
        T::APPROVED_BY_CARD
    }

    fn human_only(&self) -> bool {
        Tool::human_only(self)
    }

    fn human_only_for(&self, args: &serde_json::Value) -> bool {
        if !T::HUMAN_ONLY_PER_CALL {
            return Tool::human_only(self);
        }
        match <T::Args as serde::Deserialize>::deserialize(args) {
            Ok(a) => Tool::human_only_for(self, &a),
            Err(_) => Tool::human_only(self),
        }
    }

    fn human_only_for_session(&self, session: Option<SessionId>, args: &serde_json::Value) -> bool {
        if !T::HUMAN_ONLY_PER_CALL {
            return Tool::human_only(self);
        }
        match <T::Args as serde::Deserialize>::deserialize(args) {
            Ok(a) => Tool::human_only_for_session(self, session, &a),
            Err(_) => Tool::human_only(self),
        }
    }

    fn approval_preview(
        &self,
        args: &serde_json::Value,
        cx: PreviewCx,
    ) -> BoxFuture<'_, anyhow::Result<Option<serde_json::Map<String, serde_json::Value>>>> {
        let args = T::APPROVAL_PREVIEW
            .then(|| <T::Args as serde::Deserialize>::deserialize(args).ok())
            .flatten();
        Box::pin(async move {
            match args {
                Some(a) => Tool::approval_preview(self, a, cx).await,
                None => Ok(None),
            }
        })
    }

    fn call(
        &self,
        args: serde_json::Value,
        cx: ToolCx,
    ) -> BoxFuture<'_, anyhow::Result<ToolOutput>> {
        Box::pin(async move {
            let args: T::Args = serde_json::from_value(args)
                .map_err(|e| anyhow::anyhow!("invalid arguments for {}: {e}", T::NAME))?;
            Tool::call(self, args, cx).await
        })
    }
}

/// Shared handle type stored in the registry.
pub type DynTool = Arc<dyn ErasedTool>;

/// What the gate does for a risk class. Ordered `Allow < Ask < Deny` so a
/// caller can only ever raise it (`action.max(Ask)`, 37 §0.4).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default, JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PolicyAction {
    /// Run without asking.
    Allow,
    /// Publish [`ApprovalRequested`] and wait for [`Resolve`].
    #[default]
    Ask,
    /// Refuse; the model sees an error output.
    Deny,
}

/// One line of `mcp/config.yaml`: a [`Risk`] that overrides the remote tool's
/// annotations, or `off` (tool unregistered / server not connected). Not a
/// second policy: the risk still goes through `tools.policy` (12 §5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Gate {
    /// [`Risk::ReadOnly`].
    ReadOnly,
    /// [`Risk::Mutating`].
    Mutating,
    /// [`Risk::Destructive`].
    Destructive,
    /// Hidden from the model; on a server line, not connected.
    Off,
}

impl Gate {
    /// The risk this line assigns; `None` for [`Gate::Off`].
    pub fn risk(self) -> Option<Risk> {
        match self {
            Gate::ReadOnly => Some(Risk::ReadOnly),
            Gate::Mutating => Some(Risk::Mutating),
            Gate::Destructive => Some(Risk::Destructive),
            Gate::Off => None,
        }
    }
}

/// When to call the title model for approval explanations (design doc 239 §C).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalExplainMode {
    /// One title-model call per group (+ individual outliers) and per ungrouped card.
    #[default]
    Group,
    /// One title-model call per pending approval card.
    Each,
    /// Never run automatic approval explanations.
    Off,
}

impl ApprovalExplainMode {
    /// YAML / snake_case string spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Group => "group",
            Self::Each => "each",
            Self::Off => "off",
        }
    }
}

/// `tools.approval_ux` config section & RPC wire struct (design doc 239 §C).
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(default)]
pub struct ApprovalUxSettings {
    /// Group pending approvals of the same tool & risk tier (read_only / mutating only). Default: true.
    pub group_similar: bool,
    /// Minimum calls required to form a group (2..=20). Default: 3.
    pub min_group_size: u32,
    /// Collect window in milliseconds, shared with secret-read batching (0..=30_000). Default: 1500.
    pub collect_window_ms: u64,
    /// Collapse groups larger than this many calls (2..=50). Default: 5.
    pub collapse_after: u32,
    /// When to call the title model: `group` | `each` | `off`. Default: `group`.
    pub explain_mode: ApprovalExplainMode,
    /// Whether calls flagged as outliers by a group explanation get their own sentence. Default: true.
    pub explain_flagged: bool,
    /// Skip model calls for obvious calls (single-path reads/writes, ls, git status, etc.). Default: true.
    pub skip_obvious: bool,
}

impl Default for ApprovalUxSettings {
    fn default() -> Self {
        Self {
            group_similar: true,
            min_group_size: 3,
            collect_window_ms: 1500,
            collapse_after: 5,
            explain_mode: ApprovalExplainMode::Group,
            explain_flagged: true,
            skip_obvious: true,
        }
    }
}

impl ApprovalUxSettings {
    /// Validate bounds before persisting or applying.
    pub fn validate(&self) -> Result<(), String> {
        if !(2..=20).contains(&self.min_group_size) {
            return Err(format!(
                "min_group_size must be between 2 and 20 (got {})",
                self.min_group_size
            ));
        }
        if self.collect_window_ms > 30_000 {
            return Err(format!(
                "collect_window_ms must be <= 30000 (got {})",
                self.collect_window_ms
            ));
        }
        if !(2..=50).contains(&self.collapse_after) {
            return Err(format!(
                "collapse_after must be between 2 and 50 (got {})",
                self.collapse_after
            ));
        }
        Ok(())
    }
}

/// `tools` config section.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolsConfig {
    /// Policy per risk class.
    pub policy: Policy,
    /// `false` never prompts: every `ask` (policy or MCP gate) runs as
    /// `allow`; `deny` still denies. Written back by [`SetApprovals`].
    pub approvals: bool,
    /// Explained and grouped approval UX settings (`tools.approval_ux`, design doc 239).
    #[serde(default)]
    pub approval_ux: ApprovalUxSettings,
    /// Seconds to wait for a human before denying.
    pub approval_timeout_secs: u64,
    /// Seconds `ask_user` waits for answers before giving up.
    pub ask_timeout_secs: u64,
    /// Seconds `shell` waits for a job to exit before replying with a stub
    /// instead of the output; `0` makes every command a stub.
    pub job_grace_secs: u64,
    /// Seconds a job may run before its process group is killed.
    pub job_timeout_secs: u64,
    /// `start`'s readiness deadline when `ready` gives no `timeout` (22 §6).
    pub pty_ready_timeout_secs: u64,
    /// Seconds a PTY job's screen must stay unchanged before the model is
    /// woken with `<job_idle>` (61 §1.6); `start.idle_secs` overrides per job.
    pub pty_idle_secs: u64,
    /// Longest delay `remind_me_in` accepts, in seconds (14 as-built 2026-09-23).
    pub reminder_max_secs: u64,
    /// Seed each session shell's `PATH` from the user's login shell (so
    /// tools installed by rc files are found); `THEUTH_NO_LOGIN_PATH=1` also
    /// turns it off.
    pub login_path: bool,
    /// Program for `start`'s PTY jobs instead of the platform default
    /// (`$SHELL`; `pwsh.exe` else `powershell.exe` on Windows — 58 §0.3).
    pub pty_shell: Option<std::path::PathBuf>,
    /// 155 §6.4: after a model `send()`, seconds with neither a screen change
    /// nor process-tree movement before `<job_idle why="no reaction to
    /// input">`; `0` = off.
    pub pty_reaction_secs: u64,
    /// 155 §6.2: a PTY job's process tree using more than this percent of one
    /// core over a one-second sample counts as busy (no `<job_idle>`).
    pub pty_tree_cpu_pct: u8,
    /// 206: the harness-wide builtin switch (`tools.builtins.disabled`).
    pub builtins: BuiltinsConfig,
    /// High-level tool categories, assignments and new-session defaults.
    #[serde(default)]
    pub categories: ToolCategoriesConfig,
    /// 219 §3.1: harness-wide always-ask entries (`tools.always_ask`): registered tool
    /// names or [`registry::mcp_server_key`]s whose calls always raise a human card.
    pub always_ask: Vec<String>,
    /// Per-file copy-on-write action transaction backups and retention (`tools.tx`).
    #[serde(default)]
    pub tx: tx::TxConfig,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            policy: Policy::default(),
            approvals: true,
            approval_ux: ApprovalUxSettings::default(),
            approval_timeout_secs: 300,
            ask_timeout_secs: 1800,
            job_grace_secs: 3,
            job_timeout_secs: 1800,
            pty_ready_timeout_secs: 30,
            pty_idle_secs: 60,
            reminder_max_secs: 86_400,
            login_path: true,
            pty_shell: None,
            always_ask: Vec::new(),
            pty_reaction_secs: 10,
            pty_tree_cpu_pct: 2,
            builtins: BuiltinsConfig::default(),
            categories: ToolCategoriesConfig::default(),
            tx: tx::TxConfig::default(),
        }
    }
}

/// Risk → action.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    /// For [`Risk::ReadOnly`].
    pub read_only: PolicyAction,
    /// For [`Risk::Mutating`].
    pub mutating: PolicyAction,
    /// For [`Risk::Destructive`].
    pub destructive: PolicyAction,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            read_only: PolicyAction::Allow,
            mutating: PolicyAction::Ask,
            destructive: PolicyAction::Ask,
        }
    }
}

impl Policy {
    /// Look up the action for a risk class.
    pub fn action(&self, risk: Risk) -> PolicyAction {
        match risk {
            Risk::ReadOnly => self.read_only,
            Risk::Mutating => self.mutating,
            Risk::Destructive => self.destructive,
        }
    }
}

/// Declare contracts before any tool producer starts; repeated calls keep job state.
pub async fn declare_wire(rt: &runtime::Runtime) -> anyhow::Result<()> {
    use std::collections::{HashMap, HashSet};
    use wire::{EventInput, RuntimeWire as _, WireEvent as _};

    rt.register_wire_event::<ApprovalRequested>().await?;
    rt.register_wire_event::<ApprovalResolved>().await?;
    rt.register_wire_event::<ApprovalsChanged>().await?;
    rt.register_wire_event::<ApprovalExplained>().await?;
    rt.register_wire_event::<AskRequested>().await?;
    rt.register_wire_event::<AskResolved>().await?;
    rt.register_wire_event::<McpProgress>().await?;
    rt.register_wire_event::<ReminderEvent>().await?;
    // Borrow job ids for lookups: only a kernel Started needs to copy its key.
    let mut cells: HashMap<SessionId, HashSet<JobId>> = HashMap::new();
    rt.register_wire_event_with::<JobEvent, _>(move |input| {
        let decoded;
        let event = match input {
            EventInput::Typed(event) => event,
            EventInput::Json(json) => {
                decoded = JobEvent::deserialize(json)?;
                &decoded
            }
        };
        let cell = match event {
            JobEvent::Started {
                session, id, name, ..
            } => {
                let cell = name
                    .as_deref()
                    .is_some_and(|n| n.starts_with(jobs::CELL_PREFIX));
                if cell {
                    cells.entry(*session).or_default().insert(id.clone());
                }
                cell
            }
            JobEvent::Output { session, id, .. }
            | JobEvent::Screen { session, id, .. }
            | JobEvent::Idle { session, id, .. } => {
                cells.get(session).is_some_and(|jobs| jobs.contains(id))
            }
            JobEvent::Finished { session, id, .. } => {
                let cell = cells.get_mut(session).is_some_and(|jobs| jobs.remove(id));
                if cells.get(session).is_some_and(HashSet::is_empty) {
                    cells.remove(session);
                }
                cell
            }
        };
        if cell {
            Ok(None)
        } else {
            event.to_json().map(Some)
        }
    })
    .await
}

/// The plugin. Starts [`ToolRegistry`] and [`Approval`], registers builtin
/// tools, then MCP servers from `<data_dir>/mcp` (natives first so they win
/// name clashes).
pub struct ToolsPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for ToolsPlugin {
    fn name(&self) -> &'static str {
        "tools"
    }

    async fn declare_wire(&mut self, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &runtime::Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        seat::set_data_dir(&rt.data_dir);
        let cfg = registry::config(rt)?;
        tx::set_config(cfg.tx);
        let registry = registry::start(rt).await?;
        let _ = registry
            .ask(RegisterPrompt {
                plugin: "tools",
                text: prompt_block(&rt.data_dir),
            })
            .await;
        mcp::start(rt, registry, cfg.policy).await
    }
}

/// The plugin's system-prompt block (07 §4 part 7): where MCP servers and the
/// tool policy live and what an approval means. A function of the data dir
/// only, so it never busts the system cache.
fn prompt_block(data_dir: &std::path::Path) -> String {
    let d = data_dir.display();
    format!(
        "MCP servers are JSON files in {d}/mcp/ (any `mcp.json` shape, one or many servers per file; \
         `$VAR` and `$(cmd)` in command/args/env/url/headers expand through the user's shell). \
         Edit or drop a file and the tools appear or vanish within a second; `add_mcp_server()` and \
         `remove_mcp_server()` (python) do the same from a tool call. {d}/mcp/config.yaml gates risk per server or tool \
         (`servers.<name>.risk` / `servers.<name>.tools.<tool>`: read_only | mutating | destructive | off); \
         a tool named `<server>__<tool>` is one that two servers both offer. \
         Each tool call is allowed, asked of the user, or denied by `tools.policy` in {d}/config.yaml \
         according to its risk; you cannot approve your own calls, and a `denied by policy` result is final. \
         A subagent spawned with `tools: read_only` (or `mutating`) only sees tools at or below that risk; \
         a call above it is `denied: subagent is capped`. \
         Remote servers that answer 401 need the user to log in (`l` on the server in /mcp); you cannot."
    )
}

/// A test scratch directory `theuth-<tag>-*` under `$TMPDIR`, removed on drop
/// — on a passing test and on a panic alike (141 R4: leaked `theuth-*` test
/// dirs filled the shared machine's disk). Bind it before anything that uses
/// the path, so it drops last.
#[cfg(test)]
pub(crate) fn test_dir(tag: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("theuth-{tag}-"))
        .tempdir()
        .unwrap()
}
