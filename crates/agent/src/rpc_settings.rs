use crate as agent;
use agent::rpc_forward as forward;
use agent::rpc_support::RpcServerExt;
#[cfg(not(target_os = "ios"))]
use agent::supervisor::{ChildResumed, HarnessHook, HarnessOptions, ResumeChild, SetHarnessOption};
#[cfg(not(target_os = "ios"))]
use agent::{
    AcpLogin, AddAcp, AwsProfiles, ListAcp, ListAwsProfiles, ListRegistry, RemoveAcp, SetAwsProfile,
};
use agent::{
    AddProvider, AdvisorDefaults, AdvisorStatus, AdvisorStatusOf, Agents, CancelLogin,
    CompactStyle, EndlessConfig, EpochsSettings, EscalateModel, GetCompactStyle, GetEscalateModel,
    GetPolishModel, GetSubagentModel, GetTitleModel, GetVisionModel, ListLogins, ListModels,
    ListProviders, LogConfig, LogIndexStatus, Login, LoginInfo, Logout, MemoryDefaults, ModelInfo,
    ProviderInfo, RefreshProviderModels, RefreshedModels, RemoveProvider, SetAdvisor,
    SetAdvisorDefaults, SetCompactStyle, SetEffort, SetEscalateModel, SetMaxSalvages,
    SetMaxToolRounds, SetModel, SetModelFavorite, SetPolishModel, SetStreamIdle, SetSubagentModel,
    SetSubagentTimeout, SetTitleModel, SetVisionModel, SyncBacklog,
};
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, ask};
use runtime::SessionId;

/// Settings RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait AgentSettingsApi {
    /// The live default compaction style (`agent.compact_style`).
    #[method(name = "compact_style")]
    async fn compact_style(&self) -> RpcResult<CompactStyle>;
    /// Persist `agent.compact_style` and update live sessions.
    #[method(name = "set_compact_style")]
    async fn set_compact_style(&self, style: CompactStyle) -> RpcResult<()>;
    /// Persist `agent.subagents.max_runtime_secs` and use it for newly spawned turns.
    #[method(name = "set_subagent_timeout")]
    async fn set_subagent_timeout(&self, seconds: u64) -> RpcResult<()>;
    /// The owner's harness-wide switch `agent.subagents.exceed_parent`: subagents may get a
    /// broader profile and risk ceiling than their parent.
    #[method(name = "subagents_exceed_parent")]
    async fn subagents_exceed_parent(&self) -> RpcResult<bool>;
    /// Persist `agent.subagents.exceed_parent` and apply it to spawns from now on. Only the
    /// owner's own press: an agent's call (the internal peer), a guest or a forwarded call is
    /// refused.
    #[method(name = "set_subagents_exceed_parent", with_extensions)]
    async fn set_subagents_exceed_parent(&self, on: bool) -> RpcResult<bool>;
    /// Persist `agent.auto_archive` (`enabled`, `after`) and apply it at once: when on,
    /// root chats (not desks, pinned or busy ones) with no event for `after_secs` are
    /// archived now and by the hourly sweep. Under 3600 seconds:
    /// `auto-archive needs at least 1 hour`.
    #[method(name = "set_auto_archive")]
    async fn set_auto_archive(&self, enabled: bool, after_secs: u64) -> RpcResult<()>;
    /// Persist `agent.max_tool_rounds`; new sessions use it.
    #[method(name = "set_max_tool_rounds")]
    async fn set_max_tool_rounds(&self, rounds: u32) -> RpcResult<()>;
    /// Persist `agent.stream_idle_secs`; new sessions use it.
    #[method(name = "set_stream_idle")]
    async fn set_stream_idle(&self, seconds: u64) -> RpcResult<()>;
    /// Persist `agent.max_salvages`; new sessions use it.
    #[method(name = "set_max_salvages")]
    async fn set_max_salvages(&self, count: u32) -> RpcResult<()>;
    /// The live peer-triggered continuation limit (`agent.peer_chain_limit`);
    /// default 256, `0` = no limit.
    #[method(name = "peer_chain_limit")]
    async fn peer_chain_limit(&self) -> RpcResult<u32>;
    /// Persist `agent.peer_chain_limit` and apply it live; `0` = no limit,
    /// values `1..16` are rejected (minimum 16). Returns the stored value.
    #[method(name = "set_peer_chain_limit")]
    async fn set_peer_chain_limit(&self, limit: u32) -> RpcResult<u32>;
    /// 212 §15: persist `agent.status_every`; sessions started from now on use it.
    /// `0` turns the status reminder off; `set_status` stays available.
    #[method(name = "set_status_every")]
    async fn set_status_every(&self, count: u32) -> RpcResult<()>;
    /// 212 §15: persist `agent.knowledge.hint_limit`; sessions started from now on use it.
    /// `0` turns memory hints off.
    #[method(name = "set_hint_limit")]
    async fn set_hint_limit(&self, count: u32) -> RpcResult<()>;
    /// The live title model (`agent.title_model`), if set.
    #[method(name = "title_model")]
    async fn title_model(&self) -> RpcResult<Option<ModelInfo>>;
    /// Persist `agent.title_model`; `None` clears it (titles use the session's model).
    #[method(name = "set_title_model")]
    async fn set_title_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>>;
    /// 194: the live title-call effort (`agent.title_effort`); `None` = no reasoning setting.
    #[method(name = "title_effort")]
    async fn title_effort(&self) -> RpcResult<Option<String>>;
    /// Persist `agent.title_effort`; refused when the title model does not take it; `None`
    /// clears it. Returns the stored value. A title-model change drops an effort it does not take.
    #[method(name = "set_title_effort")]
    async fn set_title_effort(&self, effort: Option<String>) -> RpcResult<Option<String>>;
    /// The live polish model (`voice.polish_model`, 153 §9.2), if set.
    #[method(name = "polish_model")]
    async fn polish_model(&self) -> RpcResult<Option<ModelInfo>>;
    /// Persist `voice.polish_model`; `None` clears it (polish uses the title model, then the session's).
    #[method(name = "set_polish_model")]
    async fn set_polish_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>>;
    /// 194: the live polish effort (`voice.polish_effort`), sent when the polish model answers.
    #[method(name = "polish_effort")]
    async fn polish_effort(&self) -> RpcResult<Option<String>>;
    /// Persist `voice.polish_effort`; refused when the model polish resolves to does not take
    /// it; `None` clears it. Returns the stored value.
    #[method(name = "set_polish_effort")]
    async fn set_polish_effort(&self, effort: Option<String>) -> RpcResult<Option<String>>;
    /// The live vision fallback model (`agent.vision_model`), if set (52 §3.1).
    #[method(name = "vision_model")]
    async fn vision_model(&self) -> RpcResult<Option<ModelInfo>>;
    /// Persist `agent.vision_model`; `None` clears it (no fallback). Rejects
    /// anything but an exact, image-capable catalog entry on a configured
    /// provider; a failed config write is an error and changes nothing.
    #[method(name = "set_vision_model")]
    async fn set_vision_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>>;
    /// 194: the live vision-fallback effort (`agent.vision_effort`); `None` = the model's default.
    #[method(name = "vision_effort")]
    async fn vision_effort(&self) -> RpcResult<Option<String>>;
    /// Persist `agent.vision_effort`; refused when the fallback model does not take it; `None`
    /// clears it. Returns the stored value. Vision Off clears it too.
    #[method(name = "set_vision_effort")]
    async fn set_vision_effort(&self, effort: Option<String>) -> RpcResult<Option<String>>;
    /// The escalation model (`agent.escalate_model`, 57 §0.9: tier 2 of the
    /// local decision oracle) and what a tier-2 call resolves to today.
    #[method(name = "escalate_model")]
    async fn escalate_model(&self) -> RpcResult<EscalateModel>;
    /// Persist `agent.escalate_model`; `None` clears it (inherits the title
    /// model, then the session's model). Rejects an id that is not a catalog
    /// entry; a failed config write is an error and changes nothing.
    #[method(name = "set_escalate_model")]
    async fn set_escalate_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>>;
    /// 194: the live escalation effort (`agent.escalate_effort`), sent when the escalation
    /// model answers a tier-2 call.
    #[method(name = "escalate_effort")]
    async fn escalate_effort(&self) -> RpcResult<Option<String>>;
    /// Persist `agent.escalate_effort`; refused when the effective escalation model does not
    /// take it; `None` clears it. Returns the stored value. Escalation Off clears it too.
    #[method(name = "set_escalate_effort")]
    async fn set_escalate_effort(&self, effort: Option<String>) -> RpcResult<Option<String>>;
    /// The approval explainer model (`agent.approval_model`, design doc 239)
    /// and what an approval explanation resolves to today.
    #[method(name = "approval_model")]
    async fn approval_model(&self) -> RpcResult<agent::ApprovalModel>;
    /// Persist `agent.approval_model`; `None` clears it (inherits the title
    /// model, then the session's model). Rejects an id that is not a catalog
    /// entry; a failed config write is an error and changes nothing.
    #[method(name = "set_approval_model")]
    async fn set_approval_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>>;
    /// 239: the live approval explainer effort (`agent.approval_effort`), sent when
    /// `agent.approval_model` answers an approval explanation.
    #[method(name = "approval_effort")]
    async fn approval_effort(&self) -> RpcResult<Option<String>>;
    /// Persist `agent.approval_effort`; refused when the effective approval model does not
    /// take it; `None` clears it. Returns the stored value. Clearing the model clears it too.
    #[method(name = "set_approval_effort")]
    async fn set_approval_effort(&self, effort: Option<String>) -> RpcResult<Option<String>>;
    /// The knowledge harvester's default model (`agent.knowledge_harvester_model`), if
    /// set; unset = each session harvests with its own model.
    #[method(name = "knowledge_harvester_model")]
    async fn knowledge_harvester_model(&self) -> RpcResult<Option<ModelInfo>>;
    /// Persist `agent.knowledge_harvester_model`; `None` clears it (harvests use the
    /// session's model). A model that does not take the stored effort clears it.
    #[method(name = "set_knowledge_harvester_model")]
    async fn set_knowledge_harvester_model(
        &self,
        model: Option<String>,
    ) -> RpcResult<Option<ModelInfo>>;
    /// The live knowledge harvester effort (`agent.knowledge_harvester_effort`), sent
    /// when `agent.knowledge_harvester_model` answers.
    #[method(name = "knowledge_harvester_effort")]
    async fn knowledge_harvester_effort(&self) -> RpcResult<Option<String>>;
    /// Persist `agent.knowledge_harvester_effort`; refused when the knowledge harvester
    /// model does not take it; `None` clears it. Returns the stored value.
    #[method(name = "set_knowledge_harvester_effort")]
    async fn set_knowledge_harvester_effort(
        &self,
        effort: Option<String>,
    ) -> RpcResult<Option<String>>;
    /// `session`'s own knowledge harvester model and effort (`model: None` = the default).
    #[method(name = "session_knowledge_harvester", with_extensions)]
    async fn session_knowledge_harvester(
        &self,
        session: SessionId,
    ) -> RpcResult<agent::SessionKnowledgeHarvester>;
    /// Set `session`'s own knowledge harvester model and effort; `model: None` resets to
    /// the default (`agent.knowledge_harvester_model`, else the session's model).
    /// Persisted; the next harvest uses it. `KnowledgeHarvesterChanged` follows on the stream.
    #[method(name = "set_session_knowledge_harvester", with_extensions)]
    async fn set_session_knowledge_harvester(
        &self,
        session: SessionId,
        model: Option<String>,
        effort: Option<String>,
    ) -> RpcResult<agent::SessionKnowledgeHarvester>;
    /// The live subagent default model (`agent.subagents.model`), if set.
    #[method(name = "subagent_model")]
    async fn subagent_model(&self) -> RpcResult<Option<ModelInfo>>;
    /// Persist `agent.subagents.model`; `None` clears it (children use `agent.model`). Native
    /// children spawned without `model` start on it and the system prompt names it (148 R2).
    #[method(name = "set_subagent_model")]
    async fn set_subagent_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>>;
    /// The live subagent default effort (`agent.subagents.effort`), if set (194 row 3).
    #[method(name = "subagent_effort")]
    async fn subagent_effort(&self) -> RpcResult<Option<String>>;
    /// Persist `agent.subagents.effort`; `None` clears it (children inherit `agent.effort`).
    /// Refused when the effective subagent model does not take it; native children spawned
    /// without `effort` start on it, live. Returns the stored value.
    #[method(name = "set_subagent_effort")]
    async fn set_subagent_effort(&self, effort: Option<String>) -> RpcResult<Option<String>>;
    /// Every catalog model whose provider is configured. 183 W-12: `engine`
    /// (mesh id) lists that engine's catalog; `None` = this engine.
    #[method(name = "list_models", with_extensions)]
    async fn list_models(&self, engine: Option<String>) -> RpcResult<Vec<ModelInfo>>;
    /// AWS SDK-discovered profiles on this harness, plus its inference selection.
    #[cfg(not(target_os = "ios"))]
    #[method(name = "list_aws_profiles")]
    async fn list_aws_profiles(&self) -> RpcResult<AwsProfiles>;
    /// Select the harness-wide Bedrock inference profile; `None` restores the AWS default chain.
    #[cfg(not(target_os = "ios"))]
    #[method(name = "set_aws_profile")]
    async fn set_aws_profile(&self, profile: Option<String>) -> RpcResult<AwsProfiles>;
    /// With `session`: switch that session to `model` — that session only, whatever `manual`
    /// says (148 R1). With no session and `manual` (default `true`): set the default for new
    /// sessions (`agent.model`); `DefaultModelChanged` follows on the stream. With no session
    /// and `manual: false`: resolve `model` and report it, nothing else.
    #[method(name = "set_model", with_extensions)]
    async fn set_model(
        &self,
        session: Option<SessionId>,
        model: String,
        manual: Option<bool>,
    ) -> RpcResult<ModelInfo>;
    /// Star (`favorite: true`) or unstar `model` for every device on this engine (127 §2).
    /// `model` resolves like `set_model` (unknown ids fail the same way). Returns the new
    /// list in starring order; `FavoriteModelsChanged` follows on the stream when it changed.
    #[method(name = "set_model_favorite")]
    async fn set_model_favorite(&self, model: String, favorite: bool) -> RpcResult<Vec<String>>;
    /// Set (or clear with `None`) the reasoning effort. Values come from the model's catalog
    /// entry (`ModelInfo.efforts`, or an integer token budget within `budget_min..budget_max`).
    /// With `session`: that session from its next turn, that session only, whatever `manual`
    /// says (148 R1); `EffortChanged` follows on the stream. With no session and `manual`
    /// (default `true`): the default for new sessions (`agent.effort`); `DefaultEffortChanged`
    /// follows.
    #[method(name = "set_effort", with_extensions)]
    async fn set_effort(
        &self,
        session: Option<SessionId>,
        effort: Option<String>,
        manual: Option<bool>,
    ) -> RpcResult<()>;
    /// 125 §6.3: turn the advisor of `session` on with `model` (`provider/model`; creates the
    /// hidden advisor child or re-picks its model) or off with `None`. The pick is remembered as
    /// `advisor.model` / `advisor.effort`; `AdvisorChanged` follows on the stream.
    #[method(name = "set_advisor", with_extensions)]
    async fn set_advisor(
        &self,
        session: SessionId,
        model: Option<String>,
        effort: Option<String>,
    ) -> RpcResult<AdvisorStatus>;
    /// 194 R1: `/advisor on` — turn the advisor of `session` on with the live default
    /// (`advisor.model` / `advisor.effort`, read by the engine at the call, so a client's
    /// cached `Info.advisor` cannot be stale). Errors when no default model is set;
    /// `AdvisorChanged` follows on the stream.
    #[method(name = "advisor_on", with_extensions)]
    async fn advisor_on(&self, session: SessionId) -> RpcResult<AdvisorStatus>;
    /// 125 §6.3: the advisor status of `session` (`state: off` when it has none).
    #[method(name = "advisor_status", with_extensions)]
    async fn advisor_status(&self, session: SessionId) -> RpcResult<AdvisorStatus>;
    /// Persist `advisor.effort` (`None` clears); the remembered pick's effort (125 §6.5).
    #[method(name = "set_advisor_default_effort")]
    async fn set_advisor_default_effort(
        &self,
        effort: Option<String>,
    ) -> RpcResult<AdvisorDefaults>;
    /// Persist `advisor.model` (194 row 6), the default `/advisor on` uses; `None` clears it
    /// and `advisor.effort`, and a model that does not take the stored effort drops it.
    #[method(name = "set_advisor_default_model")]
    async fn set_advisor_default_model(&self, model: Option<String>) -> RpcResult<AdvisorDefaults>;
    /// Persist `advisor.max_notes_per_update` (1–32).
    #[method(name = "set_advisor_notes_per_update")]
    async fn set_advisor_notes_per_update(&self, n: u8) -> RpcResult<AdvisorDefaults>;
    /// Persist `advisor.immune_turns` (0–10; 0 disables the window).
    #[method(name = "set_advisor_immune_turns")]
    async fn set_advisor_immune_turns(&self, n: u8) -> RpcResult<AdvisorDefaults>;
    /// Persist `advisor.sync_backlog` (`off` | `1` | `3` | `5`).
    #[method(name = "set_advisor_sync_backlog")]
    async fn set_advisor_sync_backlog(&self, v: SyncBacklog) -> RpcResult<AdvisorDefaults>;
    /// Persist `advisor.max_consults` (0–32; 0 removes the `consult` tool) (125 R1).
    #[method(name = "set_advisor_max_consults")]
    async fn set_advisor_max_consults(&self, n: u8) -> RpcResult<AdvisorDefaults>;
    /// Ingest a lifecycle hook event from an external ACP harness (`t hook`),
    /// recording session activity for stall/nudge detection and publishing
    /// `AgentEvent::HarnessHook` on the wire hub.
    #[cfg(not(target_os = "ios"))]
    #[method(name = "harness_hook", with_extensions)]
    async fn harness_hook(
        &self,
        session: SessionId,
        harness: String,
        event: String,
        payload: serde_json::Value,
    ) -> RpcResult<()>;
    /// An ACP child's harness config options (75 §8): model, effort/thinking,
    /// mode … as the harness lists them, with current values. Errors when the
    /// session is not an external harness or its process is gone.
    #[cfg(not(target_os = "ios"))]
    #[method(name = "harness_options", with_extensions)]
    async fn harness_options(&self, session: SessionId) -> RpcResult<Vec<acp::ConfigOption>>;
    /// Set one harness config option on an ACP child (75 §8): `config_id` is
    /// the option's id or the alias `model` / `effort`; `value` one of its
    /// `options[].value`. Mid-turn the change is queued for the turn's end
    /// (`pending: true`). A missing option or an unlisted value is refused
    /// with the list. The model change follows as `HarnessModelChanged`.
    #[cfg(not(target_os = "ios"))]
    #[method(name = "set_harness_option", with_extensions)]
    async fn set_harness_option(
        &self,
        session: SessionId,
        config_id: String,
        value: String,
    ) -> RpcResult<acp::SetOptionResult>;
    /// Resume a stopped ACP child in its prior harness context (75 §10, 146
    /// D8): a new harness process, `session/load` on the stored ACP session
    /// id; a still-live process for the session is killed first. A child that
    /// was mid-prompt when it died is prompted to continue (`prompted`), an
    /// idle or cancelled one is only reconnected (`idle`). Errors when the
    /// session is native, belongs to a remote node, or has no stored harness
    /// session id.
    #[cfg(not(target_os = "ios"))]
    #[method(name = "resume_child", with_extensions)]
    async fn resume_child(&self, session: SessionId) -> RpcResult<ChildResumed>;
    /// Configured external harnesses (`acp/agents.yaml`); `probe` runs `initialize` on each.
    #[cfg(not(target_os = "ios"))]
    #[method(name = "list_acp")]
    async fn list_acp(&self, probe: bool) -> RpcResult<Vec<acp::EntryInfo>>;
    /// Install a registry agent as a harness entry (`binary` distributions are downloaded).
    #[cfg(not(target_os = "ios"))]
    #[method(name = "add_acp")]
    async fn add_acp(&self, id: String) -> RpcResult<acp::EntryInfo>;
    /// Remove a harness entry and its downloaded binary, if any.
    #[cfg(not(target_os = "ios"))]
    #[method(name = "remove_acp")]
    async fn remove_acp(&self, name: String) -> RpcResult<()>;
    /// Authenticate a configured ACP harness (`authenticate` for agent-type methods,
    /// or returns the terminal login command), then re-probes and returns the fresh status.
    #[cfg(not(target_os = "ios"))]
    #[method(name = "acp_login")]
    async fn acp_login(&self, name: String, method: Option<String>) -> RpcResult<String>;
    /// The ACP agent registry (cached for a day; offline returns the cache).
    #[cfg(not(target_os = "ios"))]
    #[method(name = "list_acp_registry")]
    async fn list_acp_registry(&self) -> RpcResult<Vec<acp::registry::RegistryAgent>>;
    /// Providers a user can log in to (design doc 05), with their status; account
    /// instances (`anthropic-work`) follow their kinds.
    #[method(name = "list_logins")]
    async fn list_logins(&self) -> RpcResult<Vec<LoginInfo>>;
    /// Start a provider login (a kind or an account instance's name); returns the URL to
    /// open. Ends with a `LoginFinished` event. A sign-in of the same provider still
    /// waiting is cancelled first, so starting again always rebinds its callback port.
    #[method(name = "login")]
    async fn login(&self, provider: String) -> RpcResult<String>;
    /// End the provider's waiting sign-in, if any, and free its callback port at once.
    /// No `LoginFinished` follows.
    #[method(name = "cancel_login")]
    async fn cancel_login(&self, provider: String) -> RpcResult<()>;
    /// Forget a provider login (a kind or an account instance's name).
    #[method(name = "logout")]
    async fn logout(&self, provider: String) -> RpcResult<()>;
    /// The Connections providers: built-ins (key providers, then login kinds `anthropic`,
    /// `openai`, `xai`, `cursor`, each followed by its account instances) first, then
    /// custom providers (`/provider`).
    #[method(name = "list_providers")]
    async fn list_providers(&self) -> RpcResult<Vec<ProviderInfo>>;
    /// Persist a custom provider (url + optional key + optional local runtime preset);
    /// fetches `/models` with the context windows the server reports (177).
    /// A missing key is allowed for a local provider: its model calls carry the
    /// placeholder `Bearer local`, its listing no `Authorization` header.
    #[method(name = "add_provider")]
    async fn add_provider(
        &self,
        name: String,
        base_url: String,
        key: Option<String>,
        runtime: Option<agent::LocalRuntime>,
    ) -> RpcResult<ProviderInfo>;
    /// Forget a custom provider, or an account instance (its row, key, login and models).
    #[method(name = "remove_provider")]
    async fn remove_provider(&self, name: String) -> RpcResult<()>;
    /// Add account instance `<kind>-<suffix>` of a login kind (`anthropic`, `openai`, `xai`,
    /// `cursor`): `suffix` is `[a-z0-9_-]+`; an existing name is refused. `key` is stored as
    /// the vault secret of the instance's name; without one, `login` it. Its models are
    /// `<kind>-<suffix>/<model>`, the kind's.
    #[method(name = "add_account")]
    async fn add_account(
        &self,
        kind: String,
        suffix: String,
        key: Option<String>,
    ) -> RpcResult<ProviderInfo>;
    /// List a provider's models again (custom: `GET {base}models`; a built-in with a key:
    /// its list; a login-only built-in: back to the bundled list) and reload the catalog (162).
    #[method(name = "refresh_provider_models")]
    async fn refresh_provider_models(&self, name: String) -> RpcResult<RefreshedModels>;
    /// Drop what listings added to provider `name`'s models (`None`: every provider's) so
    /// the bundled catalog's list is back; one row per provider reset.
    #[method(name = "reset_provider_models")]
    async fn reset_provider_models(&self, name: Option<String>) -> RpcResult<Vec<RefreshedModels>>;
    /// Refresh every refreshable provider (10 s per listing at most); a failed one is
    /// left out of the reply.
    #[method(name = "refresh_all_models")]
    async fn refresh_all_models(&self) -> RpcResult<Vec<RefreshedModels>>;
    /// 256: read-only status of the live `models.dev` catalog cache (source, last fetched time,
    /// last error, counts, auto-refresh schedule, and last diff). Never hits the network.
    #[method(name = "model_catalog_status")]
    async fn model_catalog_status(&self) -> RpcResult<agent::ModelCatalogStatus>;
    /// 256: fetch `https://models.dev/api.json` now (conditional GET), persist `<data_dir>/models.dev.json`,
    /// reload the catalog and cost price table live, and return per-provider additions and removals.
    #[method(name = "refresh_model_catalog")]
    async fn refresh_model_catalog(&self) -> RpcResult<agent::ModelCatalogRefreshResult>;
    /// Copy this engine's custom providers (`providers.yaml` rows; `names`: only those) to mesh
    /// engine `to`, whose `apply_providers` upserts them by name. Keys stay here unless
    /// `include_keys` (the vault replicates; the target uses its own copy). A row whose address
    /// is loopback points at this machine and comes back `skipped`. The owner's press only; a
    /// target without `apply_providers` is an error naming the update it needs.
    /// `include_favorites` (default off) also sends this engine's favorite models, which replace
    /// the target's and come back as one more line.
    #[method(name = "sync_providers", with_extensions)]
    async fn sync_providers(
        &self,
        to: String,
        names: Option<Vec<String>>,
        include_keys: Option<bool>,
        include_favorites: Option<bool>,
    ) -> RpcResult<agent::ProviderSyncReport>;
    /// The target of `sync_providers`: upsert `rows` into `providers.yaml` by name (other rows
    /// stay), store a sent key in the vault (a keyless row never deletes one), and make them
    /// live without a restart. One result per row; a failed model listing does not fail the row.
    /// `favorites`, when sent, replace `agent.favorite_models` (announced as
    /// `FavoriteModelsChanged`), reported as the line `favorite models`.
    #[method(name = "apply_providers", with_extensions)]
    async fn apply_providers(
        &self,
        rows: Vec<agent::ProviderRow>,
        favorites: Option<Vec<String>>,
    ) -> RpcResult<Vec<agent::ProviderSyncResult>>;
    /// 177 E8: what answers on the default local runtime ports of 127.0.0.1
    /// (11434, 1234, 8000, 8080); 1.5 s at most. Never adds anything.
    #[method(name = "local_servers_probe")]
    async fn local_servers_probe(&self) -> RpcResult<Vec<agent::LocalServer>>;
    /// 177: a provider's models with their stored limits (0 = unknown).
    #[method(name = "provider_models")]
    async fn provider_models(&self, provider: String) -> RpcResult<Vec<agent::ProviderModel>>;
    /// 177 E6: set a model's limits (source `user`; `None` clears back to unknown)
    /// and reload the catalog; running chats pick them up at their next turn.
    /// (`context` is renamed in Rust only: jsonrpsee's server glue owns that identifier.)
    #[method(name = "set_model_limits")]
    async fn set_model_limits(
        &self,
        provider: String,
        model: String,
        #[argument(rename = "context")] window: Option<u32>,
        output: Option<u32>,
    ) -> RpcResult<agent::ProviderModel>;
    /// 177 E9: one real summary (compactor) call for `model` on a fixed sample;
    /// writes no memory. Failures come back in the reply, with a hint.
    #[method(name = "test_summary_call")]
    async fn test_summary_call(&self, model: String) -> RpcResult<agent::SummaryTest>;
    /// 137 §11.1 `agent.endless` as in force (Settings › Memory).
    #[method(name = "endless_settings_get")]
    async fn endless_settings_get(&self) -> RpcResult<EndlessConfig>;
    /// Persist the whole `agent.endless` block to config.yaml and apply it
    /// live (defaults for new chats/desks/meetings, view budget, slack,
    /// settle). A changed compactor model applies to every attached session
    /// at once (137F). A failed write changes nothing.
    #[method(name = "endless_settings_set")]
    async fn endless_settings_set(&self, config: EndlessConfig) -> RpcResult<EndlessConfig>;
    /// Resolved per-kind context mode defaults (`agent.memory_default.*`,
    /// falling back to legacy `agent.endless.default_*` booleans).
    #[method(name = "memory_defaults_get")]
    async fn memory_defaults_get(&self) -> RpcResult<MemoryDefaults>;
    /// Persist `agent.memory_default.{chat,desk,meeting}` (and `subagent` when
    /// provided; omitting `subagent` preserves its stored value), mirror the
    /// legacy `agent.endless.default_*` booleans to config.yaml, and apply live.
    #[method(name = "memory_defaults_set")]
    async fn memory_defaults_set(&self, defaults: MemoryDefaults) -> RpcResult<MemoryDefaults>;
    /// Live Epochs compaction settings (`agent.compact_at` and `agent.compaction.*`).
    #[method(name = "epochs_settings_get")]
    async fn epochs_settings_get(&self) -> RpcResult<EpochsSettings>;
    /// Validate and persist `agent.compact_at` and `agent.compaction.*` to
    /// config.yaml and apply live.
    #[method(name = "epochs_settings_set")]
    async fn epochs_settings_set(&self, settings: EpochsSettings) -> RpcResult<EpochsSettings>;
    /// 235 §8 `agent.log` as in force (Settings › Context).
    #[method(name = "log_settings_get")]
    async fn log_settings_get(&self) -> RpcResult<LogConfig>;
    /// 235 §8: validate and persist the whole `agent.log` block to config.yaml
    /// and apply it live. A failed write changes nothing.
    #[method(name = "log_settings_set")]
    async fn log_settings_set(&self, config: LogConfig) -> RpcResult<LogConfig>;
    /// 235 §9: current state, progress, row/session counts, size and last optimize time of `log.sqlite`.
    #[method(name = "log_index_status")]
    async fn log_index_status(&self) -> RpcResult<LogIndexStatus>;
    /// 235 §5.4 / §9: atomically rebuild `log.sqlite` from `sessions.sqlite`, keeping markers and session state.
    #[method(name = "log_index_rebuild")]
    async fn log_index_rebuild(&self) -> RpcResult<LogIndexStatus>;
    /// 235 §5.5 / §9: delete `log.sqlite` (loses markers; state becomes `off` until next open/rebuild).
    #[method(name = "log_index_delete")]
    async fn log_index_delete(&self) -> RpcResult<LogIndexStatus>;
}

#[async_trait]
impl AgentSettingsApiServer for Server {
    async fn compact_style(&self) -> RpcResult<CompactStyle> {
        ask::<Agents, _>(agent::AGENT_ACTOR, GetCompactStyle).await
    }

    async fn set_compact_style(&self, style: CompactStyle) -> RpcResult<()> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetCompactStyle { style }).await
    }

    async fn set_subagent_timeout(&self, seconds: u64) -> RpcResult<()> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetSubagentTimeout { seconds }).await
    }

    async fn subagents_exceed_parent(&self) -> RpcResult<bool> {
        Ok(ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::GetSubagentExceed { session: None },
        )
        .await?
        .harness)
    }

    async fn set_subagents_exceed_parent(&self, ext: &Extensions, on: bool) -> RpcResult<bool> {
        if !secrets::rpc::human_press(ext) || ext.get::<forward::Forwarded>().is_some() {
            return Err(jsonrpsee::types::ErrorObjectOwned::owned(
                rpc_core::UNAUTHORIZED,
                "letting subagents exceed their parent's tools is the owner's own setting (Settings › Agent › Profiles)",
                None::<()>,
            ));
        }
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetSubagentsExceedParent { on }).await
    }

    async fn set_auto_archive(&self, enabled: bool, after_secs: u64) -> RpcResult<()> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::SetAutoArchive {
                enabled,
                after_secs,
            },
        )
        .await
    }

    async fn set_max_tool_rounds(&self, rounds: u32) -> RpcResult<()> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetMaxToolRounds { rounds }).await
    }

    async fn set_stream_idle(&self, seconds: u64) -> RpcResult<()> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetStreamIdle { seconds }).await
    }

    async fn set_max_salvages(&self, count: u32) -> RpcResult<()> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetMaxSalvages { count }).await
    }

    async fn peer_chain_limit(&self) -> RpcResult<u32> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetPeerChainLimit).await
    }

    async fn set_peer_chain_limit(&self, limit: u32) -> RpcResult<u32> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetPeerChainLimit { limit }).await
    }

    async fn set_status_every(&self, count: u32) -> RpcResult<()> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetStatusEvery { count }).await
    }

    async fn set_hint_limit(&self, count: u32) -> RpcResult<()> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetHintLimit { count }).await
    }

    async fn title_model(&self) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, GetTitleModel).await
    }

    async fn set_title_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetTitleModel { model }).await
    }

    async fn title_effort(&self) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetTitleEffort).await
    }

    async fn set_title_effort(&self, effort: Option<String>) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetTitleEffort { effort }).await
    }

    async fn polish_model(&self) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, GetPolishModel).await
    }

    async fn set_polish_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetPolishModel { model }).await
    }

    async fn polish_effort(&self) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetPolishEffort).await
    }

    async fn set_polish_effort(&self, effort: Option<String>) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetPolishEffort { effort }).await
    }

    async fn vision_model(&self) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, GetVisionModel).await
    }

    async fn set_vision_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetVisionModel { model }).await
    }

    async fn vision_effort(&self) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetVisionEffort).await
    }

    async fn set_vision_effort(&self, effort: Option<String>) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetVisionEffort { effort }).await
    }

    async fn escalate_model(&self) -> RpcResult<EscalateModel> {
        ask::<Agents, _>(agent::AGENT_ACTOR, GetEscalateModel).await
    }

    async fn set_escalate_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetEscalateModel { model }).await
    }

    async fn escalate_effort(&self) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetEscalateEffort).await
    }

    async fn set_escalate_effort(&self, effort: Option<String>) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetEscalateEffort { effort }).await
    }

    async fn approval_model(&self) -> RpcResult<agent::ApprovalModel> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetApprovalModel).await
    }

    async fn set_approval_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetApprovalModel { model }).await
    }

    async fn approval_effort(&self) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetApprovalEffort).await
    }

    async fn set_approval_effort(&self, effort: Option<String>) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetApprovalEffort { effort }).await
    }

    async fn knowledge_harvester_model(&self) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetKnowledgeHarvesterModel).await
    }

    async fn set_knowledge_harvester_model(
        &self,
        model: Option<String>,
    ) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::SetKnowledgeHarvesterModel { model },
        )
        .await
    }

    async fn knowledge_harvester_effort(&self) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetKnowledgeHarvesterEffort).await
    }

    async fn set_knowledge_harvester_effort(
        &self,
        effort: Option<String>,
    ) -> RpcResult<Option<String>> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::SetKnowledgeHarvesterEffort { effort },
        )
        .await
    }

    async fn session_knowledge_harvester(
        &self,
        ext: &Extensions,
        session: SessionId,
    ) -> RpcResult<agent::SessionKnowledgeHarvester> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) =
            forward::route(ext, session, "session_knowledge_harvester", (session,)).await?
        {
            return Ok(r);
        }
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::SessionKnowledgeHarvesterOf { session },
        )
        .await
    }

    async fn set_session_knowledge_harvester(
        &self,
        ext: &Extensions,
        session: SessionId,
        model: Option<String>,
        effort: Option<String>,
    ) -> RpcResult<agent::SessionKnowledgeHarvester> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) = forward::route(
            ext,
            session,
            "set_session_knowledge_harvester",
            (session, model.clone(), effort.clone()),
        )
        .await?
        {
            return Ok(r);
        }
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::SetSessionKnowledgeHarvester {
                session,
                model,
                effort,
            },
        )
        .await
    }

    async fn subagent_model(&self) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, GetSubagentModel).await
    }

    async fn set_subagent_model(&self, model: Option<String>) -> RpcResult<Option<ModelInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetSubagentModel { model }).await
    }

    async fn subagent_effort(&self) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetSubagentEffort).await
    }

    async fn set_subagent_effort(&self, effort: Option<String>) -> RpcResult<Option<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetSubagentEffort { effort }).await
    }

    async fn list_models(
        &self,
        ext: &Extensions,
        engine: Option<String>,
    ) -> RpcResult<Vec<ModelInfo>> {
        // 183 W-12: another engine's catalog (New chat on a machine, the ⋯ model list).
        if let Some(r) =
            forward::to_engine(ext, engine.as_deref(), "list_models", Vec::<()>::new()).await?
        {
            return Ok(r);
        }
        ask::<Agents, _>(agent::AGENT_ACTOR, ListModels).await
    }

    #[cfg(not(target_os = "ios"))]
    async fn list_aws_profiles(&self) -> RpcResult<AwsProfiles> {
        ask::<Agents, _>(agent::AGENT_ACTOR, ListAwsProfiles).await
    }

    #[cfg(not(target_os = "ios"))]
    async fn set_aws_profile(&self, profile: Option<String>) -> RpcResult<AwsProfiles> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetAwsProfile { profile }).await
    }

    async fn set_model(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
        model: String,
        manual: Option<bool>,
    ) -> RpcResult<ModelInfo> {
        self.authorize_opt_fwd(ext, session).await?;
        let manual = manual.unwrap_or(true);
        if let Some(s) = session
            && let Some(r) = forward::route(ext, s, "set_model", (session, &model, manual)).await?
        {
            return Ok(r);
        }
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            SetModel {
                session,
                model,
                manual,
            },
        )
        .await
    }

    async fn set_model_favorite(&self, model: String, favorite: bool) -> RpcResult<Vec<String>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, SetModelFavorite { model, favorite }).await
    }

    async fn set_effort(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
        effort: Option<String>,
        manual: Option<bool>,
    ) -> RpcResult<()> {
        self.authorize_opt_fwd(ext, session).await?;
        let manual = manual.unwrap_or(true);
        if let Some(s) = session
            && let Some(r) =
                forward::route(ext, s, "set_effort", (session, &effort, manual)).await?
        {
            return Ok(r);
        }
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            SetEffort {
                session,
                effort,
                manual,
            },
        )
        .await
    }

    async fn set_advisor(
        &self,
        ext: &Extensions,
        session: SessionId,
        model: Option<String>,
        effort: Option<String>,
    ) -> RpcResult<AdvisorStatus> {
        self.authorize(ext, session).await?;
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            SetAdvisor {
                session,
                model,
                effort,
            },
        )
        .await
    }

    async fn advisor_on(&self, ext: &Extensions, session: SessionId) -> RpcResult<AdvisorStatus> {
        self.authorize(ext, session).await?;
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::AdvisorOnDefault { session }).await
    }

    async fn advisor_status(
        &self,
        ext: &Extensions,
        session: SessionId,
    ) -> RpcResult<AdvisorStatus> {
        self.authorize(ext, session).await?;
        ask::<Agents, _>(agent::AGENT_ACTOR, AdvisorStatusOf { session }).await
    }

    async fn set_advisor_default_effort(
        &self,
        effort: Option<String>,
    ) -> RpcResult<AdvisorDefaults> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            SetAdvisorDefaults {
                effort: Some(effort),
                ..SetAdvisorDefaults::default()
            },
        )
        .await
    }

    async fn set_advisor_default_model(&self, model: Option<String>) -> RpcResult<AdvisorDefaults> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            SetAdvisorDefaults {
                model: Some(model),
                ..SetAdvisorDefaults::default()
            },
        )
        .await
    }

    async fn set_advisor_notes_per_update(&self, n: u8) -> RpcResult<AdvisorDefaults> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            SetAdvisorDefaults {
                max_notes_per_update: Some(n),
                ..SetAdvisorDefaults::default()
            },
        )
        .await
    }

    async fn set_advisor_immune_turns(&self, n: u8) -> RpcResult<AdvisorDefaults> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            SetAdvisorDefaults {
                immune_turns: Some(n),
                ..SetAdvisorDefaults::default()
            },
        )
        .await
    }

    async fn set_advisor_sync_backlog(&self, v: SyncBacklog) -> RpcResult<AdvisorDefaults> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            SetAdvisorDefaults {
                sync_backlog: Some(v),
                ..SetAdvisorDefaults::default()
            },
        )
        .await
    }

    async fn set_advisor_max_consults(&self, n: u8) -> RpcResult<AdvisorDefaults> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            SetAdvisorDefaults {
                max_consults: Some(n),
                ..SetAdvisorDefaults::default()
            },
        )
        .await
    }

    #[cfg(not(target_os = "ios"))]
    async fn harness_hook(
        &self,
        ext: &Extensions,
        session: SessionId,
        harness: String,
        event: String,
        payload: serde_json::Value,
    ) -> RpcResult<()> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) = forward::route(
            ext,
            session,
            "harness_hook",
            (session, &harness, &event, &payload),
        )
        .await?
        {
            return Ok(r);
        }
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            HarnessHook {
                session,
                harness,
                event,
                payload,
            },
        )
        .await
    }

    #[cfg(not(target_os = "ios"))]
    async fn harness_options(
        &self,
        ext: &Extensions,
        session: SessionId,
    ) -> RpcResult<Vec<acp::ConfigOption>> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) = forward::route(ext, session, "harness_options", (session,)).await? {
            return Ok(r);
        }
        ask::<Agents, _>(agent::AGENT_ACTOR, HarnessOptions { session }).await
    }

    #[cfg(not(target_os = "ios"))]
    async fn set_harness_option(
        &self,
        ext: &Extensions,
        session: SessionId,
        config_id: String,
        value: String,
    ) -> RpcResult<acp::SetOptionResult> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) = forward::route(
            ext,
            session,
            "set_harness_option",
            (session, &config_id, &value),
        )
        .await?
        {
            return Ok(r);
        }
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            SetHarnessOption {
                session,
                config_id,
                value,
            },
        )
        .await
    }

    #[cfg(not(target_os = "ios"))]
    async fn resume_child(&self, ext: &Extensions, session: SessionId) -> RpcResult<ChildResumed> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) = forward::route(ext, session, "resume_child", (session,)).await? {
            return Ok(r);
        }
        ask::<Agents, _>(agent::AGENT_ACTOR, ResumeChild { session }).await
    }

    #[cfg(not(target_os = "ios"))]
    async fn list_acp(&self, probe: bool) -> RpcResult<Vec<acp::EntryInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, ListAcp { probe }).await
    }

    #[cfg(not(target_os = "ios"))]
    async fn add_acp(&self, id: String) -> RpcResult<acp::EntryInfo> {
        ask::<Agents, _>(agent::AGENT_ACTOR, AddAcp { id }).await
    }

    #[cfg(not(target_os = "ios"))]
    async fn remove_acp(&self, name: String) -> RpcResult<()> {
        ask::<Agents, _>(agent::AGENT_ACTOR, RemoveAcp { name }).await
    }

    #[cfg(not(target_os = "ios"))]
    async fn acp_login(&self, name: String, method: Option<String>) -> RpcResult<String> {
        ask::<Agents, _>(agent::AGENT_ACTOR, AcpLogin { name, method }).await
    }

    #[cfg(not(target_os = "ios"))]
    async fn list_acp_registry(&self) -> RpcResult<Vec<acp::registry::RegistryAgent>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, ListRegistry).await
    }

    async fn list_logins(&self) -> RpcResult<Vec<LoginInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, ListLogins).await
    }

    /// Never through the `Agents` mailbox: a sign-in must not wait behind a slow
    /// `ListModels`, a long store read or a full read pool.
    async fn login(&self, provider: String) -> RpcResult<String> {
        tracing::info!("rpc login {provider}: start");
        let Some(sign_ins) = agent::supervisor::SignIns::engine() else {
            return ask::<Agents, _>(agent::AGENT_ACTOR, Login { provider }).await;
        };
        sign_ins.start(provider).await.map_err(|e| {
            jsonrpsee::types::ErrorObjectOwned::owned(rpc_core::ASK_FAILED, e, None::<()>)
        })
    }

    async fn cancel_login(&self, provider: String) -> RpcResult<()> {
        tracing::info!("rpc cancel_login {provider}");
        match agent::supervisor::SignIns::engine() {
            Some(sign_ins) => {
                sign_ins.cancel(&provider).await;
                Ok(())
            }
            None => ask::<Agents, _>(agent::AGENT_ACTOR, CancelLogin { provider }).await,
        }
    }

    async fn logout(&self, provider: String) -> RpcResult<()> {
        ask::<Agents, _>(agent::AGENT_ACTOR, Logout { provider }).await
    }

    async fn list_providers(&self) -> RpcResult<Vec<ProviderInfo>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, ListProviders).await
    }

    async fn add_provider(
        &self,
        name: String,
        base_url: String,
        key: Option<String>,
        runtime: Option<agent::LocalRuntime>,
    ) -> RpcResult<ProviderInfo> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            AddProvider {
                name,
                base_url,
                key,
                runtime,
            },
        )
        .await
    }

    async fn remove_provider(&self, name: String) -> RpcResult<()> {
        ask::<Agents, _>(agent::AGENT_ACTOR, RemoveProvider { name }).await
    }

    async fn add_account(
        &self,
        kind: String,
        suffix: String,
        key: Option<String>,
    ) -> RpcResult<ProviderInfo> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::AddAccount { kind, suffix, key }).await
    }

    async fn refresh_provider_models(&self, name: String) -> RpcResult<RefreshedModels> {
        ask::<Agents, _>(agent::AGENT_ACTOR, RefreshProviderModels { name }).await
    }

    async fn reset_provider_models(&self, name: Option<String>) -> RpcResult<Vec<RefreshedModels>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::ResetProviderModels { name }).await
    }

    async fn refresh_all_models(&self) -> RpcResult<Vec<RefreshedModels>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::RefreshAllModels).await
    }

    async fn model_catalog_status(&self) -> RpcResult<agent::ModelCatalogStatus> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetModelCatalogStatus).await
    }

    async fn refresh_model_catalog(&self) -> RpcResult<agent::ModelCatalogRefreshResult> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::RefreshModelCatalog).await
    }

    async fn sync_providers(
        &self,
        ext: &Extensions,
        to: String,
        names: Option<Vec<String>>,
        include_keys: Option<bool>,
        include_favorites: Option<bool>,
    ) -> RpcResult<agent::ProviderSyncReport> {
        if !secrets::rpc::human_press(ext) {
            return Err(jsonrpsee::types::ErrorObjectOwned::owned(
                rpc_core::UNAUTHORIZED,
                "copying providers to another engine needs the owner's press",
                None::<()>,
            ));
        }
        let here = ask::<Agents, _>(agent::AGENT_ACTOR, agent::DurableStore).await?;
        if to.is_empty() || to == here.engine() {
            return Err(rpc_core::failed("pick another engine to copy to"));
        }
        let exported = ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::ExportProviders {
                names,
                include_keys: include_keys.unwrap_or(false),
                include_favorites: include_favorites.unwrap_or(false),
            },
        )
        .await?;
        let mut results = exported.skipped;
        if !exported.rows.is_empty() || exported.favorites.is_some() {
            let peer = replica::PeerId(to.clone());
            // The target lists each provider's models (up to 10 s, concurrently) before it answers.
            let wait = forward::TIMEOUT + std::time::Duration::from_secs(15);
            let params = (&exported.rows, &exported.favorites);
            let applied: Option<Vec<agent::ProviderSyncResult>> =
                forward::to_peer_within(ext, &peer, "apply_providers", params, wait)
                    .await
                    .map_err(|e| {
                        if e.code() == jsonrpsee::types::error::METHOD_NOT_FOUND_CODE {
                            rpc_core::failed(format!(
                                "engine {} needs a theuth update to take copied providers",
                                to.get(..8).unwrap_or(&to)
                            ))
                        } else {
                            e
                        }
                    })?;
            let Some(applied) = applied else {
                return Err(forward::unreachable(to, "not connected").await);
            };
            results.extend(applied);
        }
        Ok(agent::ProviderSyncReport {
            target: to,
            results,
        })
    }

    async fn apply_providers(
        &self,
        ext: &Extensions,
        rows: Vec<agent::ProviderRow>,
        favorites: Option<Vec<String>>,
    ) -> RpcResult<Vec<agent::ProviderSyncResult>> {
        rpc_core::owner(ext)?;
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::ApplyProviders { rows, favorites },
        )
        .await
    }

    async fn local_servers_probe(&self) -> RpcResult<Vec<agent::LocalServer>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::ProbeLocalServers).await
    }

    async fn provider_models(&self, provider: String) -> RpcResult<Vec<agent::ProviderModel>> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::ProviderModels { provider }).await
    }

    async fn set_model_limits(
        &self,
        provider: String,
        model: String,
        window: Option<u32>,
        output: Option<u32>,
    ) -> RpcResult<agent::ProviderModel> {
        ask::<Agents, _>(
            agent::AGENT_ACTOR,
            agent::SetModelLimits {
                provider,
                model,
                context: window,
                output,
            },
        )
        .await
    }

    async fn test_summary_call(&self, model: String) -> RpcResult<agent::SummaryTest> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::TestSummaryCall { model }).await
    }

    async fn endless_settings_get(&self) -> RpcResult<EndlessConfig> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetEndlessSettings).await
    }

    async fn endless_settings_set(&self, config: EndlessConfig) -> RpcResult<EndlessConfig> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetEndlessSettings { config }).await
    }

    async fn memory_defaults_get(&self) -> RpcResult<MemoryDefaults> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetMemoryDefaults).await
    }

    async fn memory_defaults_set(&self, defaults: MemoryDefaults) -> RpcResult<MemoryDefaults> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetMemoryDefaults { defaults }).await
    }

    async fn epochs_settings_get(&self) -> RpcResult<EpochsSettings> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetEpochsSettings).await
    }

    async fn epochs_settings_set(&self, settings: EpochsSettings) -> RpcResult<EpochsSettings> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetEpochsSettings { settings }).await
    }

    async fn log_settings_get(&self) -> RpcResult<LogConfig> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetLogSettings).await
    }

    async fn log_settings_set(&self, config: LogConfig) -> RpcResult<LogConfig> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::SetLogSettings { config }).await
    }

    async fn log_index_status(&self) -> RpcResult<LogIndexStatus> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::GetLogIndexStatus).await
    }

    async fn log_index_rebuild(&self) -> RpcResult<LogIndexStatus> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::RebuildLogIndex).await
    }

    async fn log_index_delete(&self) -> RpcResult<LogIndexStatus> {
        ask::<Agents, _>(agent::AGENT_ACTOR, agent::DeleteLogIndex).await
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(AgentSettingsApiServer::into_rpc(server), rpc_descriptors())
        .expect("agent RPC descriptors")
}
