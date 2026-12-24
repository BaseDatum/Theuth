//! Providers, accounts, catalog/model listings, logins and the genai client.
//
// Moved verbatim out of `supervisor.rs` (design 01 §2.3); only this header
// and the `use super::*;` line are new.

use super::*;

#[cfg(not(target_os = "ios"))]
impl Message<ListAwsProfiles> for Agents {
    type Reply = Result<AwsProfiles, String>;

    async fn handle(
        &mut self,
        _: ListAwsProfiles,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        AwsProfiles::load(self.auth.aws_profile()).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetAwsProfile> for Agents {
    type Reply = Result<AwsProfiles, String>;

    async fn handle(
        &mut self,
        m: SetAwsProfile,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut profiles = AwsProfiles::load(self.auth.aws_profile()).await?;
        profiles.select(m.profile)?;
        // JSON strings are YAML scalars too: profile names must never become config syntax.
        let value = serde_json::to_string(&profiles.selected).map_err(|e| e.to_string())?;
        runtime::write_config_value(
            &self.rt.data_dir.join("config.yaml"),
            "agent",
            "aws_profile",
            &value,
        )
        .map_err(|e| format!("config.yaml: {e}"))?;
        *self.auth.aws_profile.write() = profiles.selected.clone();
        Ok(profiles)
    }
}

impl Message<ListModels> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<ModelInfo>>;

    /// The catalog part from memory; Cursor's live listings (a network call per account) off
    /// the mailbox, so a slow listing never holds the supervisor (a sign-in, a turn) behind it.
    async fn handle(&mut self, _: ListModels, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let mut out: Vec<ModelInfo> = self
            .listed_providers()
            .into_iter()
            .flat_map(|p| {
                let local = self.provider_local(&p.id);
                if self.uses_codex_backend(&p.id) {
                    if let Some(listed) = self.codex_models.get(&p.id) {
                        let visible: Vec<ModelInfo> = listed
                            .iter()
                            .filter(|m| m.visible())
                            .map(|m| m.to_model_info(&self.catalog, &p.id))
                            .collect();
                        if !visible.is_empty() {
                            return visible;
                        }
                    }
                    let tier = crate::codex_models::CodexPlanTier::from_raw(
                        self.codex_plan_type(&p.id).as_deref(),
                    );
                    let filtered: Vec<ModelInfo> = p
                        .models
                        .values()
                        .filter(|m| crate::codex_models::fallback_codex_visible(tier, &m.id))
                        .map(|m| ModelInfo {
                            local,
                            ..ModelInfo::new(&p.id, m)
                        })
                        .collect();
                    if !filtered.is_empty() {
                        return filtered;
                    }
                }
                p.models
                    .values()
                    .filter(|m| !go_free(&p.id, &m.id))
                    .map(|m| ModelInfo {
                        local,
                        ..ModelInfo::new(&p.id, m)
                    })
                    .collect()
            })
            .collect();
        // Cursor is not in models.dev: ask the backend what each account may use
        // (the `cursor` login, then its account instances); a failed listing keeps
        // the account's last one.
        let cursors: Vec<String> = std::iter::once("cursor".to_owned())
            .chain(self.auth.instances_of("cursor"))
            .filter(|n| self.auth.login(n))
            .collect();
        let cached: HashMap<String, Vec<cursor::Model>> = cursors
            .iter()
            .filter_map(|n| Some((n.clone(), self.cursor_models.get(n)?.clone())))
            .collect();
        let (auth, catalog, me) = (
            self.auth.clone(),
            self.catalog.clone(),
            ctx.actor_ref().clone(),
        );
        ctx.spawn(async move {
            for name in cursors {
                let models = match cursor_listing(&auth, &name).await {
                    Ok(models) => {
                        // Queued before the reply, so the next ask sees the cache.
                        let _ = me
                            .tell(KeepCursorListing {
                                name: name.clone(),
                                models: models.clone(),
                            })
                            .await;
                        models
                    }
                    Err(e) => {
                        tracing::warn!("{e}");
                        cached.get(&name).cloned().unwrap_or_default()
                    }
                };
                out.extend(
                    models
                        .into_iter()
                        .map(|m| cursor_model_info(&catalog, m, &name)),
                );
            }
            out.sort_by(|a, b| (&a.provider, &a.id).cmp(&(&b.provider, &b.id)));
            out
        })
    }
}

/// One Cursor account's live model listing: a network call, so made off the mailbox
/// (`ListModels`, a Cursor sign-in) and kept with [`KeepCursorListing`].
pub(crate) async fn cursor_listing(auth: &Auth, name: &str) -> Result<Vec<cursor::Model>, String> {
    let p = auth.login_provider(name)?;
    let t = auth.oauth.access(&p).await?;
    crate::backend::cursor_models(&t.access_token)
        .await
        .map_err(|e| format!("{name} models: {e}"))
}

/// `ask`/`tell` (internal): keep Cursor account `name`'s live listing, fetched off the
/// mailbox, so Settings counts it and the picker falls back to it.
pub(crate) struct KeepCursorListing {
    pub(crate) name: String,
    pub(crate) models: Vec<cursor::Model>,
}

impl Message<KeepCursorListing> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: KeepCursorListing, _: &mut Context<Self, ()>) {
        keep_cursor_listing(&mut self.cursor_models, &m.name, m.models);
    }
}

/// `ask` (internal): ChatGPT OAuth account `provider` signed in; cache any fetched
/// live Codex models and reconcile the session default (`agent.model`) if this is
/// the first configured provider or the existing default cannot run on this account.
pub(crate) struct CodexLoginFinished {
    pub(crate) provider: String,
    pub(crate) models: Option<Vec<crate::codex_models::CodexModel>>,
}

impl Message<CodexLoginFinished> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: CodexLoginFinished, _: &mut Context<Self, ()>) {
        if let Some(models) = m.models {
            keep_codex_listing(&mut self.codex_models, &m.provider, models);
        }
        self.reconcile_codex_default(&m.provider).await;
    }
}

/// `tell` (internal): background Codex `/models` refresh returned for `provider`;
/// cache the listing and migrate a stale unusable default if needed.
pub(crate) struct ApplyCodexModels {
    pub(crate) provider: String,
    pub(crate) models: Vec<crate::codex_models::CodexModel>,
}

impl Message<ApplyCodexModels> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: ApplyCodexModels, _: &mut Context<Self, ()>) {
        keep_codex_listing(&mut self.codex_models, &m.provider, m.models);
        self.reconcile_codex_default(&m.provider).await;
    }
}

/// `tell` (internal): once at engine boot, reconcile any existing ChatGPT login
/// offline and kick off a non-blocking live `/codex/models` refresh.
pub(crate) struct BootCodexCheck;

impl Message<BootCodexCheck> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: BootCodexCheck, ctx: &mut Context<Self, ()>) {
        self.check_codex_providers(Some(ctx.actor_ref().clone()))
            .await;
    }
}

impl Message<SetModel> for Agents {
    type Reply = Result<ModelInfo, String>;

    async fn handle(
        &mut self,
        m: SetModel,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<ModelInfo, String> {
        self.set_model(m).await
    }
}

impl Message<crate::GetInfoDefaults> for Agents {
    type Reply = Result<crate::InfoDefaults, String>;

    /// 176 E3: the fields the per-field `Get*` handlers answer, read alike.
    async fn handle(
        &mut self,
        _: crate::GetInfoDefaults,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(crate::InfoDefaults {
            default_model: self.default_model.clone(),
            default_effort: self.default_effort.clone(),
            favorite_models: self.favorite_models.clone(),
            compact_style: *self.compact_style.read().unwrap_or_else(|p| p.into_inner()),
            subagent_timeout_secs: self.cfg.subagents.max_runtime_secs,
            max_tool_rounds: self.cfg.max_tool_rounds,
            stream_idle_secs: self.cfg.stream_idle_secs,
            max_salvages: self.cfg.max_salvages,
            communication: self
                .communication
                .0
                .read()
                .state(None)
                .map_err(|e| e.to_string())?,
            advisor: self.advisor_cfg.defaults(),
            status_every: self.cfg.status_every,
            hint_limit: self.cfg.knowledge.hint_limit,
            auto_archive: self.cfg.auto_archive,
        })
    }
}

impl Message<GetDefaultModel> for Agents {
    type Reply = String;

    async fn handle(&mut self, _: GetDefaultModel, _: &mut Context<Self, Self::Reply>) -> String {
        self.default_model.clone()
    }
}

impl Message<GetFavoriteModels> for Agents {
    type Reply = Vec<String>;

    async fn handle(
        &mut self,
        _: GetFavoriteModels,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<String> {
        self.favorite_models.clone()
    }
}

impl Message<SetModelFavorite> for Agents {
    type Reply = Result<Vec<String>, String>;

    async fn handle(
        &mut self,
        m: SetModelFavorite,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<Vec<String>, String> {
        self.set_model_favorite(m).await
    }
}

impl Message<SetEffort> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        self.set_effort(m).await
    }
}

impl Message<GetDefaultEffort> for Agents {
    type Reply = Option<String>;

    async fn handle(
        &mut self,
        _: GetDefaultEffort,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<String> {
        self.default_effort.clone()
    }
}

/// `ask` → `Result<(), String>`: ingest a lifecycle hook event from an
/// external ACP harness (`t hook`), recording activity for stall/nudge
/// detection and publishing [`AgentEvent::HarnessHook`].
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
pub struct HarnessHook {
    /// Target ACP session.
    pub session: SessionId,
    /// Harness identifier (`claude` | `codex` | `omp` | `antigravity`).
    pub harness: String,
    /// Hook event name.
    pub event: String,
    /// Raw hook JSON payload from stdin.
    pub payload: serde_json::Value,
}

#[cfg(not(target_os = "ios"))]
impl Message<HarnessHook> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: HarnessHook, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let row = self.stored(m.session).await?;
        if row.agent.is_none() {
            return Err("not an external harness session".into());
        }
        let summary = crate::harness_plugins::summarize_hook_payload(&m.payload);
        if let Some(LiveActor::Acp(a)) = self.live(m.session) {
            a.ask(crate::acp_child::HookActivity {
                harness: m.harness,
                event: m.event,
                summary,
            })
            .await
            .map_err(|e| e.to_string())
        } else {
            self.rt
                .publish(AgentEvent::HarnessHook {
                    session: m.session,
                    harness: m.harness,
                    event: m.event,
                    summary,
                })
                .await;
            Ok(())
        }
    }
}

/// `ask` → `Result<Vec<acp::ConfigOption>, String>` (75 §8): the config
/// options of `session`'s external harness — live when the process is running,
/// else the last-known cached options overlaid with any recorded pending
/// choices (empty when never connected). `Err` when `session` is not an
/// external harness.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Copy, Debug)]
pub struct HarnessOptions {
    /// An ACP child.
    pub session: SessionId,
}

/// `ask` → `Result<acp::SetOptionResult, String>` (75 §8): set one config
/// option on `session`'s external harness — `config_id` is the option's id or
/// the alias `model` / `effort`, `value` one of its listed values. Mid-turn
/// the change is queued for the turn's end (`pending: true`). When the harness
/// is parked or not running, the choice is validated against the cached option
/// set, persisted for the next connect/relaunch, and applied before the next
/// prompt runs. A missing option or an unlisted value is refused with the list.
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Debug)]
pub struct SetHarnessOption {
    /// An ACP child.
    pub session: SessionId,
    /// Option id or alias.
    pub config_id: String,
    /// One of `ConfigOption.options[].value`.
    pub value: String,
}

#[cfg(not(target_os = "ios"))]
impl Message<HarnessOptions> for Agents {
    type Reply = Result<Vec<acp::ConfigOption>, String>;

    async fn handle(
        &mut self,
        m: HarnessOptions,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let row = self.stored(m.session).await?;
        if row.agent.is_none() {
            return Err("not an external harness; use set_model / set_effort".into());
        }
        if let Some(LiveActor::Acp(a)) = self.live(m.session) {
            match a.ask(crate::acp_child::HarnessOptions).await {
                Ok(options) => return Ok(options),
                Err(SendError::HandlerError(e)) => return Err(e),
                Err(_) => {
                    // Actor stopped concurrently (e.g. parked mid-ask): fall back to cached options.
                }
            }
        }
        self.cached_harness_options(m.session).await
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<SetHarnessOption> for Agents {
    type Reply = Result<acp::SetOptionResult, String>;

    async fn handle(
        &mut self,
        m: SetHarnessOption,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.self_ref.get_or_insert_with(|| ctx.actor_ref().clone());
        let row = self.stored(m.session).await?;
        let Some(agent) = row.agent else {
            return Err("not an external harness; use set_model / set_effort".into());
        };
        let res = if let Some(LiveActor::Acp(a)) = self.live(m.session) {
            match a
                .ask(crate::acp_child::SetOption {
                    config_id: m.config_id.clone(),
                    value: m.value.clone(),
                })
                .await
            {
                Ok(res) => Ok(res),
                Err(SendError::HandlerError(e)) => Err(e),
                Err(_) => {
                    // Actor stopped concurrently (e.g. parked mid-ask): record for next connect.
                    self.record_parked_harness_option(m.session, &agent, &m.config_id, &m.value)
                        .await
                }
            }
        } else {
            self.record_parked_harness_option(m.session, &agent, &m.config_id, &m.value)
                .await
        };
        if let Ok(ref ok) = res {
            let is_model = m.config_id == "model"
                || m.config_id.to_ascii_lowercase().contains("model")
                || ok.options.iter().any(|o| {
                    o.id == m.config_id
                        && (o.category.as_deref() == Some("model")
                            || o.id.to_ascii_lowercase().contains("model"))
                });
            if is_model {
                self.acp_fallbacks.entry(m.session).or_default().explicit = true;
                if let Err(e) = self.store.set_model_explicit(m.session, true).await {
                    tracing::warn!(session = %m.session, "set_model_explicit: {e:#}");
                }
            }
        }
        res
    }
}

impl Message<ListLogins> for Agents {
    type Reply = Vec<LoginInfo>;

    async fn handle(
        &mut self,
        _: ListLogins,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<LoginInfo> {
        oauth::PROVIDERS
            .iter()
            .flat_map(|p| std::iter::once(p.ns.to_string()).chain(self.auth.instances_of(&p.ns)))
            .map(|name| {
                let t = self.auth.oauth.load(&name);
                LoginInfo {
                    logged_in: t.is_some(),
                    expires_at: t.as_ref().map(|t| t.expires_at),
                    account: t.and_then(|t| t.account_id),
                    name,
                }
            })
            .collect()
    }
}

impl Message<Login> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<String, String>>;

    /// Off the mailbox ([`SignIns`]): a chat-channel `/login` neither waits behind other work
    /// nor holds it up while the callback binds and the browser opens. The `login` RPC does not
    /// come here at all (the engine's installed [`SignIns`]).
    async fn handle(&mut self, m: Login, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let sign_ins = self.sign_ins().with_agents(ctx.actor_ref().clone());
        ctx.spawn(async move { sign_ins.start(m.provider).await })
    }
}

impl Agents {
    /// This supervisor's sign-ins: its `Auth`, its waiting logins, its durable store.
    pub(crate) fn sign_ins(&self) -> SignIns {
        SignIns::new(
            self.rt.clone(),
            self.auth.clone(),
            self.logins.clone(),
            self.store.clone(),
            self.codex_models_url.clone(),
        )
    }
}

impl Message<CancelLogin> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: CancelLogin, _: &mut Context<Self, Self::Reply>) {
        if self.logins.cancel(&m.provider).await {
            tracing::info!("login {}: cancelled", m.provider);
        }
    }
}

impl Message<Logout> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: Logout, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let p = self.auth.login_provider(&m.provider)?;
        self.auth.oauth.remove(&p.ns).await?;
        self.cursor_models.remove(&*p.ns);
        self.codex_models.remove(&*p.ns);
        Ok(())
    }
}

impl Message<ListProviders> for Agents {
    type Reply = Vec<ProviderInfo>;

    async fn handle(
        &mut self,
        _: ListProviders,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<ProviderInfo> {
        self.list_providers()
    }
}

impl Message<crate::AddAccount> for Agents {
    type Reply = Result<ProviderInfo, String>;

    async fn handle(
        &mut self,
        m: crate::AddAccount,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<ProviderInfo, String> {
        let name = crate::providers::account_name(&m.kind, &m.suffix)?;
        let kind = oauth::provider(&m.kind).ok_or_else(|| format!("no login kind {}", m.kind))?;
        if self.auth.gateway(&name).is_some() || self.auth.instance(&name).is_some() {
            return Err(format!("a provider `{name}` already exists"));
        }
        let secrets = crate::providers::secrets_actor()?;
        crate::providers::save_account(
            &self.rt.data_dir,
            &secrets,
            &m.kind,
            &name,
            m.key.as_deref(),
        )
        .await?;
        self.auth
            .instances
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.clone(), kind);
        self.reload_catalog().await;
        self.provider_info(&name)
            .ok_or_else(|| format!("no provider {name}"))
    }
}

impl Message<crate::ResetProviderModels> for Agents {
    type Reply = Result<Vec<RefreshedModels>, String>;

    async fn handle(
        &mut self,
        m: crate::ResetProviderModels,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.reset_provider_models(m.name.as_deref()).await
    }
}

impl Message<crate::RefreshAllModels> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<RefreshedModels>>;

    /// One `RefreshProviderModels` per refreshable row from a task, so the mailbox
    /// serves other messages between listings (each bounded by `LISTING_TIMEOUT`).
    /// The keyless login rows (256 D8) all refresh from `models.dev`, so they share
    /// one fetch (`RefreshLoginProvidersFromCatalog`) instead of one each.
    async fn handle(
        &mut self,
        _: crate::RefreshAllModels,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let me = ctx.actor_ref().clone();
        let rows: Vec<(String, bool)> = self
            .list_providers()
            .into_iter()
            .filter(|p| p.refreshable)
            .map(|p| {
                let from_catalog = self.refreshes_from_catalog(&p.name);
                (p.name, from_catalog)
            })
            .collect();
        tokio::spawn(async move {
            let catalog_names: Vec<String> = rows
                .iter()
                .filter(|(_, c)| *c)
                .map(|(n, _)| n.clone())
                .collect();
            let mut from_catalog = std::collections::HashMap::new();
            if !catalog_names.is_empty() {
                match me
                    .ask(RefreshLoginProvidersFromCatalog {
                        names: catalog_names.clone(),
                    })
                    .await
                {
                    Ok(results) => from_catalog.extend(catalog_names.into_iter().zip(results)),
                    Err(e) => tracing::warn!("refresh from models.dev: {e}"),
                }
            }
            let mut out = Vec::with_capacity(rows.len());
            for (name, catalog) in rows {
                let r = if catalog {
                    match from_catalog.remove(&name) {
                        Some(r) => r,
                        None => continue,
                    }
                } else {
                    match me.ask(RefreshProviderModels { name: name.clone() }).await {
                        Ok(r) => Ok(r),
                        Err(e) => Err(e.to_string()),
                    }
                };
                match r {
                    Ok(r) => out.push(r),
                    Err(e) => tracing::warn!(provider = %name, "refresh: {e}"),
                }
            }
            tx.send(out);
        });
        reply
    }
}

/// Internal `ask`: refresh the keyless login rows `names` from ONE live `models.dev`
/// fetch; one reply per name, in order (`RefreshAllModels`).
pub(crate) struct RefreshLoginProvidersFromCatalog {
    pub(crate) names: Vec<String>,
}

impl Message<RefreshLoginProvidersFromCatalog> for Agents {
    type Reply = Vec<Result<RefreshedModels, String>>;

    async fn handle(
        &mut self,
        m: RefreshLoginProvidersFromCatalog,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.refresh_login_providers_from_catalog(&m.names).await
    }
}

impl Message<AddProvider> for Agents {
    type Reply = Result<ProviderInfo, String>;

    async fn handle(
        &mut self,
        m: AddProvider,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<ProviderInfo, String> {
        let base_url = crate::providers::normalize_url(&m.base_url)?;
        let mut g = crate::providers::Gateway {
            base_url,
            key: m.key.as_deref().unwrap_or_default().trim().to_owned(),
            runtime: m.runtime,
            protocol: None,
        };
        crate::providers::validate_name(&m.name, g.local())?;
        if g.key.is_empty() && !g.local() {
            return Err("api key is empty".into());
        }
        let secrets = crate::providers::secrets_actor()?;
        g.protocol = crate::providers::save(
            &self.rt.data_dir,
            &secrets,
            &m.name,
            &g.base_url,
            &g.key,
            g.runtime,
        )
        .await?;
        if let Err(e) = self.upsert_provider(&m.name, &g).await {
            tracing::warn!(provider = %m.name, "{e}; keeping the existing list");
        }
        self.reload_catalog().await;
        self.provider_info(&m.name)
            .ok_or_else(|| format!("no provider {}", m.name))
    }
}

impl Message<ExportProviders> for Agents {
    type Reply = ExportedProviders;

    async fn handle(
        &mut self,
        m: ExportProviders,
        _: &mut Context<Self, Self::Reply>,
    ) -> ExportedProviders {
        let (mut rows, skipped) = crate::providers::export(&self.rt.data_dir, m.names.as_deref());
        if m.include_keys {
            for r in &mut rows {
                r.key = self.auth.key(&r.name).filter(|k| !k.is_empty());
                // An account's login travels with the keys: the target uses it as its own.
                if r.account_of.is_some() {
                    r.grant = self
                        .auth
                        .oauth
                        .load(&r.name)
                        .and_then(|t| serde_json::to_string(&t).ok());
                }
            }
        }
        let favorites = m.include_favorites.then(|| self.favorite_models.clone());
        ExportedProviders {
            rows,
            skipped,
            favorites,
        }
    }
}

impl Message<ApplyProviders> for Agents {
    type Reply = Vec<ProviderSyncResult>;

    /// The target of a mesh copy: each row is upserted on its own (one bad row fails only its
    /// line), the live ones list their models concurrently, then one catalog reload. Sent
    /// favorites replace this engine's (the same write as a star), as one more result line.
    async fn handle(
        &mut self,
        m: ApplyProviders,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<ProviderSyncResult> {
        let line = |name: &str, status, detail: Option<String>| ProviderSyncResult {
            name: name.to_owned(),
            status,
            detail,
        };
        let secrets = crate::providers::secrets_actor();
        let mut results = Vec::with_capacity(m.rows.len() + 1);
        let mut live = Vec::new();
        for row in &m.rows {
            let applied = match &secrets {
                Ok(a) => crate::providers::apply(&self.rt.data_dir, a, row).await,
                Err(e) => Err(e.clone()),
            };
            match applied {
                Err(e) => results.push(line(&row.name, ProviderSyncStatus::Error, Some(e))),
                Ok((replaced, _)) if row.account_of.is_some() => {
                    let status = if replaced {
                        ProviderSyncStatus::Updated
                    } else {
                        ProviderSyncStatus::Added
                    };
                    results.push(line(&row.name, status, self.apply_account(row).await));
                }
                Ok((replaced, mut g)) => {
                    let status = if replaced {
                        ProviderSyncStatus::Updated
                    } else {
                        ProviderSyncStatus::Added
                    };
                    g.key = crate::providers::sent_key(row)
                        .map(str::to_owned)
                        .or_else(|| self.auth.key(&row.name).filter(|k| !k.is_empty()))
                        .unwrap_or_default();
                    if g.key.is_empty() && !g.local() {
                        // As at start (`providers::load`): no key, not live; an old row goes.
                        self.auth
                            .gateways
                            .write()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&row.name);
                        let why = format!(
                            "saved, not active: this engine's vault has no `{}` key yet; copy again \
                             with API keys, or restart once the vault has it",
                            row.name
                        );
                        results.push(line(&row.name, status, Some(why)));
                    } else {
                        live.push((results.len(), row.name.as_str(), g));
                        results.push(line(&row.name, status, None));
                    }
                }
            }
        }
        let listed = futures::future::join_all(
            live.iter()
                .map(|(_, name, g)| self.upsert_provider(name, g)),
        )
        .await;
        for ((i, _, _), r) in live.iter().zip(listed) {
            if let Err(e) = r {
                results[*i].detail = Some(format!("saved; {e}"));
            }
        }
        if results
            .iter()
            .any(|r| r.status != ProviderSyncStatus::Error)
        {
            self.reload_catalog().await;
        }
        if let Some(favorites) = m.favorites {
            let (status, detail) = if favorites == self.favorite_models {
                let same = "already the same list".to_owned();
                (ProviderSyncStatus::Skipped, same)
            } else {
                self.favorite_models = favorites;
                self.store_favorites().await;
                (
                    ProviderSyncStatus::Updated,
                    format!("replaced with {} favorites", self.favorite_models.len()),
                )
            };
            results.push(line(crate::FAVORITES_LINE, status, Some(detail)));
        }
        results
    }
}

impl Message<RefreshProviderModels> for Agents {
    type Reply = Result<RefreshedModels, String>;

    async fn handle(
        &mut self,
        m: RefreshProviderModels,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<RefreshedModels, String> {
        self.refresh_provider_models(&m.name).await
    }
}

/// Internal `ask`: finish a live `models.dev` refresh after the off-mailbox HTTP fetch returned.
pub(crate) struct FinishModelCatalogRefresh {
    pub(crate) before: Arc<Catalog>,
    pub(crate) outcome: crate::catalog_refresh::CatalogFetchOutcome,
}

impl Message<FinishModelCatalogRefresh> for Agents {
    type Reply = crate::ModelCatalogRefreshResult;

    async fn handle(
        &mut self,
        m: FinishModelCatalogRefresh,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.finish_live_catalog_refresh(m.before, m.outcome).await
    }
}

impl Message<crate::GetModelCatalogStatus> for Agents {
    type Reply = crate::ModelCatalogStatus;

    async fn handle(
        &mut self,
        _: crate::GetModelCatalogStatus,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.model_catalog_status()
    }
}

impl Message<crate::RefreshModelCatalog> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<crate::ModelCatalogRefreshResult, String>>;

    /// Runs the HTTP conditional GET off the `Agents` mailbox so turns and UI RPCs never wait on
    /// `models.dev`, then finishes reload + diff + broadcast on the supervisor.
    async fn handle(
        &mut self,
        _: crate::RefreshModelCatalog,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let coordinator = self.catalog_refresh.clone();
        let url = self.effective_catalog_url();
        let before = self.catalog.clone();
        let me = ctx.actor_ref().clone();
        ctx.spawn(async move {
            let outcome = coordinator.fetch_and_persist(&url).await?;
            me.ask(FinishModelCatalogRefresh { before, outcome })
                .await
                .map_err(|e| e.to_string())
        })
    }
}

impl Message<crate::ReloadCatalogFromDisk> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: crate::ReloadCatalogFromDisk, _: &mut Context<Self, ()>) {
        self.reload_catalog_from_disk().await;
    }
}

impl Message<crate::ApplyPeriodicCatalogRefresh> for Agents {
    type Reply = ();

    async fn handle(&mut self, m: crate::ApplyPeriodicCatalogRefresh, _: &mut Context<Self, ()>) {
        let before = self.catalog.clone();
        let _ = self.finish_live_catalog_refresh(before, m.outcome).await;
    }
}

impl Message<RemoveProvider> for Agents {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RemoveProvider,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        let secrets = crate::providers::secrets_actor()?;
        crate::providers::remove(&self.rt.data_dir, &secrets, &m.name).await?;
        self.auth
            .gateways
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&m.name);
        let account = self
            .auth
            .instances
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&m.name);
        if account.is_some()
            && let Err(e) = self.auth.oauth.remove(&m.name).await
        {
            tracing::warn!(provider = %m.name, "removing its login: {e}");
        }
        self.cursor_models.remove(&m.name);
        self.codex_models.remove(&m.name);
        self.reload_catalog().await;
        Ok(())
    }
}

impl Message<ProbeLocalServers> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<LocalServer>>;

    async fn handle(
        &mut self,
        _: ProbeLocalServers,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let providers: Vec<(String, String)> = self
            .auth
            .gateways
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(n, g)| (n.clone(), g.base_url.clone()))
            .collect();
        tokio::spawn(async move {
            tx.send(crate::local::probe(&crate::local::probe_ports(), &providers).await);
        });
        reply
    }
}

/// 177: one [`ProviderModel`] row. A stored source wins; an entry without one
/// but with limits is a hand edit (custom) or the bundled catalog (`server`).
pub(crate) fn provider_model(m: &models::Model, local: bool, custom: bool) -> ProviderModel {
    let known = m.limit.context > 0 || m.limit.output > 0;
    let source = match m.limit.source {
        models::LimitSource::Unknown if known && custom => models::LimitSource::User,
        models::LimitSource::Unknown if known => models::LimitSource::Server,
        s => s,
    };
    ProviderModel {
        id: m.id.clone(),
        name: m.name.clone(),
        context: m.limit.context,
        output: m.limit.output,
        source,
        assumed_context: (local && m.limit.context == 0).then_some(crate::local::ASSUMED_CONTEXT),
    }
}

impl Message<ProviderModels> for Agents {
    type Reply = Result<Vec<ProviderModel>, String>;

    async fn handle(
        &mut self,
        m: ProviderModels,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.provider_models(&m.provider)
    }
}

impl Message<SetModelLimits> for Agents {
    type Reply = Result<ProviderModel, String>;

    async fn handle(
        &mut self,
        m: SetModelLimits,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let stored = crate::providers::set_limits(
            &self.rt.data_dir,
            &self.catalog,
            &m.provider,
            &m.model,
            m.context,
            m.output,
        )?;
        // E6: the same reload as Refresh (the endless compactors re-resolve).
        self.reload_catalog().await;
        Ok(provider_model(
            &stored,
            self.provider_on_host(&m.provider),
            self.auth.gateway(&m.provider).is_some(),
        ))
    }
}

impl Message<TestSummaryCall> for Agents {
    type Reply = kameo::reply::DelegatedReply<SummaryTest>;

    async fn handle(
        &mut self,
        m: TestSummaryCall,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let endless = self.endless.clone();
        tokio::spawn(async move {
            tx.send(endless.test_summary(&m.model).await);
        });
        reply
    }
}

/// One `/acp` row, unprobed.
#[cfg(not(target_os = "ios"))]
fn acp_info(name: String, e: &acp::Entry) -> acp::EntryInfo {
    acp::EntryInfo {
        name,
        command: e.command.clone(),
        args: e.args.clone(),
        description: e.description.clone(),
        status: None,
        reports: e.reports(),
        auth_methods: Vec::new(),
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<ListAcp> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<acp::EntryInfo>>;

    async fn handle(&mut self, m: ListAcp, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let data_dir = self.rt.data_dir.clone();
        // Probing spawns every harness (up to 10 s each): off the mailbox.
        tokio::spawn(async move {
            let entries = acp::load(&data_dir).unwrap_or_else(|e| {
                tracing::warn!("acp/agents.yaml: {e:#}");
                Default::default()
            });
            let migrations = acp::registry::suggest_migration(&entries);
            let migrations = &migrations;
            let logs = data_dir.join("logs");
            let logs = &logs;
            let probes = entries.iter().map(|(name, e)| async move {
                let mut info = acp_info(name.clone(), e);
                acp::registry::apply_migration_hint(&mut info, migrations);
                if m.probe {
                    let r = acp::probe(
                        acp::Transport::Process(e.config()),
                        logs.join(format!("acp-{name}.log")),
                    )
                    .await;
                    info.status = Some(r.status);
                    info.auth_methods = r.auth_methods;
                }
                info
            });
            tx.send(futures::future::join_all(probes).await);
        });
        reply
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<AddAcp> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<acp::EntryInfo, String>>;

    async fn handle(&mut self, m: AddAcp, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let data_dir = self.rt.data_dir.clone();
        // Network + download: off the mailbox.
        tokio::spawn(async move {
            let result = async {
                let entry = if m.id == "agy" {
                    acp::registry::install_agy_cli()
                        .map_err(|e| format!("install {}: {e:#}", m.id))?
                } else {
                    let agents = acp::registry::fetch(&data_dir)
                        .await
                        .map_err(|e| format!("registry: {e:#}"))?;
                    let agent = agents
                        .iter()
                        .find(|a| a.id == m.id)
                        .ok_or_else(|| format!("unknown registry id `{}`", m.id))?;
                    acp::registry::install(&data_dir, agent)
                        .await
                        .map_err(|e| format!("install {}: {e:#}", m.id))?
                };
                let mut entries = acp::load(&data_dir).map_err(|e| format!("{e:#}"))?;
                entries.insert(m.id.clone(), entry.clone());
                acp::save(&data_dir, &entries).map_err(|e| format!("{e:#}"))?;
                Ok(acp_info(m.id, &entry))
            }
            .await;
            tx.send(result);
        });
        reply
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<RemoveAcp> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: RemoveAcp, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let data_dir = &self.rt.data_dir;
        let mut entries = acp::load(data_dir).map_err(|e| format!("{e:#}"))?;
        if entries.remove(&m.name).is_none() {
            return Err(acp::unknown(&m.name, &entries));
        }
        acp::save(data_dir, &entries).map_err(|e| format!("{e:#}"))?;
        acp::registry::remove_bin(data_dir, &m.name).map_err(|e| format!("bin/{}: {e}", m.name))
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<AcpLogin> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<String, String>>;

    async fn handle(&mut self, m: AcpLogin, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let data_dir = self.rt.data_dir.clone();
        // Interactive browser sign-in can take minutes: off the mailbox.
        tokio::spawn(async move {
            let result = async {
                let entries = acp::load(&data_dir).map_err(|e| format!("{e:#}"))?;
                let entry = entries
                    .get(&m.name)
                    .ok_or_else(|| acp::unknown(&m.name, &entries))?;
                let stderr_log = data_dir.join("logs").join(format!("acp-{}.log", m.name));
                acp::login(
                    acp::Transport::Process(entry.config()),
                    stderr_log,
                    m.method.as_deref(),
                )
                .await
            }
            .await;
            tx.send(result);
        });
        reply
    }
}

#[cfg(not(target_os = "ios"))]
impl Message<ListRegistry> for Agents {
    type Reply = kameo::reply::DelegatedReply<Result<Vec<acp::registry::RegistryAgent>, String>>;

    async fn handle(
        &mut self,
        _: ListRegistry,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let data_dir = self.rt.data_dir.clone();
        tokio::spawn(async move {
            tx.send(
                acp::registry::fetch(&data_dir)
                    .await
                    .map_err(|e| format!("registry: {e:#}")),
            );
        });
        reply
    }
}

/// Internal `tell`: the secrets vault unsealed after boot; reload catalog & role models.
struct VaultUnsealed;

impl Message<VaultUnsealed> for Agents {
    type Reply = ();

    async fn handle(&mut self, _: VaultUnsealed, ctx: &mut Context<Self, ()>) {
        self.reload_catalog().await;
        self.backfill_role_models();
        self.check_codex_providers(Some(ctx.actor_ref().clone()))
            .await;
    }
}

/// Park on `vault_rx` until the vault unseals (or `shutdown` fires), then swap
/// the vault, OAuth grants and gateways into `auth`, migrate any legacy file
/// grants, and tell `agents` to reload its catalog.
pub(crate) async fn watch_vault_unseal(
    mut vault_rx: tokio::sync::watch::Receiver<secrets::VaultState>,
    auth: Auth,
    data_dir: PathBuf,
    shutdown: tokio_util::sync::CancellationToken,
    agents: Option<ActorRef<Agents>>,
) {
    let vault = tokio::select! {
        () = shutdown.cancelled() => return,
        v = secrets::wait_unsealed(&mut vault_rx) => match v {
            Some(v) => v,
            None => return,
        },
    };
    auth.apply_vault_and_migrate(&data_dir, vault).await;
    if let Some(agents) = agents {
        let _ = agents.tell(VaultUnsealed).await;
    }
    tracing::info!("agent: vault unsealed; credentials loaded");
}

/// Common non-routing configuration for built-in and complete protocol targets.
fn client_builder() -> genai::ClientBuilder {
    Client::builder()
}

/// Complete provider targets need no resolvers. Reuse their connection pool and
/// return initialization errors rather than panicking on the request path.
pub(crate) fn protocol_client() -> Result<&'static Client, String> {
    static CLIENT: std::sync::LazyLock<Result<Client, String>> =
        std::sync::LazyLock::new(|| client_builder().build().map_err(|e| e.to_string()));
    CLIENT.as_ref().map_err(Clone::clone)
}

/// genai client whose keys come from the secrets vault (read per request, so
/// a new key is live), falling back to each adapter's env var. A login in
/// force (design doc 05 §2.3) rewrites the target instead: OpenAI → the
/// ChatGPT Codex backend; Anthropic → the same Messages API with the Claude
/// Code bearer and betas.
pub(crate) fn client(auth: Auth) -> anyhow::Result<Client> {
    let keys = auth.clone();
    Ok(client_builder()
        .with_auth_resolver_fn(move |m: ModelIden| {
            // SigV4's AuthData is a profile, not a vault key. Resolve it per request below.
            if m.adapter_kind == AdapterKind::BedrockSigv4 {
                return Ok(Some(AuthData::None));
            }
            // 85 §0.6: OpenRouter accepts the `openrouter` name and env too.
            if m.adapter_kind == AdapterKind::OpenRouter {
                return Ok(keys.openrouter_key().map(AuthData::Key));
            }
            // The `google` row's key, or the older `gemini` one.
            if m.adapter_kind == AdapterKind::Gemini {
                return Ok(keys.google_key().map(AuthData::Key));
            }
            // OpenAI Responses shares the `openai` vault key (not `openai_resp`).
            if m.adapter_kind == AdapterKind::OpenAIResp {
                return Ok(keys.key("openai").map(AuthData::Key));
            }
            // No vault key: `None` hands genai the adapter's own default
            // (its env var, or anonymous for local servers such as omlx and
            // ollama). Forcing `from_env` here made a keyless local model
            // fail before any request left the process.
            Ok(keys.key(m.adapter_kind.as_lower_str()).map(AuthData::Key))
        })
        // Login rewrites apply only to genai-resolved built-in ids.
        // Theuth-built protocol targets never pass through this resolver.
        .with_service_target_resolver(ServiceTargetResolver::from_resolver_async_fn(
            move |mut target: ServiceTarget| -> Pin<
                Box<dyn Future<Output = genai::resolver::Result<ServiceTarget>> + Send>,
            > {
                let auth = auth.clone();
                Box::pin(async move {
                    match target.model.adapter_kind {
                        AdapterKind::BedrockSigv4 => {
                            target.auth = match auth.aws_profile() {
                                Some(profile) => AuthData::Key(profile),
                                None => match auth.key("bedrock_api").or_else(|| {
                                    ["BEDROCK_API_KEY", "AWS_BEARER_TOKEN_BEDROCK"]
                                        .into_iter()
                                        .find_map(|name| {
                                            std::env::var(name).ok().filter(|v| !v.is_empty())
                                        })
                                }) {
                                    Some(key) => {
                                        target.model.adapter_kind = AdapterKind::BedrockApi;
                                        AuthData::Key(key)
                                    }
                                    None => AuthData::None,
                                },
                            };
                        }
                        AdapterKind::OpenAI | AdapterKind::OpenAIResp if auth.login("openai") => {
                            login_target(&mut target, "openai", &oauth::OPENAI, &auth).await?;
                        }
                        AdapterKind::Anthropic if auth.login("anthropic") => {
                            login_target(&mut target, "anthropic", &oauth::ANTHROPIC, &auth)
                                .await?;
                        }
                        AdapterKind::Xai if auth.login("xai") => {
                            login_target(&mut target, "xai", &oauth::XAI, &auth).await?;
                        }
                        _ => {}
                    }
                    Ok(target)
                })
            },
        ))
        .build()?)
}

/// Rewrite `target` to the kind's own login ([`crate::backend::oauth_target`]).
async fn login_target(
    target: &mut ServiceTarget,
    family: &str,
    p: &oauth::Provider,
    auth: &Auth,
) -> genai::resolver::Result<()> {
    let t = crate::backend::oauth_target(family, p, &auth.oauth)
        .await
        .map_err(genai::resolver::Error::Custom)?;
    target.model.adapter_kind = t.kind;
    target.endpoint = t.endpoint;
    target.auth = t.auth;
    Ok(())
}

/// The auth-resolver rule as a predicate over genai namespaces: a key in
/// the vault, a login on disk, the adapter's default env var set, or an
/// adapter needing no key (`ollama`). `cursor` is not a genai adapter: only
/// a login configures it. Bedrock has no key env, so SigV4 counts as
/// configured only when [`bedrock_configured`] finds credentials to use.
/// `opencode` (Zen), `opencode_go` (Go), `open_router` and `gemini` (`google`)
/// are keyed by name or env (85 §2).
pub(crate) fn configured(auth: Auth) -> Arc<dyn Fn(&str) -> bool + Send + Sync> {
    Arc::new(move |ns: &str| {
        match ns {
            "bedrock_sigv4" => return bedrock_configured(&auth),
            "opencode" => return auth.opencode_key().is_some(),
            "opencode_go" => return auth.opencode_go_key().is_some(),
            "open_router" => return auth.openrouter_key().is_some(),
            // A custom provider named `gemini` still counts below.
            "gemini" if auth.google_key().is_some() => return true,
            _ => {}
        }
        auth.key(ns).is_some()
            || auth.gateway(ns).is_some()
            || auth.login(ns)
            || AdapterKind::from_lower_str(ns).is_some_and(|k| {
                k.default_key_env_name()
                    .is_none_or(|env| std::env::var_os(env).is_some_and(|v| !v.is_empty()))
            })
    })
}

/// What the Bedrock resolver ([`start`]'s `auth_resolver_fn`) can actually use:
/// a bearer token (vault `bedrock_api`, `BEDROCK_API_KEY`, `AWS_BEARER_TOKEN_BEDROCK`),
/// the `/aws` profile, static or role credentials in the environment, or the
/// SDK's ambient profile present in its files. Never resolves credentials (02 §2.2).
// ponytail: IMDS/ECS metadata without env hints is not detected; add a cached async probe if EC2 users ask.
fn bedrock_configured(auth: &Auth) -> bool {
    let env = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let ambient = {
        #[cfg(not(target_os = "ios"))]
        {
            crate::aws::ambient_profile_exists()
        }
        #[cfg(target_os = "ios")]
        {
            false
        }
    };
    auth.key("bedrock_api").is_some()
        || env("BEDROCK_API_KEY")
        || env("AWS_BEARER_TOKEN_BEDROCK")
        || auth.aws_profile().is_some()
        || (env("AWS_ACCESS_KEY_ID") && env("AWS_SECRET_ACCESS_KEY"))
        || env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")
        || env("AWS_CONTAINER_CREDENTIALS_FULL_URI")
        || env("AWS_WEB_IDENTITY_TOKEN_FILE")
        || ambient
}

#[async_trait::async_trait]
impl knowledge::Consolidator for StoreConsolidator {
    async fn may_consolidate(&self, session: SessionId) -> bool {
        self.0.may_consolidate(session).await.unwrap_or(false)
    }
}
