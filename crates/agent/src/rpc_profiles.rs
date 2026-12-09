//! 245: Profiles engine RPC methods (`profiles_list`, `profile_put`, `profile_delete`,
//! `session_loadout`, `session_restart_with_profiles`).

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, ask, failed};
use runtime::SessionId;
use tools::{ListPrompts, ListToolCatalog, Profile, REGISTRY_ACTOR, ToolRegistry};

use crate::profiles::{
    self, ProfileMeasureResult, ProfileSummary, RestartWithProfilesResult, SessionLoadoutInfo,
    measure_profile_vs_everything, summarize_profile,
};
use crate::supervisor::{Agents, GetProfileMeasureConfig, GetSessionLoadout, RestartWithProfiles};

/// Profiles engine RPC methods owned by the `agent` plugin.
#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait ProfilesApi {
    /// List every saved tool profile with its resolved group states, prompt sections,
    /// narrowed skills, and token size MEASURED from an actually assembled request.
    #[method(name = "profiles_list", with_extensions)]
    async fn profiles_list(&self) -> RpcResult<Vec<ProfileSummary>>;
    /// Measure an unsaved tool profile against `Everything` using the same assembled-request
    /// path as `profiles_list` and `profile_draft` (writes nothing to disk).
    #[method(name = "profile_measure", with_extensions)]
    async fn profile_measure(&self, profile: Profile) -> RpcResult<ProfileMeasureResult>;
    /// Create or update `<data_dir>/profiles/<name>.yaml` and return the normalized profile.
    #[method(name = "profile_put", with_extensions)]
    async fn profile_put(&self, profile: Profile) -> RpcResult<Profile>;
    /// Delete `<data_dir>/profiles/<name>.yaml`.
    #[method(name = "profile_delete", with_extensions)]
    async fn profile_delete(&self, name: String) -> RpcResult<()>;
    /// Inspect a session's effective frozen loadout plus its logged on-request group loads
    /// (with timestamps).
    #[method(name = "session_loadout", with_extensions)]
    async fn session_loadout(&self, session: SessionId) -> RpcResult<SessionLoadoutInfo>;
    /// End the current session and start a fresh one with the given profile list.
    /// Refused on root `theuth` desks and owner chats (which always resolve to Everything).
    #[method(name = "session_restart_with_profiles", with_extensions)]
    async fn session_restart_with_profiles(
        &self,
        session: SessionId,
        profiles: Vec<String>,
        tools_extra: Option<Vec<String>>,
        never: Option<Vec<String>>,
    ) -> RpcResult<RestartWithProfilesResult>;
}

#[async_trait]
impl ProfilesApiServer for Server {
    async fn profiles_list(&self, ext: &Extensions) -> RpcResult<Vec<ProfileSummary>> {
        rpc_core::owner(ext)?;
        let saved = tools::profiles::list_profiles(&self.rt.data_dir).map_err(failed)?;
        let catalog = ask::<ToolRegistry, _>(REGISTRY_ACTOR, ListToolCatalog).await?;
        let plugin_prompts = ask::<ToolRegistry, _>(REGISTRY_ACTOR, ListPrompts).await?;
        let cfg = ask::<Agents, _>(crate::AGENT_ACTOR, GetProfileMeasureConfig).await?;
        let mut out = Vec::with_capacity(saved.len());
        for p in &saved {
            let summary = summarize_profile(
                &self.rt.data_dir,
                p,
                &catalog,
                plugin_prompts.clone(),
                cfg.runtime_only,
                cfg.status_tool,
                cfg.has_pool,
                &cfg.model,
            )
            .map_err(failed)?;
            out.push(summary);
        }
        Ok(out)
    }

    async fn profile_measure(
        &self,
        ext: &Extensions,
        profile: Profile,
    ) -> RpcResult<ProfileMeasureResult> {
        rpc_core::owner(ext)?;
        let catalog = ask::<ToolRegistry, _>(REGISTRY_ACTOR, ListToolCatalog).await?;
        let plugin_prompts = ask::<ToolRegistry, _>(REGISTRY_ACTOR, ListPrompts).await?;
        let cfg = ask::<Agents, _>(crate::AGENT_ACTOR, GetProfileMeasureConfig).await?;
        measure_profile_vs_everything(
            &self.rt.data_dir,
            &profile,
            &catalog,
            plugin_prompts,
            cfg.runtime_only,
            cfg.status_tool,
            cfg.has_pool,
            &cfg.model,
        )
        .map(crate::profiles::MeasuredProfile::into_measure_result)
        .map_err(failed)
    }

    async fn profile_put(&self, ext: &Extensions, profile: Profile) -> RpcResult<Profile> {
        rpc_core::owner(ext)?;
        tools::profiles::put_profile(&self.rt.data_dir, profile).map_err(failed)
    }

    async fn profile_delete(&self, ext: &Extensions, name: String) -> RpcResult<()> {
        rpc_core::owner(ext)?;
        tools::profiles::delete_profile(&self.rt.data_dir, &name).map_err(failed)
    }

    async fn session_loadout(
        &self,
        ext: &Extensions,
        session: SessionId,
    ) -> RpcResult<SessionLoadoutInfo> {
        rpc_core::owner(ext)?;
        ask::<Agents, _>(crate::AGENT_ACTOR, GetSessionLoadout { session }).await
    }

    async fn session_restart_with_profiles(
        &self,
        ext: &Extensions,
        session: SessionId,
        profiles: Vec<String>,
        tools_extra: Option<Vec<String>>,
        never: Option<Vec<String>>,
    ) -> RpcResult<RestartWithProfilesResult> {
        rpc_core::owner(ext)?;
        let _ = profiles::LOAD_GROUP_NAME;
        ask::<Agents, _>(
            crate::AGENT_ACTOR,
            RestartWithProfiles {
                session,
                profiles,
                tools_extra: tools_extra.unwrap_or_default(),
                never: never.unwrap_or_default(),
            },
        )
        .await
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(ProfilesApiServer::into_rpc(server), rpc_descriptors())
        .expect("agent profiles RPC descriptors")
}
