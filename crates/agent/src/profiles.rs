//! 245: Agent-side profiles engine — `load_group` loop-local tool, real-request
//! token measurement for `profiles_list`, and wire DTOs for profile RPCs.

use std::collections::BTreeMap;
use std::path::Path;

use genai::chat::ChatRequest;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::profiles::{GroupState, Profile, SessionLoadout, on_request_menu, resolve_profiles};
use tools::{ListedProfile, ProfileSource, Risk, ToolSource, ToolSpec};

use crate::loop_::{direct_specs, direct_tool, prompt_blocks};
use crate::{frame, prompt_sections, repl, skills, tokens};

/// Name of the loop-local tool that loads an `on_request` group into the current session.
pub const LOAD_GROUP_NAME: &str = "load_group";

/// Arguments of the loop-local `load_group` tool.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct LoadGroupArgs {
    /// Name of the on-request tool group to load (e.g. `"browser"` or `"sandbox"`).
    pub name: String,
}

/// [`ToolSpec`] for the loop-local `load_group` tool.
#[must_use]
pub fn load_group_spec() -> ToolSpec {
    ToolSpec {
        name: LOAD_GROUP_NAME.to_owned(),
        description: "Load an on-request tool group listed in `## On-request tool groups` into this \
                      session so its tools become callable and described for the rest of the session."
            .to_owned(),
        schema: serde_json::to_value(schemars::schema_for!(LoadGroupArgs)).unwrap_or_default(),
        risk: Risk::ReadOnly,
        direct: true,
        returns: "str".to_owned(),
    }
}

/// Logged event row for an on-request group load in a session (`session_loadout_events`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionLoadoutEvent {
    /// Monotonic event row id in SQLite.
    pub id: i64,
    /// Canonical builtin group id that was loaded.
    pub group_name: String,
    /// Event kind (e.g. `"load_group"`).
    pub event_kind: String,
    /// Unix timestamp in milliseconds when the load occurred.
    pub loaded_at_ms: i64,
    /// Optional detail string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Wire reply of `profiles_list`: one profile's resolved groups, prompt sections, skills,
/// and token size MEASURED from an actually assembled request (`ChatRequest`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ProfileSummary {
    /// Profile name (`<data_dir>/profiles/<name>.yaml`).
    pub name: String,
    /// Optional profile description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether this profile name is a shipped built-in profile.
    #[serde(default)]
    pub builtin: bool,
    /// Origin of this effective profile (`"builtin"` | `"user"` | `"offer"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ProfileSource>,
    /// Resolved state of every canonical builtin group (`included` | `on_request` | `off`).
    pub groups: BTreeMap<String, GroupState>,
    /// Extra single tools explicitly included by this profile.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Allowed MCP server ids (`mcp:<server>` or `*`).
    #[serde(default)]
    pub mcp: Vec<String>,
    /// Resolved skills included in the skills index for this profile.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Prompt section ids included in the assembled system prompt for this profile.
    #[serde(default)]
    pub prompt_sections: Vec<String>,
    /// Exact serialized bytes of the assembled `ChatRequest` (`system` + `tools[]`).
    pub measured_bytes: usize,
    /// Measured token count from that assembled `ChatRequest` via `tokens::estimate`.
    pub token_size: u64,
    /// Model id whose bytes-per-token ratio was used for `token_size`.
    pub token_model: String,
}

/// Wire reply of `profile_measure`: measured token size of an unsaved [`Profile`]
/// versus `Everything`, computed from actually assembled `ChatRequest`s.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ProfileMeasureResult {
    /// Measured token count of the profile from its assembled `ChatRequest`
    /// (identical to `profiles_list`'s `token_size`).
    pub token_size: u64,
    /// Measured token count of the unrestricted `Everything` loadout on the same catalog/config.
    pub everything_size: u64,
    /// Exact serialized bytes of the profile's assembled `ChatRequest`.
    pub measured_bytes: usize,
    /// Exact serialized bytes of the `Everything` assembled `ChatRequest`.
    pub everything_measured_bytes: usize,
    /// Model id whose bytes-per-token ratio was used for both measurements.
    pub token_model: String,
}

/// Output of [`measure_profile_vs_everything`], shared by `profile_measure` and `profile_draft`.
pub struct MeasuredProfile {
    /// Full resolved summary and measured token size for the target profile.
    pub summary: ProfileSummary,
    /// Measured token count of the unrestricted `Everything` loadout on the same catalog/config.
    pub everything_size: u64,
    /// Exact serialized bytes of the `Everything` assembled `ChatRequest`.
    pub everything_measured_bytes: usize,
}

impl MeasuredProfile {
    /// Convert to the compact wire reply for `profile_measure`.
    #[must_use]
    pub fn into_measure_result(self) -> ProfileMeasureResult {
        ProfileMeasureResult {
            token_size: self.summary.token_size,
            everything_size: self.everything_size,
            measured_bytes: self.summary.measured_bytes,
            everything_measured_bytes: self.everything_measured_bytes,
            token_model: self.summary.token_model,
        }
    }
}

/// Wire reply of `session_loadout`: the session's effective frozen loadout plus its logged
/// on-request group loads with timestamps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionLoadoutInfo {
    /// Session id.
    pub session: SessionId,
    /// Effective frozen loadout (including any `loaded_on_request` entries).
    pub loadout: SessionLoadout,
    /// Logged loadout events persisted in the session event store.
    #[serde(default)]
    pub events: Vec<SessionLoadoutEvent>,
}

/// Wire reply of `session_restart_with_profiles`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct RestartWithProfilesResult {
    /// Ended (archived) previous session id.
    pub old_session: SessionId,
    /// Newly started session id with the resolved frozen loadout.
    pub new_session: SessionId,
    /// Frozen loadout installed on `new_session`.
    pub loadout: SessionLoadout,
    /// What the parent's limits removed from the requested profiles (a restarted subagent
    /// gets its parent's tools or fewer unless the owner allows more); empty otherwise.
    #[serde(default)]
    pub dropped: Vec<String>,
}

/// Execute a `load_group(name)` tool call for `session`: updates the session's active loadout
/// in `registry`, persists the updated loadout and writes a logged event in `store` (never
/// modifying the profile YAML file on disk), and returns the newly loaded group's tool signatures.
pub async fn execute_load_group(
    registry: &kameo::actor::ActorRef<tools::ToolRegistry>,
    store: &crate::store::Store,
    session: SessionId,
    args: &serde_json::Value,
) -> tools::ToolOutput {
    let parsed: LoadGroupArgs = match serde_json::from_value(args.clone()) {
        Ok(a) => a,
        Err(e) => return tools::ToolOutput::err(format!("{LOAD_GROUP_NAME}: bad arguments: {e}")),
    };
    let loaded_at_ms = chrono::Utc::now().timestamp_millis();
    let res = match registry
        .ask(tools::LoadGroup {
            session,
            group: parsed.name,
            loaded_at_ms,
        })
        .await
    {
        Ok(r) => r,
        Err(kameo::error::SendError::HandlerError(msg)) => return tools::ToolOutput::err(msg),
        Err(e) => return tools::ToolOutput::err(format!("{LOAD_GROUP_NAME}: registry error: {e}")),
    };
    match res.outcome {
        tools::LoadGroupOutcome::AlreadyLoaded { group } => {
            tools::ToolOutput::ok(format!("group `{group}` is already loaded in this session"))
        }
        tools::LoadGroupOutcome::Loaded(ev) => {
            if let Err(e) = store.save_session_loadout(session, &res.loadout).await {
                tracing::warn!(%session, group = %ev.group, "save_session_loadout: {e:#}");
            }
            if let Err(e) = store
                .record_loadout_event(session, &ev.group, "load_group", ev.loaded_at_ms, None)
                .await
            {
                tracing::warn!(%session, group = %ev.group, "record_loadout_event: {e:#}");
            }
            tracing::info!(
                %session,
                group = %ev.group,
                loaded_at_ms = ev.loaded_at_ms,
                "profile on-request group loaded"
            );
            let specs = registry
                .ask(tools::ListTools(Some(session)))
                .await
                .unwrap_or_default();
            let loaded_specs: Vec<&ToolSpec> = specs
                .iter()
                .filter(|s| tools::category_of(&s.name) == ev.group)
                .collect();
            let mut out = format!(
                "Loaded tool group `{}` ({} tool(s)) into this session (not persisted to profile):",
                ev.group,
                loaded_specs.len()
            );
            for s in loaded_specs {
                out.push('\n');
                out.push_str(&repl::signature(s));
            }
            tools::ToolOutput::ok(out)
        }
    }
}

/// Output of assembling a real [`ChatRequest`] for a given [`SessionLoadout`].
pub struct AssembledProfileRequest {
    /// Assembled `ChatRequest` containing the exact system prompt and direct tool schemas.
    pub request: ChatRequest,
    /// Prompt section ids included in the assembled system prompt.
    pub prompt_sections: Vec<String>,
    /// Skill names included in the assembled skills index.
    pub skills: Vec<String>,
    /// Exact text + tool schema bytes (`tokens::request_size(&request).0`).
    pub measured_bytes: usize,
    /// Exact token estimate (`tokens::estimate(model, &request)`).
    pub token_size: u64,
}

/// Filter a `(ToolSpec, ToolSource)` catalog through `loadout`, returning only the tools
/// callable under `loadout`.
#[must_use]
pub fn filter_catalog(
    catalog: &[(ToolSpec, ToolSource)],
    loadout: &SessionLoadout,
) -> Vec<ToolSpec> {
    let mut specs: Vec<ToolSpec> = catalog
        .iter()
        .filter(|(spec, source)| {
            if loadout.is_everything {
                return true;
            }
            match source {
                ToolSource::Native { .. } => loadout.is_native_tool_callable(&spec.name),
                ToolSource::Mcp { server, .. } => loadout.is_mcp_tool_callable(server, &spec.name),
                ToolSource::Plugin { name, .. } => {
                    loadout.is_mcp_tool_callable(&tools::mcp::plugin_server_key(name), &spec.name)
                }
            }
        })
        .map(|(spec, _)| spec.clone())
        .collect();
    specs.sort_by(|a, b| a.name.cmp(&b.name));
    specs
}

/// Assemble a real [`ChatRequest`] (system prompt + direct tool JSON schemas) for `loadout`
/// using the exact same prompt-building and token-estimation machinery as `Turn::rebase`,
/// and measure its exact bytes and token count via [`tokens::estimate`].
#[allow(clippy::too_many_arguments)]
pub fn assemble_profile_request(
    data_dir: &Path,
    loadout: &SessionLoadout,
    catalog: &[(ToolSpec, ToolSource)],
    mut plugin_prompts: Vec<(&'static str, String)>,
    runtime_only: bool,
    status_tool: bool,
    has_pool: bool,
    model: &str,
) -> AssembledProfileRequest {
    let hidden_groups = loadout.hidden_groups();
    let context_marks_on = !hidden_groups.contains("context");
    let specs = filter_catalog(catalog, loadout);

    let prompt_state = prompt_sections::load_state(data_dir);
    prompt_sections::apply_plugin_state(&mut plugin_prompts, &prompt_state);

    // Track which prompt sections are actually present in the assembled prompt.
    let mut sections: Vec<String> = Vec::new();
    if !prompt_state.is_disabled("core.header") {
        sections.push("core.header".to_owned());
    }
    if !prompt_state.is_disabled(prompt_sections::STANDING_ID) {
        let standing = std::fs::read_to_string(data_dir.join("prompt.md")).unwrap_or_default();
        if !standing.trim().is_empty() {
            sections.push(prompt_sections::STANDING_ID.to_owned());
        }
    }
    if !prompt_state.is_disabled("core.guidance") {
        sections.push("core.guidance".to_owned());
    }
    for (plugin, text) in &plugin_prompts {
        if prompt_sections::plugin_prompt_visible(plugin, &hidden_groups) && !text.trim().is_empty()
        {
            sections.push(format!("plugin.{plugin}"));
        }
    }

    let blocks = prompt_blocks(plugin_prompts, None, true, &hidden_groups);

    // Compute resolved skills matching this loadout.
    let skills_dir = skills::dir(data_dir);
    let resolved_skills: Vec<String> = skills::index(&skills_dir)
        .into_iter()
        .filter(|s| loadout.is_skill_allowed(&s.name))
        .map(|s| s.name)
        .collect();

    let mut system = frame::baseline_dated_with_skills(
        data_dir,
        None,
        "",
        &blocks,
        None,
        true,
        false,
        false,
        false,
        data_dir,
        Some(loadout),
    );

    if status_tool {
        let status_prompt = prompt_state.resolve("core.status", crate::status::PROMPT);
        if !status_prompt.trim().is_empty() {
            system.push('\n');
            system.push_str(status_prompt);
            sections.push("core.status".to_owned());
        }
    }

    if has_pool {
        let runtime_header = if prompt_state.is_disabled("core.runtime") {
            Some("")
        } else {
            prompt_state
                .overrides
                .get("core.runtime")
                .map(String::as_str)
        };
        let runtime_block = repl::prompt_block_with_header(&specs, runtime_only, runtime_header);
        if !runtime_block.is_empty() {
            system.push_str("\n\n");
            system.push_str(&runtime_block);
            sections.push("core.runtime".to_owned());
        }
    }

    let menu = on_request_menu(loadout);
    if !menu.is_empty() {
        system.push_str("\n\n");
        system.push_str(&menu);
        sections.push("core.on_request_menu".to_owned());
    }

    if context_marks_on {
        let trim_doc = prompt_state.resolve("core.context_trim", crate::context_marks::PROMPT);
        if !trim_doc.trim().is_empty() {
            system.push_str("\n\n");
            system.push_str(trim_doc);
            sections.push("core.context_trim".to_owned());
        }
    }

    let mut direct = direct_specs(
        specs,
        has_pool,
        runtime_only,
        !hidden_groups.contains("subagents"),
        None,
        status_tool,
        context_marks_on,
    );
    if loadout.has_on_request_groups() {
        direct.push(load_group_spec());
        direct.sort_by(|a, b| a.name.cmp(&b.name));
    }

    let tools_wire: Vec<genai::chat::Tool> = direct.into_iter().map(direct_tool).collect();
    let request = ChatRequest::default()
        .with_system(system)
        .with_tools(tools_wire);
    let (measured_bytes, _flat) = tokens::request_size(&request);
    let token_size = tokens::estimate(model, &request);

    AssembledProfileRequest {
        request,
        prompt_sections: sections,
        skills: resolved_skills,
        measured_bytes,
        token_size,
    }
}

/// Resolve `profile` and measure it from an actually assembled request (`profiles_list`).
#[allow(clippy::too_many_arguments)]
pub fn summarize_profile(
    data_dir: &Path,
    profile: &Profile,
    catalog: &[(ToolSpec, ToolSource)],
    plugin_prompts: Vec<(&'static str, String)>,
    runtime_only: bool,
    status_tool: bool,
    has_pool: bool,
    model: &str,
) -> Result<ProfileSummary, String> {
    let builtin = tools::is_builtin_profile(&profile.name);
    let source = if builtin {
        ProfileSource::Builtin
    } else {
        ProfileSource::User
    };
    summarize_profile_with_meta(
        data_dir,
        profile,
        builtin,
        source,
        catalog,
        plugin_prompts,
        runtime_only,
        status_tool,
        has_pool,
        model,
    )
}

/// Resolve a [`ListedProfile`] (carrying built-in/source metadata) and measure it from an
/// actually assembled request (`profiles_list`).
#[allow(clippy::too_many_arguments)]
pub fn summarize_profile_entry(
    data_dir: &Path,
    entry: &ListedProfile,
    catalog: &[(ToolSpec, ToolSource)],
    plugin_prompts: Vec<(&'static str, String)>,
    runtime_only: bool,
    status_tool: bool,
    has_pool: bool,
    model: &str,
) -> Result<ProfileSummary, String> {
    summarize_profile_with_meta(
        data_dir,
        &entry.profile,
        entry.builtin,
        entry.source,
        catalog,
        plugin_prompts,
        runtime_only,
        status_tool,
        has_pool,
        model,
    )
}

#[allow(clippy::too_many_arguments)]
fn summarize_profile_with_meta(
    data_dir: &Path,
    profile: &Profile,
    builtin: bool,
    source: ProfileSource,
    catalog: &[(ToolSpec, ToolSource)],
    plugin_prompts: Vec<(&'static str, String)>,
    runtime_only: bool,
    status_tool: bool,
    has_pool: bool,
    model: &str,
) -> Result<ProfileSummary, String> {
    let loadout = resolve_profiles(std::slice::from_ref(profile), &[], &[], 0)?;
    let assembled = assemble_profile_request(
        data_dir,
        &loadout,
        catalog,
        plugin_prompts,
        runtime_only,
        status_tool,
        has_pool,
        model,
    );
    let mcp = if loadout.all_mcp {
        vec!["*".to_owned()]
    } else {
        loadout
            .mcp_servers
            .iter()
            .map(|s| tools::profiles::normalize_mcp_id(s))
            .collect()
    };
    let tools_list: Vec<String> = loadout.extra_tools.iter().cloned().collect();
    Ok(ProfileSummary {
        name: profile.name.clone(),
        description: profile.description.clone(),
        builtin,
        source: Some(source),
        groups: loadout.groups,
        tools: tools_list,
        mcp,
        skills: assembled.skills,
        prompt_sections: assembled.prompt_sections,
        measured_bytes: assembled.measured_bytes,
        token_size: assembled.token_size,
        token_model: model.to_owned(),
    })
}

/// Shared measurement path for `profile_measure` and `profile_draft`: resolves `profile`
/// and `SessionLoadout::everything(0)` against the same catalog, prompts, and engine config,
/// measuring both from actually assembled `ChatRequest`s via `tokens::estimate`.
#[allow(clippy::too_many_arguments)]
pub fn measure_profile_vs_everything(
    data_dir: &Path,
    profile: &Profile,
    catalog: &[(ToolSpec, ToolSource)],
    plugin_prompts: Vec<(&'static str, String)>,
    runtime_only: bool,
    status_tool: bool,
    has_pool: bool,
    model: &str,
) -> Result<MeasuredProfile, String> {
    let summary = summarize_profile(
        data_dir,
        profile,
        catalog,
        plugin_prompts.clone(),
        runtime_only,
        status_tool,
        has_pool,
        model,
    )?;
    let everything = assemble_profile_request(
        data_dir,
        &SessionLoadout::everything(0),
        catalog,
        plugin_prompts,
        runtime_only,
        status_tool,
        has_pool,
        model,
    );
    Ok(MeasuredProfile {
        summary,
        everything_size: everything.token_size,
        everything_measured_bytes: everything.measured_bytes,
    })
}

/// Complete a [`tools::ComputedEffectiveTools`] snapshot with the real assembled-request
/// `token_size` and `token_model` (via [`assemble_profile_request`]) and `has_messages`.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn finalize_effective_tools(
    data_dir: &Path,
    mut computed: tools::ComputedEffectiveTools,
    plugin_prompts: Vec<(&'static str, String)>,
    has_messages: bool,
    runtime_only: bool,
    status_tool: bool,
    has_pool: bool,
    model: &str,
) -> tools::SessionEffectiveTools {
    let assembled = assemble_profile_request(
        data_dir,
        &computed.effective_loadout,
        &computed.callable_catalog,
        plugin_prompts,
        runtime_only,
        status_tool,
        has_pool,
        model,
    );
    computed.view.has_messages = has_messages;
    computed.view.token_size = assembled.token_size;
    computed.view.token_model = model.to_owned();
    computed.view
}

#[cfg(test)]
mod tests {
    use super::*;
    use kameo::actor::Spawn as _;
    use runtime::Runtime;
    use tools::profiles::{delete_profile, load_profile, put_profile, resolve_for_subject};
    use tools::{
        GetLoadout, Invoke, ListTools, RegisterTool, Risk, SessionSubject, SetCap, SetLoadout,
        ToolCall, ToolCx, ToolOutput,
    };

    struct StubTool {
        name: &'static str,
        risk: Risk,
        direct: bool,
        schema: serde_json::Value,
    }

    impl tools::ErasedTool for StubTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.name.to_owned(),
                description: format!("Stub description for {}", self.name),
                schema: self.schema.clone(),
                risk: self.risk,
                direct: self.direct,
                returns: "str".to_owned(),
            }
        }
        fn source(&self) -> ToolSource {
            ToolSource::Native {
                version: "test".to_owned(),
            }
        }
        fn origin(&self) -> String {
            "test".to_owned()
        }
        fn consumes_secrets(&self) -> bool {
            false
        }
        fn promotable(&self) -> bool {
            false
        }
        fn call(
            &self,
            _args: serde_json::Value,
            _cx: ToolCx,
        ) -> futures::future::BoxFuture<'_, anyhow::Result<ToolOutput>> {
            let name = self.name;
            Box::pin(async move { Ok(ToolOutput::ok(format!("ran:{name}"))) })
        }
    }

    fn stub(name: &'static str, risk: Risk, direct: bool) -> tools::DynTool {
        std::sync::Arc::new(StubTool {
            name,
            risk,
            direct,
            schema: serde_json::json!({
                "type": "object",
                "properties": { "input": { "type": "string" } }
            }),
        })
    }

    #[test]
    fn off_group_absent_from_request_and_refused_at_dispatch() {
        crate::with_test_registry(async {
            let dir = crate::test_dir("profiles-off-dispatch");
            let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            // Register representative native tools across groups.
            for t in [
                stub("browser_open", Risk::Mutating, false),
                stub("add_skill", Risk::Mutating, false),
                stub("http_request", Risk::Mutating, false),
                stub("search_web", Risk::ReadOnly, false),
                stub("knowledge_get", Risk::ReadOnly, false),
                stub("knowledge_put", Risk::Mutating, false),
            ] {
                reg.ask(RegisterTool(t)).await.unwrap();
            }
            let session = SessionId::new();
            // Turn approvals off so an allowed ReadOnly/Mutating stub runs without hanging on a card.
            let _ = reg
                .ask(tools::SetApprovals {
                    session: Some(session),
                    enabled: false,
                    clear: false,
                })
                .await;

            let profile = Profile {
                name: "files-only".into(),
                description: None,
                groups: BTreeMap::from([("files".into(), GroupState::Included)]),
                skills: vec![],
                mcp: vec![],
                tools: vec![],
            };
            let loadout = resolve_profiles(&[profile], &[], &[], 1_000).unwrap();
            reg.ask(SetLoadout {
                session,
                loadout: Some(loadout.clone()),
            })
            .await
            .unwrap();

            // 1. Assembled request omits off groups' tools AND plugin prompt blocks.
            let catalog = reg.ask(tools::ListToolCatalog).await.unwrap();
            let plugin_prompts = vec![
                ("sandbox", "SANDBOX_PROMPT_BLOCK".to_owned()),
                ("tools", "SETUP_PROMPT_BLOCK".to_owned()),
                ("web", "WEB_PROMPT_BLOCK".to_owned()),
                ("knowledge", "KNOWLEDGE_PROMPT_BLOCK".to_owned()),
            ];
            let assembled = assemble_profile_request(
                dir.path(),
                &loadout,
                &catalog,
                plugin_prompts,
                true,
                true,
                true,
                "anthropic/claude-sonnet-4-6",
            );
            let sys = assembled.request.system.as_deref().unwrap_or("");
            let tools_json = serde_json::to_string(&assembled.request.tools).unwrap();
            for off_tool in ["browser_open", "add_skill", "http_request", "knowledge_put"] {
                assert!(
                    !sys.contains(off_tool),
                    "{off_tool} leaked into system prompt"
                );
                assert!(
                    !tools_json.contains(off_tool),
                    "{off_tool} leaked into request tools[]"
                );
            }
            assert!(!sys.contains("SANDBOX_PROMPT_BLOCK"));
            assert!(!sys.contains("SETUP_PROMPT_BLOCK"));
            assert!(!sys.contains("WEB_PROMPT_BLOCK"));
            assert!(!sys.contains("KNOWLEDGE_PROMPT_BLOCK"));
            // Included group & base floor tools ARE present.
            assert!(sys.contains("read_file"));
            assert!(sys.contains("search_web"));
            assert!(sys.contains("knowledge_get"));

            // 2. Calling off tools is REFUSED AT DISPATCH (not only hidden).
            for off_tool in ["browser_open", "add_skill", "http_request", "knowledge_put"] {
                let out = reg
                    .ask(Invoke(ToolCall {
                        id: format!("c-{off_tool}"),
                        name: off_tool.into(),
                        args: serde_json::json!({}),
                        session,
                        quiet: true,
                    }))
                    .await
                    .unwrap();
                assert!(out.is_error, "{off_tool} must be refused at dispatch");
                assert!(
                    out.content.contains("disabled by this session's profile"),
                    "expected profile refusal for {off_tool}, got: {}",
                    out.content
                );
            }

            // Base floor tools remain callable.
            for ok_tool in ["search_web", "knowledge_get"] {
                let out = reg
                    .ask(Invoke(ToolCall {
                        id: format!("c-{ok_tool}"),
                        name: ok_tool.into(),
                        args: serde_json::json!({}),
                        session,
                        quiet: true,
                    }))
                    .await
                    .unwrap();
                assert!(!out.is_error, "base tool {ok_tool} failed: {}", out.content);
            }

            // Ruling 9: profiles only narrow; risk cap still applies on top of Included `files`.
            reg.ask(SetCap {
                session,
                cap: Some(Risk::ReadOnly),
            })
            .await
            .unwrap();
            let listed = reg.ask(ListTools(Some(session))).await.unwrap();
            assert!(listed.iter().any(|s| s.name == "read_file"));
            assert!(!listed.iter().any(|s| s.name == "write_file"));
        });
    }

    #[test]
    fn on_request_group_is_one_line_menu_loads_and_logs() {
        crate::with_test_registry(async {
            let dir = crate::test_dir("profiles-on-request");
            let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            reg.ask(RegisterTool(stub("browser_open", Risk::ReadOnly, false)))
                .await
                .unwrap();

            let store = crate::store::Store::open(&dir.path().join("sessions.sqlite"), None)
                .await
                .unwrap();
            let session = SessionId::new();
            store
                .create_session(session, "anthropic/claude-sonnet-4-6", None, None, None)
                .await
                .unwrap();
            let _ = reg
                .ask(tools::SetApprovals {
                    session: Some(session),
                    enabled: false,
                    clear: false,
                })
                .await;

            // Save profile to disk so we can verify `load_group` does NOT persist back to YAML.
            reg.ask(RegisterTool(stub("sandbox_list", Risk::ReadOnly, false)))
                .await
                .unwrap();
            let profile = Profile {
                name: "lazy-sandbox".into(),
                description: None,
                groups: BTreeMap::from([
                    ("files".into(), GroupState::Included),
                    ("sandbox".into(), GroupState::OnRequest),
                ]),
                skills: vec![],
                mcp: vec![],
                tools: vec![],
            };
            put_profile(dir.path(), profile.clone()).unwrap();
            let loadout = resolve_for_subject(
                dir.path(),
                SessionSubject::Scoped,
                Some(&["lazy-sandbox".into()]),
                &[],
                &[],
                1_000,
            )
            .unwrap();
            store.save_session_loadout(session, &loadout).await.unwrap();
            reg.ask(SetLoadout {
                session,
                loadout: Some(loadout.clone()),
            })
            .await
            .unwrap();

            // Before `load_group`: `sandbox_list` is NOT described; ONE menu line is shown; `load_group` tool offered.
            let catalog = reg.ask(tools::ListToolCatalog).await.unwrap();
            let assembled = assemble_profile_request(
                dir.path(),
                &loadout,
                &catalog,
                vec![("sandbox", "SANDBOX_FULL_GUIDE".to_owned())],
                true,
                true,
                true,
                "anthropic/claude-sonnet-4-6",
            );
            let sys = assembled.request.system.as_deref().unwrap_or("");
            assert!(!sys.contains("sandbox_list"));
            assert!(!sys.contains("SANDBOX_FULL_GUIDE"));
            assert!(sys.contains("## On-request tool groups"));
            let menu_lines: Vec<&str> = sys
                .lines()
                .filter(|l| l.starts_with("- sandbox:"))
                .collect();
            assert_eq!(
                menu_lines.len(),
                1,
                "expected exactly ONE menu line for sandbox"
            );
            assert!(
                assembled
                    .request
                    .tools
                    .as_ref()
                    .unwrap()
                    .iter()
                    .any(|t| t.name.as_str() == LOAD_GROUP_NAME),
                "load_group tool must be offered"
            );

            // Calling `sandbox_list` before `load_group` is refused.
            let before = reg
                .ask(Invoke(ToolCall {
                    id: "c1".into(),
                    name: "sandbox_list".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(before.is_error);
            assert!(before.content.contains("load_group"));

            // Call `load_group("sandbox")`.
            let load_out = execute_load_group(
                &reg,
                &store,
                session,
                &serde_json::json!({ "name": "sandbox" }),
            )
            .await;
            assert!(
                !load_out.is_error,
                "load_group failed: {}",
                load_out.content
            );
            assert!(load_out.content.contains("sandbox_list"));

            // Logged event written to SQLite event store AND recorded on frozen loadout with timestamp.
            let events = store.session_loadout_events(session).await.unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].group_name, "sandbox");
            assert_eq!(events[0].event_kind, "load_group");
            assert!(events[0].loaded_at_ms > 0);

            let live_loadout = reg.ask(GetLoadout(session)).await.unwrap().unwrap();
            assert_eq!(live_loadout.loaded_on_request.len(), 1);
            assert_eq!(live_loadout.loaded_on_request[0].group, "sandbox");
            assert_eq!(
                live_loadout.effective_group_state("sandbox"),
                GroupState::Included
            );

            // Calling `sandbox_list` now SUCCEEDS!
            let after = reg
                .ask(Invoke(ToolCall {
                    id: "c2".into(),
                    name: "sandbox_list".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                !after.is_error,
                "sandbox_list should work after load_group: {}",
                after.content
            );

            // Profile file on disk is NOT mutated.
            let on_disk = load_profile(dir.path(), "lazy-sandbox").unwrap();
            assert_eq!(on_disk.groups.get("sandbox"), Some(&GroupState::OnRequest));
            let _ = delete_profile(dir.path(), "lazy-sandbox");
        });
    }

    #[test]
    fn subagent_loadout_never_exceeds_parent() {
        crate::with_test_registry(async {
            let dir = crate::test_dir("profiles-subagent-intersect");
            let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            reg.ask(RegisterTool(stub("browser_open", Risk::ReadOnly, false)))
                .await
                .unwrap();
            reg.ask(RegisterTool(stub("sandbox_list", Risk::ReadOnly, false)))
                .await
                .unwrap();

            let parent_profile = Profile {
                name: "parent-p".into(),
                description: None,
                groups: BTreeMap::from([
                    ("files".into(), GroupState::Included),
                    ("browser".into(), GroupState::OnRequest),
                    ("sandbox".into(), GroupState::Off),
                ]),
                skills: vec!["rust".into()],
                mcp: vec!["mcp:github".into()],
                tools: vec![],
            };
            let child_wide_profile = Profile {
                name: "child-wide".into(),
                description: None,
                groups: BTreeMap::from([
                    ("files".into(), GroupState::Included),
                    ("browser".into(), GroupState::Included),
                    ("sandbox".into(), GroupState::Included),
                ]),
                skills: vec!["rust".into(), "k8s".into()],
                mcp: vec!["mcp:github".into(), "mcp:prod".into()],
                tools: vec![],
            };
            let parent_loadout = resolve_profiles(&[parent_profile], &[], &[], 1_000).unwrap();
            let child_req = resolve_profiles(&[child_wide_profile], &[], &[], 2_000).unwrap();

            let effective_child = parent_loadout.intersect(&child_req, 2_000);
            assert_eq!(
                effective_child.effective_group_state("files"),
                GroupState::Included
            );
            assert_eq!(
                effective_child.effective_group_state("browser"),
                GroupState::OnRequest,
                "child cannot widen parent's on_request to included"
            );
            assert_eq!(
                effective_child.effective_group_state("sandbox"),
                GroupState::Off,
                "child cannot widen parent's off to included"
            );
            assert!(effective_child.is_skill_allowed("rust"));
            assert!(!effective_child.is_skill_allowed("k8s"));
            assert!(effective_child.is_mcp_server_callable("github"));
            assert!(!effective_child.is_mcp_server_callable("prod"));

            // Also verify live enforcement through `Agents::InstallSessionLoadout` on a real child session.
            let agents =
                crate::Agents::spawn(crate::supervisor::bare_agents(rt.clone(), None, false).await);
            let parent = agents
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        system: true,
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            agents
                .ask(crate::InstallSessionLoadout {
                    session: parent,
                    loadout: parent_loadout,
                    only_if_absent: false,
                })
                .await
                .unwrap();

            let store = agents.ask(crate::DurableStore).await.unwrap();
            let child = SessionId::new();
            store
                .create_session(
                    child,
                    "anthropic/claude-sonnet-4-6",
                    Some(parent),
                    Some("sub"),
                    None,
                )
                .await
                .unwrap();
            let installed = agents
                .ask(crate::InstallSessionLoadout {
                    session: child,
                    loadout: child_req,
                    only_if_absent: false,
                })
                .await
                .unwrap();
            assert_eq!(installed.effective_group_state("sandbox"), GroupState::Off);
            assert_eq!(
                installed.effective_group_state("browser"),
                GroupState::OnRequest
            );

            let out = reg
                .ask(Invoke(ToolCall {
                    id: "c-sub-sandbox".into(),
                    name: "sandbox_list".into(),
                    args: serde_json::json!({}),
                    session: child,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(out.is_error, "subagent must not invoke parent's off group");
        });
    }

    #[test]
    fn root_theuth_desk_always_everything_owner_chat_allows_profiles() {
        crate::with_test_registry(async {
            let dir = crate::test_dir("profiles-root-owner");
            let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            for tool in [
                stub("read_file", Risk::ReadOnly, true),
                stub("sandbox_list", Risk::ReadOnly, false),
                stub("browser_open", Risk::ReadOnly, false),
                stub("add_skill", Risk::ReadOnly, false),
                stub("search_web", Risk::ReadOnly, true),
            ] {
                reg.ask(RegisterTool(tool)).await.unwrap();
            }

            put_profile(
                dir.path(),
                Profile {
                    name: "narrow".into(),
                    description: None,
                    groups: BTreeMap::from([("files".into(), GroupState::Included)]),
                    skills: vec![],
                    mcp: vec![],
                    tools: vec![],
                },
            )
            .unwrap();

            // Direct subject guard checks: root theuth desk refuses narrowing; owner chat allows it
            // and defaults to Everything when no profile is chosen.
            let root_err = resolve_for_subject(
                dir.path(),
                SessionSubject::RootTheuth,
                Some(&["narrow".into()]),
                &[],
                &[],
                1_000,
            )
            .unwrap_err();
            assert!(
                root_err.contains("root theuth desk") && root_err.contains("Everything"),
                "expected root theuth Everything refusal, got: {root_err}"
            );
            assert!(
                resolve_for_subject(
                    dir.path(),
                    SessionSubject::RootTheuth,
                    None,
                    &[],
                    &[],
                    1_000,
                )
                .unwrap()
                .is_everything
            );
            assert!(
                resolve_for_subject(dir.path(), SessionSubject::OwnerChat, None, &[], &[], 1_000,)
                    .unwrap()
                    .is_everything
            );
            let owner_coding = resolve_for_subject(
                dir.path(),
                SessionSubject::OwnerChat,
                Some(&["coding".into()]),
                &[],
                &[],
                1_000,
            )
            .expect("owner chat resolve_for_subject must accept chosen profiles");
            assert!(!owner_coding.is_everything);
            assert_eq!(owner_coding.profiles, vec!["coding".to_owned()]);

            // Live supervisor checks for owner chat AND root `theuth` desk.
            let agents =
                crate::Agents::spawn(crate::supervisor::bare_agents(rt.clone(), None, false).await);

            // 1. Owner chat with no choice resolves to Everything and gets all registered tools.
            let everything_owner = agents
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let everything_info = agents
                .ask(crate::GetSessionLoadout {
                    session: everything_owner,
                })
                .await
                .unwrap();
            assert!(everything_info.loadout.is_everything);
            let everything_tools = reg.ask(ListTools(Some(everything_owner))).await.unwrap();

            // 2. CreateSession for owner chat with `profiles: ["coding"]` SUCCEEDS and shrinks
            //    its resolved tool list compared to Everything.
            let coding_owner = agents
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        profiles: Some(vec!["coding".into()]),
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .expect("owner chat CreateSession with profiles must succeed")
                .session;
            let coding_info = agents
                .ask(crate::GetSessionLoadout {
                    session: coding_owner,
                })
                .await
                .unwrap();
            assert!(!coding_info.loadout.is_everything);
            assert_eq!(coding_info.loadout.profiles, vec!["coding".to_owned()]);
            let coding_tools = reg.ask(ListTools(Some(coding_owner))).await.unwrap();
            assert!(
                coding_tools.len() < everything_tools.len(),
                "coding owner chat tool list ({}) must be smaller than Everything ({})",
                coding_tools.len(),
                everything_tools.len()
            );
            assert!(coding_tools.iter().any(|t| t.name == "read_file"));
            assert!(!coding_tools.iter().any(|t| t.name == "add_skill"));
            let denied = reg
                .ask(Invoke(ToolCall {
                    id: "c-owner-setup-denied".into(),
                    name: "add_skill".into(),
                    args: serde_json::json!({}),
                    session: coding_owner,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                denied.is_error,
                "setup tool must be refused on coding owner chat, got: {}",
                denied.content
            );

            // 3. Subagent spawned under a narrowed owner chat never widens past its parent.
            let store = agents.ask(crate::DurableStore).await.unwrap();
            let sub = SessionId::new();
            store
                .create_session(
                    sub,
                    "anthropic/claude-sonnet-4-6",
                    Some(coding_owner),
                    Some("sub"),
                    None,
                )
                .await
                .unwrap();
            let installed_sub = agents
                .ask(crate::InstallSessionLoadout {
                    session: sub,
                    loadout: tools::SessionLoadout::everything(2_000),
                    only_if_absent: false,
                })
                .await
                .unwrap();
            assert_eq!(
                installed_sub.effective_group_state("setup"),
                GroupState::Off
            );

            // 4. RestartWithProfiles on an owner chat SUCCEEDS and installs the new narrow loadout.
            let restarted = agents
                .ask(crate::RestartWithProfiles {
                    session: everything_owner,
                    profiles: vec!["narrow".into()],
                    tools_extra: vec![],
                    never: vec![],
                })
                .await
                .expect("RestartWithProfiles on owner chat must succeed");
            assert_eq!(restarted.old_session, everything_owner);
            assert!(!restarted.loadout.is_everything);
            assert_eq!(restarted.loadout.profiles, vec!["narrow".to_owned()]);
            let restarted_tools = reg
                .ask(ListTools(Some(restarted.new_session)))
                .await
                .unwrap();
            assert!(
                restarted_tools.len() < everything_tools.len(),
                "restarted owner chat tool list ({}) must be smaller than Everything ({})",
                restarted_tools.len(),
                everything_tools.len()
            );

            // 5. Root `theuth` desk (`parent == None, desk == Some("theuth")`):
            //    BOTH InstallSessionLoadout and RestartWithProfiles narrowing stay REFUSED.
            let theuth_desk = SessionId::new();
            store
                .create_session(theuth_desk, "anthropic/claude-sonnet-4-6", None, None, None)
                .await
                .unwrap();
            store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
            let install_theuth_err = agents
                .ask(crate::InstallSessionLoadout {
                    session: theuth_desk,
                    loadout: owner_coding,
                    only_if_absent: false,
                })
                .await
                .unwrap_err();
            assert!(
                install_theuth_err.to_string().contains("root theuth desk"),
                "expected root theuth InstallSessionLoadout refusal, got: {install_theuth_err}"
            );
            let restart_theuth_err = agents
                .ask(crate::RestartWithProfiles {
                    session: theuth_desk,
                    profiles: vec!["narrow".into()],
                    tools_extra: vec![],
                    never: vec![],
                })
                .await
                .unwrap_err();
            assert!(
                restart_theuth_err.to_string().contains("root theuth desk"),
                "expected root theuth RestartWithProfiles refusal, got: {restart_theuth_err}"
            );
        });
    }

    #[test]
    fn mid_session_profile_change_applies_next_session() {
        crate::with_test_registry(async {
            let dir = crate::test_dir("profiles-freeze-next");
            let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            reg.ask(RegisterTool(stub("sandbox_list", Risk::ReadOnly, false)))
                .await
                .unwrap();
            reg.ask(RegisterTool(stub("browser_open", Risk::ReadOnly, false)))
                .await
                .unwrap();

            // Write v1 profile: sandbox ON, browser OFF.
            put_profile(
                dir.path(),
                Profile {
                    name: "worker".into(),
                    description: None,
                    groups: BTreeMap::from([("sandbox".into(), GroupState::Included)]),
                    skills: vec![],
                    mcp: vec![],
                    tools: vec![],
                },
            )
            .unwrap();

            let agents =
                crate::Agents::spawn(crate::supervisor::bare_agents(rt.clone(), None, false).await);
            let s1 = agents
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        system: true,
                        profiles: Some(vec!["worker".into()]),
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .unwrap()
                .session;
            let _ = reg
                .ask(tools::SetApprovals {
                    session: Some(s1),
                    enabled: false,
                    clear: false,
                })
                .await;

            // Session 1 sees sandbox ON, browser OFF.
            let l1 = agents
                .ask(crate::GetSessionLoadout { session: s1 })
                .await
                .unwrap()
                .loadout;
            assert_eq!(l1.effective_group_state("sandbox"), GroupState::Included);
            assert_eq!(l1.effective_group_state("browser"), GroupState::Off);

            // Edit `worker.yaml` mid-session: flip to browser ON, sandbox OFF!
            put_profile(
                dir.path(),
                Profile {
                    name: "worker".into(),
                    description: None,
                    groups: BTreeMap::from([("browser".into(), GroupState::Included)]),
                    skills: vec![],
                    mcp: vec![],
                    tools: vec![],
                },
            )
            .unwrap();

            // Session 1 MUST STILL have its frozen v1 loadout!
            let l1_after = agents
                .ask(crate::GetSessionLoadout { session: s1 })
                .await
                .unwrap()
                .loadout;
            assert_eq!(
                l1_after.effective_group_state("sandbox"),
                GroupState::Included
            );
            assert_eq!(l1_after.effective_group_state("browser"), GroupState::Off);
            let out_s1_sandbox = reg
                .ask(Invoke(ToolCall {
                    id: "c-s1".into(),
                    name: "sandbox_list".into(),
                    args: serde_json::json!({}),
                    session: s1,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(!out_s1_sandbox.is_error);

            // Restart with `worker` -> Session 2 gets v2 (browser ON, sandbox OFF), Session 1 archived!
            let restarted = agents
                .ask(crate::RestartWithProfiles {
                    session: s1,
                    profiles: vec!["worker".into()],
                    tools_extra: vec![],
                    never: vec![],
                })
                .await
                .unwrap();
            assert_eq!(restarted.old_session, s1);
            assert_ne!(restarted.new_session, s1);
            assert_eq!(
                restarted.loadout.effective_group_state("browser"),
                GroupState::Included
            );
            assert_eq!(
                restarted.loadout.effective_group_state("sandbox"),
                GroupState::Off
            );
            let _ = reg
                .ask(tools::SetApprovals {
                    session: Some(restarted.new_session),
                    enabled: false,
                    clear: false,
                })
                .await;
            let out_s2_browser = reg
                .ask(Invoke(ToolCall {
                    id: "c-s2-b".into(),
                    name: "browser_open".into(),
                    args: serde_json::json!({}),
                    session: restarted.new_session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(!out_s2_browser.is_error);
            let out_s2_sandbox = reg
                .ask(Invoke(ToolCall {
                    id: "c-s2-s".into(),
                    name: "sandbox_list".into(),
                    args: serde_json::json!({}),
                    session: restarted.new_session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(out_s2_sandbox.is_error);
        });
    }

    #[test]
    fn profiles_list_token_size_measured_from_assembled_request() {
        let dir = crate::test_dir("profiles-token-measure");
        let model = "anthropic/claude-sonnet-4-6";

        let minimal = Profile {
            name: "minimal".into(),
            description: None,
            groups: BTreeMap::new(),
            skills: vec![],
            mcp: vec![],
            tools: vec![],
        };
        let with_files = Profile {
            name: "with-files".into(),
            description: None,
            groups: BTreeMap::from([("files".into(), GroupState::Included)]),
            skills: vec![],
            mcp: vec![],
            tools: vec![],
        };

        let small_spec = ToolSpec {
            name: "read_file".into(),
            description: "Read a file.".into(),
            schema: serde_json::json!({
                "type": "object",
                "properties": { "path": { "type": "string" } }
            }),
            risk: Risk::ReadOnly,
            direct: true,
            returns: "str".to_owned(),
        };
        let small_catalog = vec![(
            small_spec.clone(),
            ToolSource::Native {
                version: "test".to_owned(),
            },
        )];

        let sum_min_small = summarize_profile(
            dir.path(),
            &minimal,
            &small_catalog,
            vec![],
            true,
            true,
            true,
            model,
        )
        .unwrap();
        let sum_files_small = summarize_profile(
            dir.path(),
            &with_files,
            &small_catalog,
            vec![],
            true,
            true,
            true,
            model,
        )
        .unwrap();

        // Exact match with the independently assembled ChatRequest's `tokens::estimate`.
        let loadout_files =
            resolve_profiles(std::slice::from_ref(&with_files), &[], &[], 0).unwrap();
        let assembled_small = assemble_profile_request(
            dir.path(),
            &loadout_files,
            &small_catalog,
            vec![],
            true,
            true,
            true,
            model,
        );
        assert_eq!(
            sum_files_small.token_size,
            tokens::estimate(model, &assembled_small.request)
        );
        assert!(
            sum_files_small.token_size > sum_min_small.token_size,
            "profile including files must measure more tokens than minimal"
        );

        // Grow the `files` tool's schema substantially and verify `with_files.token_size` grows
        // while `minimal.token_size` (where `files` is off) stays identical!
        let mut big_props = serde_json::Map::new();
        for i in 0..40 {
            big_props.insert(
                format!("extra_parameter_field_{i:02}"),
                serde_json::json!({
                    "type": "string",
                    "description": "Long schema documentation describing this parameter in full detail for real token measurement."
                }),
            );
        }
        let big_spec = ToolSpec {
            schema: serde_json::json!({
                "type": "object",
                "properties": big_props
            }),
            ..small_spec
        };
        let big_catalog = vec![(
            big_spec,
            ToolSource::Native {
                version: "test".to_owned(),
            },
        )];

        let sum_min_big = summarize_profile(
            dir.path(),
            &minimal,
            &big_catalog,
            vec![],
            true,
            true,
            true,
            model,
        )
        .unwrap();
        let sum_files_big = summarize_profile(
            dir.path(),
            &with_files,
            &big_catalog,
            vec![],
            true,
            true,
            true,
            model,
        )
        .unwrap();
        let assembled_big = assemble_profile_request(
            dir.path(),
            &loadout_files,
            &big_catalog,
            vec![],
            true,
            true,
            true,
            model,
        );

        assert_eq!(
            sum_files_big.token_size,
            tokens::estimate(model, &assembled_big.request)
        );
        assert!(
            sum_files_big.token_size > sum_files_small.token_size + 200,
            "growing files tool schema must increase measured token_size ({} vs {})",
            sum_files_big.token_size,
            sum_files_small.token_size
        );
        assert_eq!(
            sum_min_big.token_size, sum_min_small.token_size,
            "off group's schema growth must not affect minimal profile token_size"
        );
    }

    #[test]
    fn corrupt_loadout_json_on_open_fails_closed_and_emits_error() {
        crate::with_test_registry(async {
            let dir = crate::test_dir("profiles-corrupt-loadout");
            let fig = figment::Figment::new()
                .merge(("tools.approvals", false))
                .merge(("tools.login_path", false));
            let rt = runtime::Runtime::new(fig, dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            for tool in [
                stub("read_file", Risk::ReadOnly, true),
                stub("search_web", Risk::ReadOnly, true),
            ] {
                reg.ask(RegisterTool(tool)).await.unwrap();
            }

            let mut a = crate::supervisor::bare_agents(rt.clone(), None, false).await;
            let session = SessionId::new();
            a.store
                .create_session(session, "anthropic/claude-sonnet-4-6", None, None, None)
                .await
                .unwrap();

            // Corrupt the persisted `loadout_json` row directly in SQLite.
            {
                let mut tx = a.store.begin_write().await.unwrap();
                sqlx::query(
                    "INSERT INTO session_loadouts (session_id, loadout_json, frozen_at_ms) \
                     VALUES (?, ?, ?)",
                )
                .bind(session.to_string())
                .bind("{corrupt-not-valid-json")
                .bind(1_700_000_000_000_i64)
                .execute(&mut *tx)
                .await
                .unwrap();
                tx.commit().await.unwrap();
            }

            // Reopen the session through `Agents::open` (`a.session`).
            a.session(Some(session), None, None, (None, None))
                .await
                .unwrap();

            // 1. Registry MUST have a fail-closed loadout installed (NOT None / NOT Everything).
            let live = reg
                .ask(tools::GetLoadout(session))
                .await
                .unwrap()
                .expect("corrupt loadout_json must install a fail-closed loadout, not None");
            assert!(
                !live.is_everything,
                "corrupt loadout_json must NOT fail open to Everything"
            );
            assert_eq!(live.effective_group_state("files"), GroupState::Off);

            // 2. Non-base tool refused at dispatch; base floor tool allowed.
            let read_out = reg
                .ask(Invoke(ToolCall {
                    id: "c-read".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                read_out.is_error
                    && read_out
                        .content
                        .contains("disabled by this session's profile"),
                "non-base tool must be refused when loadout_json is corrupt, got: {}",
                read_out.content
            );
            let base_out = reg
                .ask(Invoke(ToolCall {
                    id: "c-base".into(),
                    name: "search_web".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                !base_out.is_error,
                "base floor tool must remain callable on fail-closed loadout: {}",
                base_out.content
            );

            // 3. Owner-visible session error recorded.
            let errs = a.store.errors(session).await.unwrap();
            assert!(
                errs.iter()
                    .any(|(_, msg)| msg.contains("corrupt") && msg.contains("failed closed")),
                "expected owner-visible corrupt loadout error in session history, got: {errs:?}"
            );
        });
    }

    #[test]
    fn child_of_session_with_corrupt_loadout_gets_fail_closed_not_everything() {
        crate::with_test_registry(async {
            let dir = crate::test_dir("profiles-corrupt-parent-child");
            let fig = figment::Figment::new()
                .merge(("tools.approvals", false))
                .merge(("tools.login_path", false));
            let rt = runtime::Runtime::new(fig, dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            for tool in [
                stub("read_file", Risk::ReadOnly, true),
                stub("search_web", Risk::ReadOnly, true),
            ] {
                reg.ask(RegisterTool(tool)).await.unwrap();
            }

            let agents =
                crate::Agents::spawn(crate::supervisor::bare_agents(rt.clone(), None, false).await);
            let store = agents.ask(crate::DurableStore).await.unwrap();

            // Create a parent session with a corrupt `loadout_json` row directly in SQLite
            // (and NOT loaded in ToolRegistry so `effective_loadout_of` must read SQLite).
            let parent = SessionId::new();
            store
                .create_session(parent, "anthropic/claude-sonnet-4-6", None, None, None)
                .await
                .unwrap();
            {
                let mut tx = store.begin_write().await.unwrap();
                sqlx::query(
                    "INSERT INTO session_loadouts (session_id, loadout_json, frozen_at_ms) \
                     VALUES (?, ?, ?)",
                )
                .bind(parent.to_string())
                .bind("{corrupt-parent-loadout-json")
                .bind(1_700_000_000_000_i64)
                .execute(&mut *tx)
                .await
                .unwrap();
                tx.commit().await.unwrap();
            }

            // Create a child session under the corrupt parent via CreateSession.
            let opened = agents
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        parent_session: Some(parent.to_string()),
                        ..Default::default()
                    },
                    peer: None,
                })
                .await
                .unwrap();
            let child = opened.session;

            // 1. Child loadout MUST be base floor (fail-closed), NOT Everything.
            let child_live = reg
                .ask(tools::GetLoadout(child))
                .await
                .unwrap()
                .expect("child of corrupt parent must have a fail-closed loadout installed");
            assert!(
                !child_live.is_everything,
                "child of corrupt parent must NOT fail open to Everything"
            );
            assert_eq!(child_live.effective_group_state("files"), GroupState::Off);

            // 2. Off-group tool is absent from ListTools and refused at Invoke; base floor works.
            let listed = reg.ask(ListTools(Some(child))).await.unwrap();
            assert!(
                !listed.iter().any(|t| t.name == "read_file"),
                "off-group tool read_file must be absent from child ListTools"
            );
            assert!(
                listed.iter().any(|t| t.name == "search_web"),
                "base floor tool search_web must remain listed for child"
            );
            let read_out = reg
                .ask(Invoke(ToolCall {
                    id: "c-child-read".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({}),
                    session: child,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                read_out.is_error
                    && read_out
                        .content
                        .contains("disabled by this session's profile"),
                "off-group tool must be refused on child of corrupt parent, got: {}",
                read_out.content
            );
            let base_out = reg
                .ask(Invoke(ToolCall {
                    id: "c-child-base".into(),
                    name: "search_web".into(),
                    args: serde_json::json!({}),
                    session: child,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                !base_out.is_error,
                "base floor tool must remain callable on child: {}",
                base_out.content
            );

            // 3. Owner-visible session error recorded naming the corrupt session and parse error.
            let errs = store.errors(parent).await.unwrap();
            let parent_str = parent.to_string();
            assert!(
                errs.iter().any(|(_, msg)| msg.contains(&parent_str)
                    && msg.contains("corrupt")
                    && msg.contains("failed closed")),
                "expected owner-visible corrupt loadout error for parent {parent_str}, got: {errs:?}"
            );
        });
    }

    #[test]
    fn desk_reopen_with_corrupt_loadout_keeps_fail_closed() {
        crate::with_test_registry(async {
            let dir = crate::test_dir("profiles-reopen-corrupt-only-if-absent");
            let fig = figment::Figment::new()
                .merge(("tools.approvals", false))
                .merge(("tools.login_path", false));
            let rt = runtime::Runtime::new(fig, dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            for tool in [
                stub("read_file", Risk::ReadOnly, true),
                stub("search_web", Risk::ReadOnly, true),
            ] {
                reg.ask(RegisterTool(tool)).await.unwrap();
            }

            let agents =
                crate::Agents::spawn(crate::supervisor::bare_agents(rt.clone(), None, false).await);
            let store = agents.ask(crate::DurableStore).await.unwrap();

            // Persist a desk session with a corrupt `loadout_json` row.
            let session = SessionId::new();
            store
                .create_session(session, "anthropic/claude-sonnet-4-6", None, None, None)
                .await
                .unwrap();
            store.set_desk(session, Some("legacy")).await.unwrap();
            {
                let mut tx = store.begin_write().await.unwrap();
                sqlx::query(
                    "INSERT INTO session_loadouts (session_id, loadout_json, frozen_at_ms) \
                     VALUES (?, ?, ?)",
                )
                .bind(session.to_string())
                .bind("{corrupt-desk-loadout-json")
                .bind(1_700_000_000_000_i64)
                .execute(&mut *tx)
                .await
                .unwrap();
                tx.commit().await.unwrap();
            }

            // Simulate desk reopen: roster resolves a desk without `profiles:` to Everything
            // and installs it with `only_if_absent: true`.
            let installed = agents
                .ask(crate::InstallSessionLoadout {
                    session,
                    loadout: SessionLoadout::everything(1_700_000_001_000),
                    only_if_absent: true,
                })
                .await
                .unwrap();

            // 1. Returned & live loadouts MUST stay fail-closed (NOT Everything).
            assert!(
                !installed.is_everything,
                "InstallSessionLoadout(only_if_absent: true) over corrupt row must NOT return Everything"
            );
            assert_eq!(installed.effective_group_state("files"), GroupState::Off);

            let live = reg
                .ask(tools::GetLoadout(session))
                .await
                .unwrap()
                .expect("registry must hold fail-closed loadout");
            assert!(
                !live.is_everything,
                "registry loadout must stay fail-closed, not Everything"
            );
            assert_eq!(live.effective_group_state("files"), GroupState::Off);

            // 2. Corrupt row in SQLite must NOT have been overwritten with Everything.
            assert!(
                store.session_loadout(session).await.is_err(),
                "corrupt session_loadouts row must NOT be overwritten with Everything"
            );

            // 3. Off-group tool absent & refused; base floor tool allowed.
            let listed = reg.ask(ListTools(Some(session))).await.unwrap();
            assert!(!listed.iter().any(|t| t.name == "read_file"));
            assert!(listed.iter().any(|t| t.name == "search_web"));
            let read_out = reg
                .ask(Invoke(ToolCall {
                    id: "c-reopen-read".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                read_out.is_error
                    && read_out
                        .content
                        .contains("disabled by this session's profile"),
                "off-group tool must be refused after reopen over corrupt row, got: {}",
                read_out.content
            );
            let base_out = reg
                .ask(Invoke(ToolCall {
                    id: "c-reopen-base".into(),
                    name: "search_web".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(!base_out.is_error);

            // 4. Owner-visible session error recorded naming the session and parse error.
            let errs = store.errors(session).await.unwrap();
            let sid_str = session.to_string();
            assert!(
                errs.iter().any(|(_, msg)| msg.contains(&sid_str)
                    && msg.contains("corrupt")
                    && msg.contains("failed closed")),
                "expected owner-visible corrupt loadout error for {sid_str}, got: {errs:?}"
            );
        });
    }

    #[test]
    fn private_scoped_session_gets_frozen_loadout_and_refuses_off_tools() {
        crate::with_test_registry(async {
            let dir = crate::test_dir("profiles-private-scoped");
            put_profile(
                dir.path(),
                Profile {
                    name: "minimal".into(),
                    description: Some("Base floor only".into()),
                    groups: BTreeMap::new(),
                    skills: vec![],
                    mcp: vec![],
                    tools: vec![],
                },
            )
            .unwrap();

            let fig = figment::Figment::new()
                .merge(("tools.approvals", false))
                .merge(("tools.login_path", false));
            let rt = runtime::Runtime::new(fig, dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            for tool in [
                stub("read_file", Risk::ReadOnly, true),
                stub("search_web", Risk::ReadOnly, true),
            ] {
                reg.ask(RegisterTool(tool)).await.unwrap();
            }

            let agents =
                crate::Agents::spawn(crate::supervisor::bare_agents(rt.clone(), None, false).await);
            let peer_closed = tokio_util::sync::CancellationToken::new();
            let opened = agents
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        retention: crate::Retention::Private,
                        view: Some("v-private-scoped".into()),
                        system: true,
                        profiles: Some(vec!["minimal".into()]),
                        ..Default::default()
                    },
                    peer: Some((1, peer_closed)),
                })
                .await
                .unwrap();
            let session = opened.session;

            // 1. Live ToolRegistry and GetSessionLoadout both hold the frozen narrow loadout.
            let reg_loadout =
                reg.ask(tools::GetLoadout(session)).await.unwrap().expect(
                    "private scoped session must have its loadout installed in ToolRegistry",
                );
            assert!(!reg_loadout.is_everything);
            assert_eq!(reg_loadout.effective_group_state("files"), GroupState::Off);

            let info = agents
                .ask(crate::GetSessionLoadout { session })
                .await
                .unwrap();
            assert!(!info.loadout.is_everything);
            assert_eq!(info.loadout.profiles, vec!["minimal".to_owned()]);

            // 2. Off-group tool refused at dispatch; base floor tool allowed.
            let read_out = reg
                .ask(Invoke(ToolCall {
                    id: "c-priv-read".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(
                read_out.is_error
                    && read_out
                        .content
                        .contains("disabled by this session's profile"),
                "off-group tool must be refused on private scoped session, got: {}",
                read_out.content
            );
            let base_out = reg
                .ask(Invoke(ToolCall {
                    id: "c-priv-base".into(),
                    name: "search_web".into(),
                    args: serde_json::json!({}),
                    session,
                    quiet: true,
                }))
                .await
                .unwrap();
            assert!(!base_out.is_error);
        });
    }

    #[test]
    fn private_owner_chat_allows_profiles_and_defaults_to_everything() {
        crate::with_test_registry(async {
            let dir = crate::test_dir("profiles-private-owner");
            put_profile(
                dir.path(),
                Profile {
                    name: "narrow".into(),
                    description: Some("Narrow profile".into()),
                    groups: BTreeMap::from([("files".into(), GroupState::Included)]),
                    skills: vec![],
                    mcp: vec![],
                    tools: vec![],
                },
            )
            .unwrap();

            let fig = figment::Figment::new()
                .merge(("tools.approvals", false))
                .merge(("tools.login_path", false));
            let rt = runtime::Runtime::new(fig, dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            for tool in [
                stub("read_file", Risk::ReadOnly, true),
                stub("add_skill", Risk::ReadOnly, false),
                stub("search_web", Risk::ReadOnly, true),
            ] {
                reg.ask(RegisterTool(tool)).await.unwrap();
            }

            let agents =
                crate::Agents::spawn(crate::supervisor::bare_agents(rt.clone(), None, false).await);

            // 1. CreateSession for private owner chat with profiles -> SUCCEEDS and shrinks tools.
            let narrow_peer = tokio_util::sync::CancellationToken::new();
            let private_narrow = agents
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        retention: crate::Retention::Private,
                        view: Some("v-priv-owner-1".into()),
                        profiles: Some(vec!["narrow".into()]),
                        ..Default::default()
                    },
                    peer: Some((10, narrow_peer)),
                })
                .await
                .expect("private owner chat CreateSession with profiles must succeed")
                .session;
            let narrow_info = agents
                .ask(crate::GetSessionLoadout {
                    session: private_narrow,
                })
                .await
                .unwrap();
            assert!(!narrow_info.loadout.is_everything);
            assert_eq!(narrow_info.loadout.profiles, vec!["narrow".to_owned()]);
            let narrow_tools = reg.ask(ListTools(Some(private_narrow))).await.unwrap();
            assert!(narrow_tools.iter().any(|t| t.name == "read_file"));
            assert!(!narrow_tools.iter().any(|t| t.name == "add_skill"));

            // 2. Open a normal private owner chat (no profiles -> resolves to Everything).
            let peer_closed = tokio_util::sync::CancellationToken::new();
            let private_owner = agents
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions {
                        retention: crate::Retention::Private,
                        view: Some("v-priv-owner-2".into()),
                        ..Default::default()
                    },
                    peer: Some((11, peer_closed)),
                })
                .await
                .unwrap()
                .session;
            let info = agents
                .ask(crate::GetSessionLoadout {
                    session: private_owner,
                })
                .await
                .unwrap();
            assert!(info.loadout.is_everything);
            let everything_tools = reg.ask(ListTools(Some(private_owner))).await.unwrap();
            assert!(narrow_tools.len() < everything_tools.len());

            // 3. InstallSessionLoadout with a narrower loadout on private owner chat -> SUCCEEDS.
            let narrow_loadout = resolve_for_subject(
                dir.path(),
                SessionSubject::OwnerChat,
                Some(&["narrow".into()]),
                &[],
                &[],
                1_000,
            )
            .unwrap();
            let installed = agents
                .ask(crate::InstallSessionLoadout {
                    session: private_owner,
                    loadout: narrow_loadout,
                    only_if_absent: false,
                })
                .await
                .expect("InstallSessionLoadout on private owner chat must succeed");
            assert!(!installed.is_everything);
            assert_eq!(installed.profiles, vec!["narrow".to_owned()]);

            // 4. RestartWithProfiles on private owner chat -> SUCCEEDS.
            let restarted = agents
                .ask(crate::RestartWithProfiles {
                    session: private_owner,
                    profiles: vec!["narrow".into()],
                    tools_extra: vec![],
                    never: vec![],
                })
                .await
                .expect("RestartWithProfiles on private owner chat must succeed");
            assert_eq!(restarted.old_session, private_owner);
            assert!(!restarted.loadout.is_everything);
            assert_eq!(restarted.loadout.profiles, vec!["narrow".to_owned()]);
        });
    }

    #[test]
    fn profiles_list_measures_all_builtins_from_assembled_request() {
        let dir = crate::test_dir("profiles-builtins-measure");
        let model = "anthropic/claude-sonnet-4-6";

        // Install realistic bundled skill files so skill-carrying built-ins measure their
        // real skills index contribution.
        let skills_dir = skills::dir(dir.path());
        std::fs::create_dir_all(&skills_dir).unwrap();
        for skill in tools::BUNDLED_SKILLS {
            std::fs::write(
                skills_dir.join(format!("{skill}.md")),
                format!("---\nname: {skill}\ndescription: Bundled {skill} skill instructions.\n---\n# {skill}\n"),
            )
            .unwrap();
        }

        // Representative native catalog covering all canonical groups (both direct and runtime
        // tools, modeled after `docs/design/244-tools.csv`).
        let catalog_specs: &[(&str, bool)] = &[
            ("read_file", false),
            ("write_file", false),
            ("edit", false),
            ("grep", false),
            ("glob", false),
            ("shell", false),
            ("start", false),
            ("screen", false),
            ("jobs", false),
            ("code_find", false),
            ("code_outline", false),
            ("code_refs", false),
            ("code_map", false),
            ("search_web", false),
            ("read_url", false),
            ("scrape_url", false),
            ("crawl", false),
            ("http_request", false),
            ("browser_open", false),
            ("browser_click", false),
            ("browser_read", false),
            ("browser_show_element", true),
            ("computer_click", false),
            ("computer_snapshot", false),
            ("applescript", false),
            ("shortcuts", false),
            ("desktop_handoff", true),
            ("sandbox_create", false),
            ("sandbox_list", false),
            ("sandbox_start", false),
            ("knowledge_search", false),
            ("knowledge_get", false),
            ("knowledge_put", false),
            ("search", false),
            ("doc_create", false),
            ("doc_read", false),
            ("doc_insert", false),
            ("notebook_create", false),
            ("source_add", false),
            ("show", true),
            ("show_file", true),
            ("show_diff", true),
            ("show_view", true),
            ("render_visual", true),
            ("app", true),
            ("svg_build", false),
            ("svg_export", false),
            ("image_edit", false),
            ("media_control", false),
            ("media_notes", false),
            ("message_user", true),
            ("ask_user", true),
            ("deck_create", false),
            ("deck_render", true),
            ("show_deck", true),
            ("wb_create", false),
            ("wb_place", false),
            ("model_eval", false),
            ("model_render", false),
            ("scene3d_build", false),
            ("spawn_subagent", true),
            ("stop_subagent", false),
            ("send_message", true),
            ("discover_peers", false),
            ("agents_list", false),
            ("agent_put", false),
            ("task_create", false),
            ("task_list", false),
            ("escalate", false),
            ("schedule", false),
            ("remind_me_in", true),
            ("autoresearch_start", false),
            ("experiment_run", false),
            ("meeting_read", false),
            ("brief_search", false),
            ("secret_list", false),
            ("secret_request", true),
            ("decide_many", false),
            ("decide", false),
            ("dreaming_state", false),
            ("load_skill", false),
            ("add_skill", false),
            ("add_mcp_server", false),
            ("plugin_list", false),
            ("env_list", false),
            ("env_request", true),
            ("event_log", false),
            ("share_publish", true),
            ("slack_status", false),
            ("signal_status", false),
            ("trim", false),
            ("pin", false),
        ];
        let catalog: Vec<(ToolSpec, ToolSource)> = catalog_specs
            .iter()
            .map(|&(name, direct)| {
                (
                    ToolSpec {
                        name: name.to_owned(),
                        description: format!("Representative tool specification for `{name}`."),
                        schema: serde_json::json!({
                            "type": "object",
                            "properties": {
                                "target": { "type": "string", "description": "Primary target argument" }
                            }
                        }),
                        risk: Risk::ReadOnly,
                        direct,
                        returns: "str".to_owned(),
                    },
                    ToolSource::Native {
                        version: "test".to_owned(),
                    },
                )
            })
            .collect();

        let plugin_prompts: Vec<(&'static str, String)> = vec![
            ("surface", "Surface rendering guide. ".repeat(40)),
            ("artifact", "Artifact display guide. ".repeat(20)),
            ("app", "Interactive OpenUI apps guide. ".repeat(20)),
            ("document", "Documents and whiteboards guide. ".repeat(15)),
            ("computer", "Desktop and native apps guide. ".repeat(15)),
            ("meeting", "Meetings and briefs guide. ".repeat(12)),
            ("codeindex", "Code index guide. ".repeat(10)),
            ("secrets", "Secrets vault guide. ".repeat(10)),
            ("tasks", "Task board guide. ".repeat(10)),
            ("schedule", "Schedules and routines guide. ".repeat(10)),
            ("environments", "Scoped environments guide. ".repeat(10)),
            ("decks", "Collaborative decks guide. ".repeat(8)),
            ("tools", "MCP and skill setup guide. ".repeat(8)),
            ("roster", "Agent roster guide. ".repeat(8)),
            ("autoresearch", "Autoresearch study guide. ".repeat(8)),
            ("decision", "Local decision model guide. ".repeat(8)),
            ("sandbox", "Isolated sandbox VM guide. ".repeat(8)),
            ("svg_toolkit", "SVG and image editing guide. ".repeat(8)),
            ("knowledge", "Knowledge base guide. ".repeat(6)),
            ("web", "Web search and scraping guide. ".repeat(6)),
            ("slack", "Channel messaging guide. ".repeat(6)),
        ];

        let entries = tools::profiles::list_profile_entries(dir.path()).unwrap();
        assert_eq!(entries.len(), 15, "fresh store must list all 15 built-ins");

        let mut summaries = Vec::with_capacity(entries.len());
        println!(
            "\n| Profile | Measured Tokens | Measured Bytes | Included Groups | On-Request Groups | Skills |"
        );
        println!("|---|---:|---:|---|---|---|");
        for entry in &entries {
            assert!(entry.builtin);
            assert_eq!(entry.source, ProfileSource::Builtin);

            let summary = summarize_profile_entry(
                dir.path(),
                entry,
                &catalog,
                plugin_prompts.clone(),
                true,
                true,
                true,
                model,
            )
            .unwrap();

            assert!(summary.builtin);
            assert_eq!(summary.source, Some(ProfileSource::Builtin));
            assert!(summary.token_size > 0);

            // Independently assemble the exact same ChatRequest and verify exact match.
            let loadout =
                resolve_profiles(std::slice::from_ref(&entry.profile), &[], &[], 0).unwrap();
            let assembled = assemble_profile_request(
                dir.path(),
                &loadout,
                &catalog,
                plugin_prompts.clone(),
                true,
                true,
                true,
                model,
            );
            assert_eq!(
                summary.token_size,
                tokens::estimate(model, &assembled.request),
                "profile `{}` token_size must match assembled ChatRequest",
                summary.name
            );
            assert_eq!(summary.measured_bytes, assembled.measured_bytes);

            let included: Vec<&str> = summary
                .groups
                .iter()
                .filter(|(_, s)| **s == GroupState::Included)
                .map(|(g, _)| g.as_str())
                .collect();
            let on_req: Vec<&str> = summary
                .groups
                .iter()
                .filter(|(_, s)| **s == GroupState::OnRequest)
                .map(|(g, _)| g.as_str())
                .collect();
            let included_col = if included.len() == tools::builtins::CATEGORIES.len() {
                format!("all ({})", included.len())
            } else if included.is_empty() {
                "base only".to_owned()
            } else {
                included.join(", ")
            };
            let on_req_col = if on_req.is_empty() {
                "—".to_owned()
            } else {
                on_req.join(", ")
            };
            let skills_col = if entry.profile.skills == vec!["*".to_owned()] {
                format!("* ({})", summary.skills.len())
            } else if summary.skills.is_empty() {
                "—".to_owned()
            } else {
                summary.skills.join(", ")
            };
            println!(
                "| `{}` | {} | {} | {} | {} | {} |",
                summary.name,
                summary.token_size,
                summary.measured_bytes,
                included_col,
                on_req_col,
                skills_col
            );
            summaries.push(summary);
        }

        let by_name = |n: &str| summaries.iter().find(|s| s.name == n).unwrap();
        assert!(by_name("minimal").token_size < by_name("coding").token_size);
        assert!(by_name("coding").token_size < by_name("everything").token_size);
    }

    #[test]
    fn profile_offers_rpc_accept_and_dismiss_roundtrip() {
        crate::with_test_registry(async {
            use crate::rpc_profiles::ProfilesApiServer as _;

            let dir = crate::test_dir("profiles-offers-rpc");
            let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
            let server = rpc_core::Server::new(rt);
            let (owner_peer, _owner_guard) = rpc_core::RpcPeer::open();
            let mut ext = jsonrpsee::Extensions::new();
            ext.insert(owner_peer);

            // Record one plugin offer and one MCP offer.
            let plugin_prof = Profile {
                name: "from-plugin".into(),
                description: Some("From plugin".into()),
                groups: BTreeMap::from([("files".into(), GroupState::Included)]),
                skills: vec![],
                mcp: vec!["mcp:plugin.demo".into()],
                tools: vec![],
            };
            let mcp_prof = Profile {
                name: "from-mcp".into(),
                description: Some("From MCP".into()),
                groups: BTreeMap::from([("web".into(), GroupState::Included)]),
                skills: vec![],
                mcp: vec!["mcp:demo".into()],
                tools: vec![],
            };
            tools::profiles::record_profile_offer(dir.path(), "plugin:demo", plugin_prof).unwrap();
            tools::profiles::record_profile_offer(dir.path(), "mcp:demo", mcp_prof).unwrap();

            // 1. `profile_offers_list` returns both pending offers; neither profile exists yet.
            let listed = server.profile_offers_list(&ext).await.unwrap();
            assert_eq!(listed.len(), 2);
            assert!(load_profile(dir.path(), "from-plugin").is_err());
            assert!(load_profile(dir.path(), "from-mcp").is_err());

            // 2. `profile_offer_accept` creates the profile and removes that offer.
            let plugin_offer = listed.iter().find(|o| o.source == "plugin:demo").unwrap();
            let accepted = server
                .profile_offer_accept(&ext, plugin_offer.id.clone(), None)
                .await
                .unwrap();
            assert_eq!(accepted.name, "from-plugin");
            assert_eq!(load_profile(dir.path(), "from-plugin").unwrap(), accepted);

            // 2b. `profile_offer_accept` refuses a built-in clash and accepts with a `name` rename.
            let colliding_prof = Profile {
                name: "coding".into(),
                description: Some("Collides with built-in".into()),
                groups: BTreeMap::from([("files".into(), GroupState::Included)]),
                skills: vec![],
                mcp: vec![],
                tools: vec![],
            };
            let tools::OfferRecordOutcome::Created(colliding_offer) =
                tools::profiles::record_profile_offer(dir.path(), "plugin:clash", colliding_prof)
                    .unwrap()
            else {
                panic!("expected colliding offer");
            };
            assert!(
                server
                    .profile_offer_accept(&ext, colliding_offer.id.clone(), None)
                    .await
                    .is_err()
            );
            let renamed = server
                .profile_offer_accept(
                    &ext,
                    colliding_offer.id.clone(),
                    Some("clash-renamed".into()),
                )
                .await
                .unwrap();
            assert_eq!(renamed.name, "clash-renamed");
            assert_eq!(load_profile(dir.path(), "clash-renamed").unwrap(), renamed);

            // 3. `profile_offer_dismiss` removes the other offer and leaves no profile.
            let mcp_offer = listed.iter().find(|o| o.source == "mcp:demo").unwrap();
            server
                .profile_offer_dismiss(&ext, mcp_offer.id.clone())
                .await
                .unwrap();
            assert!(load_profile(dir.path(), "from-mcp").is_err());
            assert!(server.profile_offers_list(&ext).await.unwrap().is_empty());

            // 4. Re-recording the dismissed offer does NOT re-offer it.
            let outcome = tools::profiles::record_profile_offer(
                dir.path(),
                "mcp:demo",
                mcp_offer.profile.clone(),
            )
            .unwrap();
            assert_eq!(outcome, tools::OfferRecordOutcome::AlreadyDismissed);
            assert!(server.profile_offers_list(&ext).await.unwrap().is_empty());
        });
    }

    #[test]
    fn session_effective_tools_rpc_matches_live_session_and_draft() {
        crate::rpc_forward::install_forward_hooks(crate::rpc_forward::ForwardHooks {
            sessions_running: || false,
            expected: |_| None,
            attachment_name: |_| None,
            attachments_dir: |d| d.join("attachments"),
            fetch_attachment: |_, _, _, _| Box::pin(async { Err(anyhow::anyhow!("unused")) }),
            fetch_contact_file: |_, _, _, _, _| Box::pin(async { Ok(None) }),
        });
        crate::with_test_registry(async {
            use crate::rpc_tooling::AgentToolingApiServer as _;
            use tools::{
                CategorySwitchState, DraftToolsInput, SetBuiltinsDisabled, ToolEffectiveReason,
                ToolOverrideKind,
            };

            let dir = crate::test_dir("effective-tools-rpc");
            let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
            let reg = tools::registry::start(&rt).await.unwrap();
            for t in [
                stub("code_find", Risk::ReadOnly, false),
                stub("sandbox_list", Risk::ReadOnly, false),
                stub("plugin_list", Risk::ReadOnly, false),
                stub("add_skill", Risk::Mutating, false),
                stub("load_skill", Risk::ReadOnly, false),
            ] {
                reg.ask(RegisterTool(t)).await.unwrap();
            }

            let agents =
                crate::Agents::spawn(crate::supervisor::bare_agents(rt.clone(), None, false).await);
            agents
                .register(crate::AGENT_ACTOR)
                .expect("register agent actor");

            let server = rpc_core::Server::new(rt.clone());
            let (owner_peer, _owner_guard) = rpc_core::RpcPeer::open();
            let mut ext = jsonrpsee::Extensions::new();
            ext.insert(owner_peer);

            // Create a session and install `coding` profile loadout on it.
            let open = agents
                .ask(crate::CreateSession {
                    options: crate::CreateSessionOptions::default(),
                    peer: None,
                })
                .await
                .unwrap();
            let session = open.session;
            let coding = resolve_profiles(
                &[tools::builtin_profile("coding").unwrap()],
                &[],
                &[],
                1_000,
            )
            .unwrap();
            reg.ask(SetLoadout {
                session,
                loadout: Some(coding),
            })
            .await
            .unwrap();

            // Harness-wide off on `plugins`.
            reg.ask(SetBuiltinsDisabled {
                names: vec!["cat:plugins".into()],
                disabled: true,
            })
            .await
            .unwrap();

            // 1. Category off (`engineering`) + one group on (`shell`).
            server
                .set_session_tool_override(
                    &ext,
                    session,
                    ToolOverrideKind::Category,
                    "engineering".into(),
                    GroupState::Off,
                )
                .await
                .unwrap();
            server
                .set_session_tool_override(
                    &ext,
                    session,
                    ToolOverrideKind::Group,
                    "shell".into(),
                    GroupState::Included,
                )
                .await
                .unwrap();

            let eff = server
                .session_effective_tools(&ext, Some(session), None)
                .await
                .unwrap();
            assert_eq!(eff.session, Some(session));
            assert_eq!(eff.profiles, vec!["coding".to_owned()]);
            assert!(!eff.has_messages);
            assert!(eff.token_size > 0);
            assert!(!eff.token_model.is_empty());

            let eng = eff
                .categories
                .iter()
                .find(|c| c.id == "engineering")
                .unwrap();
            assert_eq!(eng.on_count, 1);
            assert_eq!(eng.switch_state, CategorySwitchState::Mixed);
            let shell = eng.groups.iter().find(|g| g.id == "shell").unwrap();
            assert_eq!(shell.effective_state, GroupState::Included);
            assert_eq!(shell.reason, ToolEffectiveReason::YouOn);
            let files = eng.groups.iter().find(|g| g.id == "files").unwrap();
            assert_eq!(files.effective_state, GroupState::Off);
            assert_eq!(files.reason, ToolEffectiveReason::YouOff);

            let sandbox = eff
                .categories
                .iter()
                .flat_map(|c| c.groups.iter())
                .find(|g| g.id == "sandbox")
                .unwrap();
            assert_eq!(sandbox.effective_state, GroupState::OnRequest);
            assert_eq!(sandbox.reason, ToolEffectiveReason::Profile);
            assert!(eff.tools_on_request >= 1);

            let plugins = eff
                .categories
                .iter()
                .flat_map(|c| c.groups.iter())
                .find(|g| g.id == "plugins")
                .unwrap();
            assert_eq!(plugins.effective_state, GroupState::Off);
            assert_eq!(plugins.reason, ToolEffectiveReason::OffEverywhere);
            assert!(plugins.locked);

            // Prove exact match with what the live session actually gets from `ListTools`.
            let listed = reg.ask(ListTools(Some(session))).await.unwrap();
            assert_eq!(eff.tools_on as usize, listed.len());
            assert!(listed.iter().any(|s| s.name == "shell"));
            assert!(!listed.iter().any(|s| s.name == "read_file"));
            assert!(!listed.iter().any(|s| s.name == "sandbox_list"));
            assert!(!listed.iter().any(|s| s.name == "plugin_list"));

            // 2. Draft preview (`session = None`) resolves the exact same profile + overrides +
            //    harness-wide off via the engine (no client-side stacking).
            let draft_eff = server
                .session_effective_tools(
                    &ext,
                    None,
                    Some(DraftToolsInput {
                        profiles: Some(vec!["coding".into()]),
                        tools_extra: Vec::new(),
                        never: vec!["cat:setup".into()],
                        overrides: vec!["tcat:engineering".into(), "on:cat:shell".into()],
                        unhidden: Vec::new(),
                    }),
                )
                .await
                .unwrap();
            assert_eq!(draft_eff.session, None);
            assert_eq!(draft_eff.profiles, vec!["coding".to_owned()]);
            let draft_shell = draft_eff
                .categories
                .iter()
                .flat_map(|c| c.groups.iter())
                .find(|g| g.id == "shell")
                .unwrap();
            assert_eq!(draft_shell.effective_state, GroupState::Included);
            assert_eq!(draft_shell.reason, ToolEffectiveReason::YouOn);
            let draft_setup = draft_eff
                .categories
                .iter()
                .flat_map(|c| c.groups.iter())
                .find(|g| g.id == "setup")
                .unwrap();
            assert_eq!(draft_setup.effective_state, GroupState::Off);
            assert_eq!(draft_setup.reason, ToolEffectiveReason::OffEverywhere);
            assert!(draft_setup.locked);

            // 3. Reset clears all session overrides.
            server
                .reset_session_tool_overrides(&ext, session)
                .await
                .unwrap();
            let after_reset = server
                .session_effective_tools(&ext, Some(session), None)
                .await
                .unwrap();
            assert_eq!(after_reset.changes_count, 0);
            let listed_after = reg.ask(ListTools(Some(session))).await.unwrap();
            assert_eq!(after_reset.tools_on as usize, listed_after.len());
            assert!(listed_after.iter().any(|s| s.name == "read_file"));
            assert!(listed_after.iter().any(|s| s.name == "shell"));
            assert!(!listed_after.iter().any(|s| s.name == "plugin_list"));
        });
    }
}
