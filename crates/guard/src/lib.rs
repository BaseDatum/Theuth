//! OS-level sandboxing (`nono` + direct macOS Seatbelt / Linux mountns) and per-session
//! filtering proxy + exact-host TCP relays for guarded environments (design doc 232 §7,
//! §17.2, §20.3, §23.3).
//!
//! - [`policy`]: JSON policy file written `0600` to `<config_dir>` and unlinked on apply.
//! - [`presets`]: built-in filesystem grant presets (`toolchain-caches`, §17.2 B1).
//! - [`compile`]: compiles [`policy::GuardPolicy`] / [`tools::spawn_wrap::GuardProfile`]
//!   into a [`compile::CompiledPolicy`] (`nono::CapabilitySet` for `strict`, Seatbelt/mountns
//!   + diagnostics for `open`/`standard`).
//! - [`seatbelt`]: direct macOS Seatbelt allow-default profile generator & `sandbox_init` FFI
//!   for `open` and `standard` fences (§20.3).
//! - [`linux_ns`]: Linux unprivileged user+mount namespace `deny_paths` masking + `$HOME`
//!   siblings Landlock fallback (§20.3).
//! - [`exec`]: `t guard-exec --policy <file> -- <cmd...>` trampoline.
//! - [`rules`]: host rule evaluator delegating matching to [`access_rules`], preserving
//!   guard's DNS-rebinding/resolved-IP layer, relay target extraction, and direct-allow logic.
//! - [`proxy`]: per-session tokio HTTP CONNECT / plain HTTP forward / SOCKS5 proxy
//!   with in-proxy DNS resolution, DNS-rebinding checks, and `upstream_proxy` chaining (B7).
//! - [`relay`]: per-session loopback TCP relays (`127.0.0.1:N` → exact `host:port`) with
//!   per-connection DNS + `access-rules` re-checks (§23.3).
//! - [`shell_state`]: `bash -c` preamble/epilogue persisting `cwd` and exported vars.
//! - [`wrap`]: [`wrap::GuardSpawnWrap`] implementing [`tools::spawn_wrap::SpawnWrap`]
//!   (`proxy_url`, `relays`, per-fence proxy/relay lifecycle, and `HISTFILE=/dev/null`).

// `compile`, `linux_ns` and `seatbelt` build the OS sandbox on `nono`, which is Unix-only; the wrap,
// proxy, relays and [`GuardPlugin`] build everywhere (Windows refuses `guard: sandboxed`, fail closed).
#[cfg(unix)]
pub mod compile;
pub mod exec;
#[cfg(unix)]
pub mod linux_ns;
pub mod policy;
pub mod portable;
pub mod presets;
pub mod proxy;
pub mod relay;
pub mod rules;
#[cfg(unix)]
pub mod seatbelt;
pub mod shell_state;
pub mod wrap;

use std::sync::Arc;

#[cfg(unix)]
pub use compile::{CompiledPolicy, GitWorktreeDirs, compile_policy, compile_profile};
pub use exec::ALLOW_WEAK_NET_ENV;
#[cfg(unix)]
pub use linux_ns::{LinuxMaskPlan, build_linux_mask_plan, compute_home_siblings_minus_denies};
pub use policy::{CA_BUNDLE_ENV_VARS, DirectAllow, GuardPolicy, POLICY_VERSION};
pub use presets::{PRESET_TOOLCHAIN_CACHES, PresetGrant, expand_preset};
pub use proxy::{HostResolver, ProxyDenial, SessionProxy, UpstreamProxy};
pub use relay::{SessionRelays, relay_env_var_name};
pub use rules::{
    Decision, DirectRuleCandidates, Fence, HostEvalResult, HostRule, HostRuleSet, RelayTarget,
    RuleParseError,
};
#[cfg(unix)]
pub use seatbelt::generate_permissive_seatbelt_profile;
pub use wrap::{DNS_REFRESH_INTERVAL, GuardSpawnWrap};

/// Install [`GuardSpawnWrap`] as the global [`tools::spawn_wrap::SpawnWrap`] hook.
pub fn install() {
    tools::spawn_wrap::install_spawn_wrap(Arc::new(GuardSpawnWrap::new()));
}

/// Plugin that installs [`GuardSpawnWrap`] on startup and tears down all session
/// proxies and relays when the runtime shuts down.
pub struct GuardPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for GuardPlugin {
    fn name(&self) -> &'static str {
        "guard"
    }

    async fn start(self: Box<Self>, rt: &runtime::Runtime) -> anyhow::Result<()> {
        let wrap = Arc::new(GuardSpawnWrap::new());
        tools::spawn_wrap::install_spawn_wrap(wrap.clone());
        let shutdown = rt.shutdown.clone();
        tokio::spawn(async move {
            shutdown.cancelled().await;
            wrap.clear_all().await;
        });
        Ok(())
    }
}
