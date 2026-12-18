//! Provider sign-ins off the `Agents` mailbox.
//!
//! Pressing Login must open the browser and bind the loopback listener at once, whatever the
//! supervisor is doing: a `ListModels` waiting on a provider, a long store read, a full read pool.
//! [`SignIns`] holds everything a start needs (the shared [`Auth`], the [`oauth::Logins`] the
//! actor also cancels through, the runtime) and runs on the caller's task. The engine installs
//! one at startup ([`SignIns::install`]); the `login` / `cancel_login` RPCs use it without a trip
//! through the mailbox, and the actor's own [`Login`](crate::Login) handler delegates to it, so
//! a chat-channel `/login` never holds the mailbox either.
//!
//! The completion (`LoginFinished`, the Cursor listing, the Codex catalog) still reaches the
//! actor by message from the login task: it is not the start, and nobody waits on it.

use std::sync::{PoisonError, RwLock};
use std::time::Duration;

use kameo::actor::ActorRef;
use runtime::Runtime;

use super::{Agents, Auth, CodexLoginFinished, KeepCursorListing, cursor_listing};
use crate::LoginFinished;
use crate::store::Store;

/// How long a sign-in start waits for the `oauth_in_tile` row before it uses the last value seen
/// (unset: the system browser). A saturated read pool must never hold a sign-in.
const TILE_SETTING_WAIT: Duration = Duration::from_millis(750);

/// What a provider sign-in needs, cloned off the `Agents` actor (every field is a shared handle).
#[derive(Clone)]
pub(crate) struct SignIns {
    rt: Runtime,
    auth: Auth,
    logins: oauth::Logins,
    store: Store,
    codex_models_url: Option<String>,
    /// Where the login task reports (Cursor listing, Codex catalog); `None` reports nothing there.
    agents: Option<ActorRef<Agents>>,
}

/// The engine's sign-ins, set by `supervisor::start` (tests install and clear their own).
static ENGINE: RwLock<Option<SignIns>> = RwLock::new(None);

impl SignIns {
    pub(crate) fn new(
        rt: Runtime,
        auth: Auth,
        logins: oauth::Logins,
        store: Store,
        codex_models_url: Option<String>,
    ) -> Self {
        Self {
            rt,
            auth,
            logins,
            store,
            codex_models_url,
            agents: None,
        }
    }

    /// Report login completions to `agents`.
    pub(crate) fn with_agents(mut self, agents: ActorRef<Agents>) -> Self {
        self.agents = Some(agents);
        self
    }

    /// Make this the engine's sign-ins ([`Self::engine`]).
    pub(crate) fn install(self) {
        *ENGINE.write().unwrap_or_else(PoisonError::into_inner) = Some(self);
    }

    /// Remove the installed sign-ins (tests).
    #[cfg(test)]
    pub(crate) fn uninstall() {
        *ENGINE.write().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The engine's sign-ins; `None` before `supervisor::start` ran.
    pub(crate) fn engine() -> Option<SignIns> {
        ENGINE
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// End `provider`'s waiting sign-in, if any; its listener is closed when this returns.
    pub(crate) async fn cancel(&self, provider: &str) -> bool {
        let waiting = self.logins.cancel(provider).await;
        if waiting {
            tracing::info!("login {provider}: cancelled");
        }
        waiting
    }

    /// Start a sign-in of `provider` (a kind or an account instance's name): cancel one still
    /// waiting, bind the callback, open the authorize URL (system browser or tile) and return it.
    /// Ends with a `LoginFinished` event.
    pub(crate) async fn start(&self, provider: String) -> Result<String, String> {
        let p = self.auth.login_provider(&provider)?;
        // Connect pressed again (the browser opened the wrong profile, say): the waiting
        // sign-in ends and its listener closes before the new one binds the same port.
        self.logins.cancel(&provider).await;
        let (url, finish) = self.auth.oauth.login(&p).await?;
        tracing::info!("login {provider}: callback bound, opening the authorize page");
        // The browser's session decides which account signs in: once a kind has
        // accounts, the default browser would finish at once with whichever is signed
        // in there, so the URL is only returned (to open in a private window).
        let kind = self
            .auth
            .instance(&provider)
            .map_or(provider.as_str(), |k| &k.ns)
            .to_owned();
        let open = self.auth.instances_of(&kind).is_empty();
        let cursor = kind == "cursor";
        let openai = kind == "openai";
        let auth = self.auth.clone();
        let oauth_store = self.auth.oauth.clone();
        let codex_url = self.codex_models_url.clone();
        // The one place the URL opens: the system browser, or the browser tile.
        let finish = oauth::begin(
            oauth::Start {
                label: &provider,
                url: &url,
                open,
            },
            finish,
        )
        .await;
        let me = self.agents.clone();
        let rt = self.rt.clone();
        let name = provider.clone();
        self.logins.spawn(provider, finish, move |done| async move {
            let provider = name;
            let error = done.err();
            match &error {
                Some(e) => tracing::warn!("login {provider}: {e}"),
                None => tracing::info!("login {provider}: ok"),
            }
            // Listed here, off the mailbox, and kept before the event, so a Settings refetch
            // on it sees the count.
            if cursor
                && error.is_none()
                && let Some(me) = &me
            {
                match cursor_listing(&auth, &provider).await {
                    Ok(models) => {
                        let _ = me
                            .ask(KeepCursorListing {
                                name: provider.clone(),
                                models,
                            })
                            .await;
                    }
                    Err(e) => tracing::warn!("{e}"),
                }
            }
            // ChatGPT login: fetch the account's live Codex models off the mailbox
            // and reconcile `agent.model` BEFORE publishing `LoginFinished`, so
            // onboarding and pickers immediately see the working default and catalog.
            if openai
                && error.is_none()
                && let Some(me) = &me
            {
                let models = match codex_url {
                    Some(base_url) => match oauth_store.access(&p).await {
                        Ok(t) => {
                            let http = reqwest::Client::new();
                            match crate::codex_models::fetch_models(
                                &http,
                                &base_url,
                                &t.access_token,
                                t.account_id.as_deref(),
                            )
                            .await
                            {
                                Ok(m) => Some(m),
                                Err(e) => {
                                    tracing::warn!(provider = %provider, "codex models: {e}");
                                    None
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(provider = %provider, "codex models token: {e}");
                            None
                        }
                    },
                    None => None,
                };
                let _ = me
                    .ask(CodexLoginFinished {
                        provider: provider.clone(),
                        models,
                    })
                    .await;
            }
            rt.publish(LoginFinished { provider, error }).await;
        });
        Ok(url)
    }

    /// `oauth_in_tile` for a flow starting now, without the `Agents` mailbox and within
    /// [`TILE_SETTING_WAIT`].
    pub(crate) async fn tile_wanted(&self) -> bool {
        self.store.oauth_in_tile_within(TILE_SETTING_WAIT).await
    }
}

/// Whether harness-started OAuth flows open in theuth's browser tile (`oauth_in_tile`), read for
/// the engine's `oauth::TileHost` without the `Agents` mailbox: `false` before the engine started.
pub async fn oauth_tile_wanted() -> bool {
    match SignIns::engine() {
        Some(s) => s.tile_wanted().await,
        None => false,
    }
}
