//! The m365 RPC methods (CONTRACT.md §4, §7): the desktop's answer to an `m365.token-request`,
//! the sign-in item's "Show sign-in window" action, the explicit-sign-in reset (fix plan F5) and
//! Settings › Integrations › Microsoft 365 (design 255 §8): status, sign-in method, write access,
//! "Always ask before anything is sent as me", and the direct sign-in's Sign in / Sign out.
//! Owner connections only. The answer's token goes to the waiting [`crate::host`] request and
//! nowhere else; it is never logged.
//!
//! Settings are written with [`runtime::write_config_value`] (one key, the rest of config.yaml
//! byte-for-byte) and applied live: the backend through [`crate::set_backend`] (the client is
//! swapped; calls in flight finish on the old one), write access through
//! [`crate::tools::apply_writes`] (registers or unregisters the write tools), the always-ask
//! switch through [`crate::tools::set_send_always_ask`] (the registry's harness-wide
//! `tools.always_ask`). Nothing here starts a sign-in except
//! [`M365ApiServer::m365_direct_signin`], which only the user's button calls.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use kameo::actor::ActorRef;
use rpc_core::{Server, failed, owner};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::backend::{BackendKind, BackendStatus};
use crate::wire::{M365TokenAnswer, M365TokenRequestId};

/// `m365_status` (and every setter's answer): the engine's Microsoft 365 settings as config.yaml
/// has them, and the running backend's sign-in. Never carries a token.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct M365Settings {
    /// The m365 plugin runs on this engine. `false`: `m365.enabled: false` (or the plugin did not
    /// start); the settings below are still saved but nothing applies them until it runs.
    pub running: bool,
    /// `m365.backend`: how the tools sign in.
    pub backend: BackendKind,
    /// `m365.writes`: the write tools are registered.
    pub writes: bool,
    /// `m365.always_ask_sends`: the send-type m365 tools (`crate::tools::SEND_TOOLS`) are in
    /// `tools.always_ask`.
    pub always_ask_sends: bool,
    /// The installed backend's sign-in, with the latched failure (fix plan F5) when there is one.
    /// `None` while the plugin is not running.
    pub account: Option<BackendStatus>,
    /// A direct sign-in started from Settings waits for the browser (on the engine's host).
    pub signing_in: bool,
    /// Why the last direct sign-in from Settings failed, for the user; cleared by the next one.
    pub signin_error: Option<String>,
}

/// Microsoft 365 RPC methods owned by the `m365` plugin.
#[rpc_core_macros::rpc_descriptors(owner = "m365", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait M365Api {
    /// The desktop's answer to an `m365.token-request` event: `{kind: "claimed", client}` binds
    /// the request to this connection (the first claim wins, later ones answer `false`);
    /// `{kind: "token", token, expires_at_ms, origin}` or `{kind: "failed", error, message}`
    /// resolves it (from the claimer, or from anyone while unclaimed). `true` while the request
    /// was pending and the answer was taken. Owner connections only.
    #[method(name = "m365_token_answer", with_extensions)]
    async fn m365_token_answer(
        &self,
        id: M365TokenRequestId,
        answer: M365TokenAnswer,
    ) -> RpcResult<bool>;
    /// The "Show sign-in window" action of the "Sign in to Microsoft 365" Attention item:
    /// publishes `m365.signin-show` for `machine` (the desktop raises and focuses its sign-in
    /// window). Always `true`. Owner connections only.
    #[method(name = "m365_signin_show", with_extensions)]
    async fn m365_signin_show(&self, machine: Option<String>) -> RpcResult<bool>;
    /// The user signed in explicitly (the desktop's Settings › Sign in, Switch account, the Inbox
    /// action; fix plan F5): lift the engine's sign-in latch and publish `m365.signed-in`.
    /// Always `true`. Owner connections only.
    #[method(name = "m365_signin_reset", with_extensions)]
    async fn m365_signin_reset(&self) -> RpcResult<bool>;
    /// Settings › Integrations › Microsoft 365: the saved settings and the installed backend's
    /// sign-in (backend-neutral, with the latched failure). Owner connections only.
    #[method(name = "m365_status", with_extensions)]
    async fn m365_status(&self) -> RpcResult<M365Settings>;
    /// Save `m365.backend` and switch the running client to it at once (the latch is cleared;
    /// calls in flight finish on the old backend). Starts no sign-in. Owner connections only.
    #[method(name = "m365_backend_set", with_extensions)]
    async fn m365_backend_set(&self, backend: BackendKind) -> RpcResult<M365Settings>;
    /// Save `m365.writes` and register (or unregister) the write tools at once. With the direct
    /// backend the next sign-in asks for the write scopes. Owner connections only.
    #[method(name = "m365_writes_set", with_extensions)]
    async fn m365_writes_set(&self, on: bool) -> RpcResult<M365Settings>;
    /// Save `m365.always_ask_sends`: on puts the send-type m365 tools into `tools.always_ask`
    /// (they ask even with approvals off), off takes them out. Owner connections only.
    #[method(name = "m365_always_ask_sends_set", with_extensions)]
    async fn m365_always_ask_sends_set(&self, on: bool) -> RpcResult<M365Settings>;
    /// The user's "Sign in" for the direct backend: opens Microsoft's sign-in page in the system
    /// browser on the engine's host (authorization code + PKCE, loopback redirect) and answers at
    /// once with `signing_in: true`; `m365_status` shows the outcome. A second press replaces a
    /// waiting sign-in. The only way a direct sign-in starts. Owner connections only.
    #[method(name = "m365_direct_signin", with_extensions)]
    async fn m365_direct_signin(&self) -> RpcResult<M365Settings>;
    /// The direct backend's "Sign out": forget its refresh token (vault) and cached tokens.
    /// Owner connections only.
    #[method(name = "m365_direct_signout", with_extensions)]
    async fn m365_direct_signout(&self) -> RpcResult<M365Settings>;
}

/// The direct sign-in started from Settings: a generation per press, so only the newest press's
/// outcome is shown (a newer [`crate::direct_sign_in`] cancels an older one).
struct Signin {
    /// Generation of the press that is waiting; `0`: none.
    waiting: u64,
    /// The last press's failure, for the user.
    error: Option<String>,
}

static SIGNIN: Mutex<Signin> = Mutex::new(Signin {
    waiting: 0,
    error: None,
});
static SIGNIN_GEN: AtomicU64 = AtomicU64::new(0);

fn signin() -> std::sync::MutexGuard<'static, Signin> {
    SIGNIN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn yaml_bool(on: bool) -> &'static str {
    if on { "true" } else { "false" }
}

/// The engine's tool registry, or why it cannot be changed now.
fn registry() -> RpcResult<ActorRef<::tools::ToolRegistry>> {
    ActorRef::<::tools::ToolRegistry>::lookup(::tools::REGISTRY_ACTOR)
        .ok()
        .flatten()
        .ok_or_else(|| failed("the tool registry is not running"))
}

impl M365Settings {
    /// The settings as the running plugin holds them (`m365::config`), else as config.yaml had
    /// them at start; plus the installed backend's status and the Settings sign-in state.
    async fn read(rt: &runtime::Runtime) -> Self {
        let running = crate::config();
        let is_running = running.is_some();
        let cfg =
            running.unwrap_or_else(|| rt.section::<crate::M365Config>("m365").unwrap_or_default());
        let account = crate::status().await;
        let (signing_in, signin_error) = {
            let s = signin();
            (s.waiting != 0, s.error.clone())
        };
        Self {
            running: is_running,
            backend: cfg.backend,
            writes: cfg.writes,
            always_ask_sends: cfg.always_ask_sends,
            account,
            signing_in,
            signin_error,
        }
    }
}

/// Write `m365.<key>: <value>` into the engine's config.yaml.
fn save(rt: &runtime::Runtime, key: &str, value: &str) -> RpcResult<()> {
    let path = rt.data_dir.join("config.yaml");
    runtime::write_config_value(&path, "m365", key, value)
        .map_err(|e| failed(format!("config.yaml: {e}")))
}

#[async_trait]
impl M365ApiServer for Server {
    async fn m365_token_answer(
        &self,
        ext: &Extensions,
        id: M365TokenRequestId,
        answer: M365TokenAnswer,
    ) -> RpcResult<bool> {
        let peer = owner(ext)?;
        let by = format!("conn:{}", peer.id());
        Ok(crate::host::answer(&self.rt, id, answer, &by))
    }

    async fn m365_signin_show(&self, ext: &Extensions, machine: Option<String>) -> RpcResult<bool> {
        owner(ext)?;
        tracing::info!(target: "m365", machine = machine.as_deref().unwrap_or("any"), "owner asked to show the sign-in window");
        self.rt
            .publish(crate::wire::M365SigninShow { machine })
            .await;
        Ok(true)
    }

    async fn m365_signin_reset(&self, ext: &Extensions) -> RpcResult<bool> {
        owner(ext)?;
        tracing::info!(target: "m365", "explicit sign-in: lifting the sign-in latch");
        crate::host::signin_reset(&self.rt).await;
        Ok(true)
    }

    async fn m365_status(&self, ext: &Extensions) -> RpcResult<M365Settings> {
        owner(ext)?;
        Ok(M365Settings::read(&self.rt).await)
    }

    async fn m365_backend_set(
        &self,
        ext: &Extensions,
        backend: BackendKind,
    ) -> RpcResult<M365Settings> {
        owner(ext)?;
        let value = backend.as_str();
        save(&self.rt, "backend", value)?;
        tracing::info!(target: "m365", backend = value, "Microsoft 365 sign-in method changed");
        // `None`: the plugin is not running; the saved value applies at its next start.
        let _ = crate::set_backend(backend).await;
        Ok(M365Settings::read(&self.rt).await)
    }

    async fn m365_writes_set(&self, ext: &Extensions, on: bool) -> RpcResult<M365Settings> {
        owner(ext)?;
        // A running plugin applies it first (turning writes on puts the send tools into
        // always-ask before registering them, fail closed); an error leaves config.yaml as it was.
        if let Some(cfg) = crate::config() {
            let reg = registry()?;
            crate::tools::apply_writes(&reg, on, cfg.always_ask_sends)
                .await
                .map_err(|e| failed(format!("{e:#}")))?;
        }
        save(&self.rt, "writes", yaml_bool(on))?;
        crate::set_writes(on);
        tracing::info!(target: "m365", on, "Microsoft 365 write access changed");
        Ok(M365Settings::read(&self.rt).await)
    }

    async fn m365_always_ask_sends_set(
        &self,
        ext: &Extensions,
        on: bool,
    ) -> RpcResult<M365Settings> {
        owner(ext)?;
        // The registry persists `tools.always_ask` first: if it cannot, the switch stays as it was.
        let reg = registry()?;
        crate::tools::set_send_always_ask(&reg, on)
            .await
            .map_err(|e| failed(format!("{e:#}")))?;
        save(&self.rt, "always_ask_sends", yaml_bool(on))?;
        crate::update_config(|c| c.always_ask_sends = on);
        tracing::info!(target: "m365", on, "Microsoft 365 always-ask for sends changed");
        Ok(M365Settings::read(&self.rt).await)
    }

    async fn m365_direct_signin(&self, ext: &Extensions) -> RpcResult<M365Settings> {
        owner(ext)?;
        if crate::config().is_none() {
            return Err(failed(
                "Microsoft 365 tools are off on this machine (m365.enabled is false)",
            ));
        }
        let generation = SIGNIN_GEN.fetch_add(1, Ordering::Relaxed) + 1;
        {
            let mut s = signin();
            s.waiting = generation;
            s.error = None;
        }
        tracing::info!(target: "m365", "owner started a direct sign-in");
        tokio::spawn(async move {
            let outcome = crate::direct_sign_in().await;
            let mut s = signin();
            // A newer press replaced this one: its outcome is the one shown.
            if s.waiting != generation {
                return;
            }
            s.waiting = 0;
            match outcome {
                Ok(_) => tracing::info!(target: "m365", "direct sign-in finished"),
                Err(e) => {
                    let why = e.user_message();
                    tracing::warn!(target: "m365", error = %why, "direct sign-in failed");
                    s.error = Some(why);
                }
            }
        });
        Ok(M365Settings::read(&self.rt).await)
    }

    async fn m365_direct_signout(&self, ext: &Extensions) -> RpcResult<M365Settings> {
        owner(ext)?;
        crate::direct_sign_out()
            .await
            .map_err(|e| failed(e.user_message()))?;
        {
            let mut s = signin();
            s.waiting = 0;
            s.error = None;
        }
        tracing::info!(target: "m365", "owner signed out of the direct sign-in");
        Ok(M365Settings::read(&self.rt).await)
    }
}

/// Build this plugin's RPC module.
#[must_use]
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(M365ApiServer::into_rpc(server), rpc_descriptors())
        .expect("m365 RPC descriptors")
}

#[cfg(test)]
mod tests {
    use figment::providers::Format as _;

    use super::*;

    /// What the setters write must read back as the config the plugin starts with.
    #[test]
    fn written_settings_read_back_as_the_m365_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, "# mine\nm365:\n  signin_wait_secs: 30\n").unwrap();
        for (key, value) in [
            ("backend", BackendKind::Direct.as_str()),
            ("writes", yaml_bool(true)),
            ("always_ask_sends", yaml_bool(false)),
        ] {
            runtime::write_config_value(&path, "m365", key, value).unwrap();
        }
        let cfg: crate::M365Config =
            figment::Figment::from(figment::providers::Yaml::file_exact(&path))
                .extract_inner("m365")
                .unwrap();
        assert!(matches!(cfg.backend, BackendKind::Direct));
        assert!(cfg.writes);
        assert!(!cfg.always_ask_sends);
        assert_eq!(cfg.signin_wait_secs, Some(30));
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .starts_with("# mine\n")
        );
    }
}
