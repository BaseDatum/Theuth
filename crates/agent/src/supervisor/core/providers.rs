impl Agents {
    /// Resolve `id` through the catalog and refuse a provider without
    /// credentials — the check behind [`SetSubagentModel`] and [`ResolveModel`]
    /// (148 R4). An unknown id under a keyed provider passes through.
    fn resolve_keyed(&self, id: &str) -> Result<Resolved, String> {
        let r = self.catalog.resolve(id, &*self.configured)?;
        if let Some(p) = &r.provider
            && !(self.configured)(Catalog::adapter(p))
        {
            return Err(format!("provider `{p}` has no credentials"));
        }
        Ok(r)
    }
}

impl Agents {
    /// 127 §1: star or unstar `m.model` (resolved like [`Self::set_model`]);
    /// when the list changes it is written to `agent.favorite_models` as one
    /// flow-sequence line and announced as `FavoriteModelsChanged`.
    async fn set_model_favorite(&mut self, m: SetModelFavorite) -> Result<Vec<String>, String> {
        let id = self.catalog.resolve(&m.model, &*self.configured)?.id;
        let at = self.favorite_models.iter().position(|f| *f == id);
        match (at, m.favorite) {
            (None, true) => self.favorite_models.push(id),
            (Some(i), false) => {
                self.favorite_models.remove(i);
            }
            _ => return Ok(self.favorite_models.clone()),
        }
        self.store_favorites().await;
        Ok(self.favorite_models.clone())
    }

    /// Write `favorite_models` to `agent.favorite_models` as one flow-sequence line and announce
    /// it as `FavoriteModelsChanged` (a star here, or a mesh copy's replace).
    async fn store_favorites(&mut self) {
        // JSON array syntax is valid YAML and survives ids with `:` / `.`.
        let value = format!(
            "[{}]",
            self.favorite_models
                .iter()
                .map(|f| format!("\"{f}\""))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) = runtime::write_config_value(&path, "agent", "favorite_models", &value) {
            tracing::warn!("config.yaml: {e}");
        }
        self.rt
            .publish(AgentEvent::FavoriteModelsChanged {
                models: self.favorite_models.clone(),
            })
            .await;
    }
}

impl Agents {
    /// 148 R1: with a session, switch that session only — whatever `manual`
    /// says, the default for new sessions is untouched. With no session, a
    /// manual pick sets the default (`agent.model` in config.yaml, announced as
    /// `DefaultModelChanged`): the Settings path. A programmatic call with no
    /// session is a no-op beyond resolving the id.
    async fn set_model(&mut self, m: SetModel) -> Result<ModelInfo, String> {
        // A node's child runs a native session over there: the node owns the
        // switch, and its catalog, not this machine's, names the model.
        #[cfg(not(target_os = "ios"))]
        if let Some(id) = m.session
            && let Some(child) = self.node_child(id).await
        {
            return self.set_node_child_model(&child, &m.model).await;
        }
        let resolved = self.catalog.resolve(&m.model, &*self.configured)?;
        if let Some(id) = m.session {
            let Some(row) = self
                .store_for(id)
                .session(id)
                .await
                .map_err(|e| e.to_string())?
            else {
                return Err(format!("unknown session {id}"));
            };
            if row.agent.is_some() {
                return Err(NOT_NATIVE_OPTION.into());
            }
            let actor = self.actor(id).await?.native()?.clone();
            let _ = actor.tell(SwitchModel(resolved.clone(), m.manual)).await;
            // An effort the new model does not take would 400 its next call: drop it.
            let drop_effort = row.effort.as_ref().is_some_and(|e| {
                resolved
                    .model
                    .as_ref()
                    .is_some_and(|m| m.validate_effort(e).is_err())
            });
            // 137F E1 / R1-6: the compactor chain's last link, live — the final
            // model and effort at once (the drop below then changes nothing).
            let effort = if drop_effort {
                None
            } else {
                row.effort.as_deref().and_then(effort_of)
            };
            self.endless
                .set_session_model(id, Some(resolved.clone()), effort);
            if let Err(e) = self.store_for(id).set_model(id, &resolved.id).await {
                tracing::warn!(session = %id, "set_model: {e:#}");
            }
            // 01a25fc9-e3ef #4: persist `/model` explicit picks across restarts
            // and clear them when a configured-model follow (`manual: false`) lands.
            if let Err(e) = self.store_for(id).set_model_explicit(id, m.manual).await {
                tracing::warn!(session = %id, "set_model_explicit: {e:#}");
            }
            self.rt
                .publish(AgentEvent::ModelChanged {
                    session: id,
                    model: resolved.id.clone(),
                })
                .await;
            if drop_effort {
                self.apply_effort(id, &actor, None).await;
            }
        }
        if m.session.is_none() && m.manual {
            self.apply_default_model(resolved.id.clone()).await;
        }
        Ok(ModelInfo::from(&resolved))
    }

    /// Update the live session default (`agent.model`), persist it to `<data_dir>/config.yaml`,
    /// and announce [`AgentEvent::DefaultModelChanged`].
    async fn apply_default_model(&mut self, model: String) {
        self.default_model = model.clone();
        self.sync_child_defaults();
        // ponytail: writes <data_dir>/config.yaml; a `--config <other>` file is not written back.
        let path = self.rt.data_dir.join("config.yaml");
        if let Err(e) = runtime::write_config_value(&path, "agent", "model", &model) {
            tracing::warn!("config.yaml: {e}");
        }
        self.rt
            .publish(AgentEvent::DefaultModelChanged { model })
            .await;
    }

    /// Whether calls for `name` (`openai` or an `openai-*` account instance) route through
    /// the ChatGPT Codex backend (`https://chatgpt.com/backend-api/codex/`), matching
    /// `supervisor::client` (primary login beats key) and `backend::account_target`
    /// (account instance key beats login).
    pub(crate) fn uses_codex_backend(&self, name: &str) -> bool {
        if name == "openai" {
            self.auth.gateway(name).is_none() && self.auth.login(name)
        } else {
            self.auth.instance(name).is_some_and(|k| k.ns == "openai")
                && self.auth.key(name).filter(|k| !k.is_empty()).is_none()
                && self.auth.login(name)
        }
    }

    /// Subscription plan tier recorded on `name`'s OAuth grant (`chatgpt_plan_type`).
    pub(crate) fn codex_plan_type(&self, name: &str) -> Option<String> {
        self.auth.oauth.load(name).and_then(|t| t.plan_type())
    }

    /// Every configured ChatGPT Codex provider name (`openai` and any `openai-*` account
    /// instance routing through the Codex backend).
    fn codex_providers(&self) -> Vec<String> {
        std::iter::once("openai".to_owned())
            .chain(self.auth.instances_of("openai"))
            .filter(|n| self.uses_codex_backend(n))
            .collect()
    }

    /// Whether `name` is the only configured model provider (across bundled/custom providers
    /// and signed-in Cursor accounts).
    fn is_only_configured_provider(&self, name: &str) -> bool {
        let mut saw_target = false;
        for p in self.listed_providers() {
            if p.id == name {
                saw_target = true;
            } else {
                return false;
            }
        }
        let cursor_configured = std::iter::once("cursor".to_owned())
            .chain(self.auth.instances_of("cursor"))
            .any(|n| self.auth.login(&n));
        if cursor_configured {
            return false;
        }
        saw_target
    }

    /// Whether `self.default_model`'s provider currently has credentials.
    fn default_model_provider_configured(&self) -> bool {
        let Some((provider, _)) = self.default_model.split_once('/') else {
            return false;
        };
        if self.listed_providers().iter().any(|p| p.id == provider) {
            return true;
        }
        (provider == "cursor"
            || self
                .auth
                .instance(provider)
                .is_some_and(|k| k.ns == "cursor"))
            && self.auth.login(provider)
    }

    /// Ensure a ChatGPT Codex provider's first-time setup or stale/unusable session default
    /// lands on a model that account/plan can actually run.
    ///
    /// - First-provider setup: when `name` is the only configured provider and the current
    ///   `default_model`'s provider has no credentials (e.g. stock `anthropic/claude-sonnet-4-5`),
    ///   pick a plan-safe model (from the live Codex model list if available, else the token's
    ///   `chatgpt_plan_type` fallback).
    /// - Stale unusable default: when `default_model` already belongs to `name` (`openai/*`)
    ///   and cannot be run by this account/plan (proven absent from the live Codex listing or
    ///   disallowed for the plan, e.g. `openai/gpt-5.4` on Plus/Free), migrate it.
    /// - Never changes the default when another provider was configured first.
    pub(crate) async fn reconcile_codex_default(&mut self, name: &str) -> Option<String> {
        if !self.uses_codex_backend(name) {
            return None;
        }
        let live = self.codex_models.get(name).map(Vec::as_slice);
        let plan = self.codex_plan_type(name);
        let first_provider =
            self.is_only_configured_provider(name) && !self.default_model_provider_configured();
        let stale_default = crate::codex_models::is_unusable_default(
            &self.default_model,
            name,
            live,
            plan.as_deref(),
        );
        if !first_provider && !stale_default {
            return None;
        }
        let picked = crate::codex_models::pick_default(name, live, plan.as_deref(), &self.catalog);
        if picked == self.default_model {
            return None;
        }
        tracing::info!(
            provider = %name,
            plan = plan.as_deref().unwrap_or("unknown"),
            from = %self.default_model,
            to = %picked,
            reason = if first_provider { "first-provider" } else { "unusable-default" },
            "updated default model for ChatGPT subscription"
        );
        self.apply_default_model(picked.clone()).await;
        Some(picked)
    }

    /// Reconcile every active ChatGPT Codex provider offline (using token plan claims /
    /// any already-cached live listing) and, when a Codex models endpoint is configured,
    /// spawn a non-blocking live refresh that caches the account's models and reconciles
    /// again once it answers.
    pub(crate) async fn check_codex_providers(&mut self, me: Option<ActorRef<Agents>>) {
        let providers = self.codex_providers();
        for name in &providers {
            self.reconcile_codex_default(name).await;
        }
        let (Some(base_url), Some(me)) = (self.codex_models_url.clone(), me) else {
            return;
        };
        for name in providers {
            let Ok(p) = self.auth.login_provider(&name) else {
                continue;
            };
            let oauth = self.auth.oauth.clone();
            let base_url = base_url.clone();
            let me = me.clone();
            tokio::spawn(async move {
                let Ok(t) = oauth.access(&p).await else {
                    return;
                };
                let http = reqwest::Client::new();
                match crate::codex_models::fetch_models(
                    &http,
                    &base_url,
                    &t.access_token,
                    t.account_id.as_deref(),
                )
                .await
                {
                    Ok(models) => {
                        let _ = me
                            .tell(ApplyCodexModels {
                                provider: name,
                                models,
                            })
                            .await;
                    }
                    Err(e) => tracing::debug!(provider = %name, "codex models refresh: {e}"),
                }
            });
        }
    }
}

impl Agents {
    /// The catalog providers the picker lists: configured, not shadowed by a
    /// gateway on the Gemini API host (`google_shadowed`), and either bundled
    /// or a live custom provider — a `models.json` block left behind by a
    /// removed providers.yaml row (e.g. an old `gemini` gateway) is not listed.
    fn listed_providers(&self) -> Vec<&models::Provider> {
        // `configured` reads the gateways too: take what is needed and release the lock.
        let (hide_google, mut custom): (bool, HashSet<String>) = {
            let gateways = self.auth.gateways.read().unwrap_or_else(|e| e.into_inner());
            (
                google_shadowed(&gateways),
                gateways.keys().cloned().collect(),
            )
        };
        custom.extend(
            self.auth
                .instances
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .keys()
                .cloned(),
        );
        self.catalog
            .providers()
            .filter(|p| {
                Catalog::is_bundled(&p.id)
                    || models::ROUTABLE.contains(&p.id.as_str())
                    || custom.contains(&p.id)
            })
            .filter(|p| (self.configured)(Catalog::adapter(&p.id)))
            .filter(|p| !(hide_google && p.id == "google"))
            .collect()
    }

    /// The login kind (`anthropic`, `openai`, `xai`, `cursor`) row `name` is, or is an
    /// account instance of; a hand-written providers.yaml row of a kind's name is custom.
    fn login_kind(&self, name: &str) -> Option<&'static oauth::Provider> {
        oauth::provider(name)
            .filter(|_| self.auth.gateway(name).is_none())
            .or_else(|| self.auth.instance(name))
    }

    /// The API key of login kind row `name`: the vault secret of its name, else (the
    /// kind itself) its adapter's env var.
    fn login_kind_key(&self, name: &str) -> Option<String> {
        self.auth.key(name).filter(|k| !k.is_empty()).or_else(|| {
            oauth::provider(name)?;
            AdapterKind::from_lower_str(name)?
                .default_key_env_name()
                .and_then(env_key)
        })
    }

    /// The Connections row of built-in or custom provider `name` (85 §0.9, 162 D6),
    /// a login kind, or an account instance; `None` for a name that is none of them.
    fn provider_info(&self, name: &str) -> Option<ProviderInfo> {
        // Cursor is not in models.dev: its count is the account's last live listing.
        // A ChatGPT Codex login with a live listing counts its visible models too.
        let models = match self.cursor_models.get(name) {
            Some(listed) => listed.len() as u32,
            None => match self
                .codex_models
                .get(name)
                .filter(|_| self.uses_codex_backend(name))
            {
                Some(listed) => listed.iter().filter(|m| m.visible()).count() as u32,
                None => self
                    .catalog
                    .providers()
                    .find(|p| p.id == name)
                    .map_or(0, |p| {
                        p.models.keys().filter(|id| !go_free(name, id)).count() as u32
                    }),
            },
        };
        let login_kind = self.login_kind(name);
        let (base_url, builtin, configured, has_key, gw) = match name {
            "opencode" => {
                let k = self.auth.opencode_key().is_some();
                (crate::backend::ZEN_ENDPOINT.to_owned(), true, k, k, None)
            }
            "opencode-go" => {
                let k = self.auth.opencode_go_key().is_some();
                (crate::backend::GO_BASE.to_owned(), true, k, k, None)
            }
            "openrouter" => {
                let k = self.auth.openrouter_key().is_some();
                (OPENROUTER_ENDPOINT.to_owned(), true, k, k, None)
            }
            // A hand-written providers.yaml `google` row predates the built-in
            // row and keeps its own (custom) row.
            "google" if self.auth.gateway(name).is_none() => {
                let k = self.auth.google_key().is_some();
                (GOOGLE_ENDPOINT.to_owned(), true, k, k, None)
            }
            _ => match login_kind {
                Some(kind) => {
                    let (base_url, _) = crate::providers::account_endpoint(&kind.ns)?;
                    let k = self.login_kind_key(name).is_some();
                    let primary = oauth::provider(name).is_some();
                    (
                        base_url.to_owned(),
                        primary,
                        k || self.auth.login(name),
                        k,
                        None,
                    )
                }
                None => {
                    let g = self.auth.gateway(name)?;
                    (g.base_url.clone(), false, true, !g.key.is_empty(), Some(g))
                }
            },
        };
        Some(ProviderInfo {
            name: name.to_owned(),
            base_url,
            models,
            builtin,
            configured,
            // Go lists its models publicly, keyed or not; a login kind or account
            // refreshes (lists with its key, else refreshes from the live models.dev catalog) anyway.
            refreshable: configured || name == "opencode-go" || login_kind.is_some(),
            local: gw.as_ref().is_some_and(|g| g.local()),
            runtime: gw.and_then(|g| g.runtime),
            has_key,
            account_of: self.auth.instance(name).map(|k| k.ns.to_string()),
            supports_login: login_kind.is_some(),
        })
    }

    /// 177: `provider` is a local model server for the tag (a local gateway by
    /// the broad host rule, or a block the listing marked local).
    fn provider_local(&self, provider: &str) -> bool {
        self.auth.gateway(provider).is_some_and(|g| g.local()) || self.provider_on_host(provider)
    }

    /// 177 R2-5: `provider` runs on this machine (a preset or loopback
    /// gateway, or a block marked local) — its unknown windows are assumed.
    fn provider_on_host(&self, provider: &str) -> bool {
        self.auth
            .gateway(provider)
            .is_some_and(|g| g.on_this_machine())
            || self
                .catalog
                .providers()
                .any(|p| p.id == provider && p.local)
    }

    /// Swap in a reloaded catalog everywhere it is read.
    async fn reload_catalog(&mut self) {
        self.catalog = Arc::new(load_catalog(&self.rt.data_dir, &self.auth));
        self.sync_child_defaults();
        self.costs.set_catalog(self.catalog.clone());
        self.endless.set_catalog(self.catalog.clone());
        // 177 E6: the role models (title, polish, subagent, vision, escalate)
        // take their new entries; running chats take theirs at their next call.
        for slot in [
            &self.title_model,
            &self.polish_model,
            &self.subagent_model,
            &self.vision_model,
            &self.escalate_model,
            &self.approval_model,
            &self.knowledge_harvester_model,
        ] {
            let mut slot = slot.write().unwrap_or_else(|e| e.into_inner());
            if let Some(r) = slot.as_mut()
                && let Some((_, m)) = self.catalog.get(&r.id)
            {
                r.model = Some(m.clone());
            }
        }
        for live in self.sessions.values() {
            if let Ok(a) = live.actor.native()
                && live.actor.is_alive()
            {
                let _ = a.tell(CatalogChanged(self.catalog.clone())).await;
            }
        }
        self.catalog_generation = self.catalog_generation.saturating_add(1);
        let source = models::catalog_live::active_source(&self.rt.data_dir);
        let fetched_at_ms = models::catalog_live::read_meta(&self.rt.data_dir).fetched_at_ms;
        self.rt
            .publish(AgentEvent::ModelCatalogChanged {
                generation: self.catalog_generation,
                source,
                fetched_at_ms,
            })
            .await;
    }

    /// 177 R2-7: the longest a provider's model listing may take (it runs on
    /// the Agents mailbox).
    const LISTING_TIMEOUT: Duration = Duration::from_secs(10);

    /// List gateway `name`'s models (`GET {base}models`, keyless when it has no
    /// key) with the context windows the server reports (177 E5), and merge
    /// them into `models.json` (162 D4).
    async fn list_gateway(
        &self,
        name: &str,
        g: &crate::providers::Gateway,
    ) -> Result<(Vec<String>, Vec<String>), String> {
        let auth = if g.key.is_empty() {
            AuthData::None
        } else {
            AuthData::Key(g.key.clone())
        };
        // R2-7: a black-holed host must not hold the Agents mailbox.
        let ids = tokio::time::timeout(
            Self::LISTING_TIMEOUT,
            self.client.all_model_names(
                AdapterKind::OpenAI,
                (Endpoint::from_owned(g.base_url.clone()), auth),
            ),
        )
        .await
        .map_err(|_| {
            format!(
                "listing {name}'s models: timed out after {}s",
                Self::LISTING_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| format!("listing {name}'s models: {e}"))?;
        let contexts = crate::local::server_contexts(&g.base_url, &g.key, g.local(), &ids).await;
        let res = crate::providers::write_models(
            &self.rt.data_dir,
            name,
            &ids,
            crate::providers::Listing::Custom {
                local: g.on_this_machine(),
                contexts: &contexts,
            },
        );
        if res.is_ok() {
            self.catalog_refresh.mark_self_write_user();
        }
        res
    }

    /// 162 D3 / 256 D8: ask `name`'s model-list endpoint again, merge the ids into
    /// `models.json` (D4), and reload the catalog and costs' price table. A login
    /// kind or account with an API key lists with it; without one (a subscription
    /// login) it refreshes from the live `models.dev` catalog and never drops user
    /// `models.json` entries; a signed-in Cursor account lists live (`list_cursor`),
    /// and a ChatGPT Codex login lists live (`list_codex`).
    async fn refresh_provider_models(&mut self, name: &str) -> Result<RefreshedModels, String> {
        if let Some(kind) = self.login_kind(name) {
            let key = self.login_kind_key(name);
            let (adapter, endpoint) = match (&*kind.ns, &key) {
                ("cursor", _) => {
                    let (added, removed) = if self.auth.login(name) {
                        self.list_cursor(name).await?
                    } else {
                        (vec![], vec![])
                    };
                    self.reload_catalog().await;
                    return self.refreshed(name, added, removed);
                }
                ("openai", _) if self.uses_codex_backend(name) => {
                    let (added, removed) = self.list_codex(name).await?;
                    self.reconcile_codex_default(name).await;
                    return self.refreshed(name, added, removed);
                }
                (_, None) => {
                    return self.refresh_login_provider_from_catalog(name).await;
                }
                ("anthropic", Some(_)) => (AdapterKind::Anthropic, "https://api.anthropic.com/v1/"),
                ("xai", Some(_)) => (AdapterKind::Xai, "https://api.x.ai/v1/"),
                (_, Some(_)) => (AdapterKind::OpenAI, "https://api.openai.com/v1/"),
            };
            return self
                .list_builtin(name, adapter, endpoint.to_owned(), key)
                .await;
        }
        let (kind, endpoint, key) = match name {
            "opencode" => (
                AdapterKind::OpenAI,
                crate::backend::ZEN_ENDPOINT.to_owned(),
                self.auth.opencode_key(),
            ),
            // Go's listing is public; no key is sent.
            "opencode-go" => (
                AdapterKind::OpenAI,
                format!("{}v1/", crate::backend::GO_BASE),
                None,
            ),
            "openrouter" => (
                AdapterKind::OpenRouter,
                OPENROUTER_ENDPOINT.to_owned(),
                self.auth.openrouter_key(),
            ),
            // genai's Gemini listing already drops the `models/` prefix, so
            // the ids stay `google/<id>` like the bundled block's.
            "google" if self.auth.gateway(name).is_none() => (
                AdapterKind::Gemini,
                GOOGLE_ENDPOINT.to_owned(),
                self.auth.google_key(),
            ),
            _ => {
                let (added, removed) = match self.auth.gateway(name) {
                    Some(g) if g.key.is_empty() && !g.local() => {
                        return Err(format!("{name} has no key; set it first"));
                    }
                    Some(g) => self.list_gateway(name, &g).await?,
                    None if matches!(name, "ollama" | "omlx") => {
                        return Err(format!(
                            "{name} is built in; add it under Local servers to list its models"
                        ));
                    }
                    None if self.catalog.providers().any(|p| p.id == name)
                        || AdapterKind::from_lower_str(name).is_some() =>
                    {
                        return Err(format!("{name}'s models come from the built-in catalog"));
                    }
                    None => return Err(format!("no provider {name}")),
                };
                self.reload_catalog().await;
                return self.refreshed(name, added, removed);
            }
        };
        self.list_builtin(name, kind, endpoint, key).await
    }

    /// List built-in `name`'s models at `endpoint` with `key` (none: only Go, whose
    /// listing is public) and add the ids the catalog lacks (162 D4).
    async fn list_builtin(
        &mut self,
        name: &str,
        kind: AdapterKind,
        endpoint: String,
        key: Option<String>,
    ) -> Result<RefreshedModels, String> {
        let auth = match key.filter(|k| !k.is_empty()) {
            Some(k) => AuthData::Key(k),
            None if name == "opencode-go" => AuthData::None,
            None => return Err(format!("{name} has no key; set it first")),
        };
        let ids = tokio::time::timeout(
            Self::LISTING_TIMEOUT,
            self.client
                .all_model_names(kind, (Endpoint::from_owned(endpoint), auth)),
        )
        .await
        .map_err(|_| {
            format!(
                "listing {name}'s models: timed out after {}s",
                Self::LISTING_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| format!("listing {name}'s models: {e}"))?;
        let catalog = self.catalog.clone();
        let (added, removed) = crate::providers::write_models(
            &self.rt.data_dir,
            name,
            &ids,
            crate::providers::Listing::Builtin(&catalog),
        )?;
        self.catalog_refresh.mark_self_write_user();
        self.reload_catalog().await;
        self.refreshed(name, added, removed)
    }

    /// The reply of a refresh or reset of `name`: its row now and the ids that changed.
    fn refreshed(
        &self,
        name: &str,
        added: Vec<String>,
        removed: Vec<String>,
    ) -> Result<RefreshedModels, String> {
        let provider = self
            .provider_info(name)
            .ok_or_else(|| format!("no provider {name}"))?;
        Ok(RefreshedModels {
            provider,
            added,
            removed,
        })
    }

    /// List Cursor account `name` (`cursor` or an instance of it) live and keep the
    /// listing as its last; the ids it added and removed.
    async fn list_cursor(&mut self, name: &str) -> Result<(Vec<String>, Vec<String>), String> {
        let models = cursor_listing(&self.auth, name).await?;
        Ok(keep_cursor_listing(&mut self.cursor_models, name, models))
    }

    /// List ChatGPT Codex account `name` (`openai` or an instance of it) live from
    /// `/backend-api/codex/models` and keep the listing as its last; the visible ids
    /// it added and removed.
    pub(crate) async fn list_codex(
        &mut self,
        name: &str,
    ) -> Result<(Vec<String>, Vec<String>), String> {
        let Some(base_url) = self.codex_models_url.clone() else {
            return Err("codex models endpoint unavailable".into());
        };
        let p = self.auth.login_provider(name)?;
        let t = self.auth.oauth.access(&p).await?;
        let http = reqwest::Client::new();
        let models = crate::codex_models::fetch_models(
            &http,
            &base_url,
            &t.access_token,
            t.account_id.as_deref(),
        )
        .await
        .map_err(|e| format!("{name} models: {e}"))?;
        Ok(keep_codex_listing(&mut self.codex_models, name, models))
    }

    /// Drop the user `models.json` block of `name` — `None`: of every built-in and
    /// account row (a custom provider's list is its listing: name it to relist it) —
    /// and reload the catalog. One row per provider, with the ids that went or came.
    async fn reset_provider_models(
        &mut self,
        name: Option<&str>,
    ) -> Result<Vec<RefreshedModels>, String> {
        let names: Vec<String> = match name {
            Some(n) => {
                self.provider_info(n)
                    .ok_or_else(|| format!("no provider {n}"))?;
                vec![n.to_owned()]
            }
            None => self
                .list_providers()
                .into_iter()
                .filter(|p| p.builtin || p.account_of.is_some())
                .map(|p| p.name)
                .collect(),
        };
        let ids = |cat: &Catalog, n: &str| -> BTreeSet<String> {
            cat.providers()
                .find(|p| p.id == n)
                .map(|p| p.models.keys().cloned().collect())
                .unwrap_or_default()
        };
        let before: Vec<BTreeSet<String>> = names.iter().map(|n| ids(&self.catalog, n)).collect();
        for n in &names {
            crate::providers::remove_models(&self.rt.data_dir, n)?;
        }
        self.catalog_refresh.mark_self_write_user();
        // A custom provider's models are only its listing: list it again.
        for n in &names {
            if let Some(g) = self.auth.gateway(n)
                && let Err(e) = self.list_gateway(n, &g).await
            {
                tracing::warn!(provider = %n, "{e}");
            }
        }
        self.reload_catalog().await;
        names
            .iter()
            .zip(before)
            .map(|(n, before)| {
                let after = ids(&self.catalog, n);
                let added = after.difference(&before).cloned().collect();
                let removed = before.difference(&after).cloned().collect();
                self.refreshed(n, added, removed)
            })
            .collect()
    }

    /// Settings › Models › Providers: the built-in key providers, then the login kinds
    /// each followed by its account instances, then the custom providers by name (a
    /// legacy `google` row stands in for the built-in).
    fn list_providers(&self) -> Vec<ProviderInfo> {
        let mut custom: Vec<String> = self
            .auth
            .gateways
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .filter(|n| !BUILTIN_KEY_PROVIDERS.contains(&n.as_str()))
            .cloned()
            .collect();
        custom.sort();
        let logins: Vec<String> = oauth::PROVIDERS
            .iter()
            .filter(|p| !custom.iter().any(|c| *c == p.ns))
            .flat_map(|p| std::iter::once(p.ns.to_string()).chain(self.auth.instances_of(&p.ns)))
            .collect();
        BUILTIN_KEY_PROVIDERS
            .map(str::to_owned)
            .into_iter()
            .chain(logins)
            .chain(custom)
            .filter_map(|name| self.provider_info(&name))
            .collect()
    }
}

impl Agents {
    /// Make a saved custom provider live: into the gateway map (its key is read live from the
    /// vault, 162 D5), then list its models (162 D4: the same writer as Refresh). A failed listing
    /// keeps the existing list and comes back as its error. The caller reloads the catalog.
    async fn upsert_provider(
        &self,
        name: &str,
        g: &crate::providers::Gateway,
    ) -> Result<(), String> {
        self.auth
            .gateways
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_owned(), g.clone());
        self.list_gateway(name, g).await.map(drop)
    }
}

impl Agents {
    /// A mesh-copied account row on this engine: live as an instance, its sent login
    /// stored as this engine's. `Some`: what it still needs, or why the login failed.
    async fn apply_account(&mut self, row: &crate::ProviderRow) -> Option<String> {
        let kind = oauth::provider(row.account_of.as_deref()?)?;
        self.auth
            .instances
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(row.name.clone(), kind);
        if let Some(grant) = row.grant.as_deref() {
            let stored = match serde_json::from_str::<oauth::Tokens>(grant) {
                Ok(t) => self.auth.oauth.save(&row.name, &t).await,
                Err(e) => Err(e.to_string()),
            };
            if let Err(e) = stored {
                return Some(format!("saved; its login was not: {e}"));
            }
        }
        let key = crate::providers::sent_key(row).is_some()
            || self.auth.key(&row.name).is_some_and(|k| !k.is_empty());
        (!key && !self.auth.login(&row.name)).then(|| {
            format!(
                "saved, not active: no `{}` key or login here yet; log in to it here, or \
                 copy again with API keys",
                row.name
            )
        })
    }
}

impl Agents {
    /// 177: `provider`'s models with their stored limits — a custom provider's
    /// from the user `models.json` (what its listing and the user wrote), a
    /// catalog provider's from the catalog.
    fn provider_models(&self, provider: &str) -> Result<Vec<ProviderModel>, String> {
        // Cursor is not in models.dev: its rows are the account's last live listing.
        if let Some(listed) = self.cursor_models.get(provider) {
            return Ok(listed
                .iter()
                .map(|m| cursor_provider_model(&self.catalog, m))
                .collect());
        }
        if self.uses_codex_backend(provider)
            && let Some(listed) = self.codex_models.get(provider)
        {
            return Ok(listed
                .iter()
                .filter(|m| m.visible())
                .map(|m| codex_provider_model(&self.catalog, provider, m))
                .collect());
        }
        let local = self.provider_on_host(provider);
        let custom = self.auth.gateway(provider).is_some();
        let models: Vec<models::Model> = if custom {
            crate::providers::read_models(&self.rt.data_dir)?
                .remove(provider)
                .map(|p| p.models.into_values().collect())
                .unwrap_or_default()
        } else {
            self.catalog
                .providers()
                .find(|p| p.id == provider)
                .ok_or_else(|| format!("no provider {provider}"))?
                .models
                .values()
                .cloned()
                .collect()
        };
        Ok(models
            .iter()
            .map(|m| provider_model(m, local, custom))
            .collect())
    }
}

#[cfg(test)]
impl Agents {
    /// The credential bundle sessions stream with (tests point a gateway at a fake provider).
    pub(crate) fn test_auth(&self) -> &Auth {
        &self.auth
    }

    /// Which providers count as keyed (194 R1: the advisor rig's default-model setter).
    pub(crate) fn set_test_keyed(
        &mut self,
        configured: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) {
        self.configured = Arc::new(configured);
    }
}

/// A Cursor listing row of Settings' model list, its limits borrowed like
/// [`cursor_model_info`]'s.
fn cursor_provider_model(catalog: &Catalog, m: &cursor::Model) -> ProviderModel {
    match cursor_sibling(catalog, &m.id) {
        Some(near) => ProviderModel {
            id: m.id.clone(),
            name: m.name.clone(),
            ..provider_model(near, false, false)
        },
        None => ProviderModel {
            id: m.id.clone(),
            name: m.name.clone(),
            context: 0,
            output: 0,
            source: models::LimitSource::Unknown,
            assumed_context: None,
        },
    }
}

/// A live Codex listing row for Settings' model list, enriched from the catalog when present.
fn codex_provider_model(
    catalog: &Catalog,
    provider: &str,
    m: &crate::codex_models::CodexModel,
) -> ProviderModel {
    let full = format!("{provider}/{}", m.slug);
    if let Some((_, known)) = catalog.get(&full) {
        return provider_model(known, false, false);
    }
    let name = if m.display_name.is_empty() {
        m.slug.clone()
    } else {
        m.display_name.clone()
    };
    match catalog.closest(&full) {
        Some(near) => ProviderModel {
            id: m.slug.clone(),
            name,
            context: m.context_window.unwrap_or(near.limit.context),
            ..provider_model(near, false, false)
        },
        None => ProviderModel {
            id: m.slug.clone(),
            name,
            context: m.context_window.unwrap_or(0),
            output: 0,
            source: if m.context_window.unwrap_or(0) > 0 {
                models::LimitSource::Server
            } else {
                models::LimitSource::Unknown
            },
            assumed_context: None,
        },
    }
}

/// Replace `name`'s cached live Codex listing and return `(added, removed)` visible slugs.
pub(crate) fn keep_codex_listing(
    cache: &mut HashMap<String, Vec<crate::codex_models::CodexModel>>,
    name: &str,
    models: Vec<crate::codex_models::CodexModel>,
) -> (Vec<String>, Vec<String>) {
    let ids = |ms: &[crate::codex_models::CodexModel]| {
        ms.iter()
            .filter(|m| m.visible())
            .map(|m| m.slug.clone())
            .collect::<BTreeSet<_>>()
    };
    let after = ids(&models);
    let before = cache
        .insert(name.to_owned(), models)
        .map_or_else(BTreeSet::new, |b| ids(&b));
    (
        after.difference(&before).cloned().collect(),
        before.difference(&after).cloned().collect(),
    )
}

/// genai's OpenRouter base URL, shown on its Connections row and listed by Refresh.
const OPENROUTER_ENDPOINT: &str = "https://openrouter.ai/api/v1/";

/// 85 §0.9: the built-in key providers, keyed by a secret rather than a
/// providers.yaml row, in Settings › Models › Providers order.
const BUILTIN_KEY_PROVIDERS: [&str; 4] = ["google", "opencode", "opencode-go", "openrouter"];

/// A non-empty environment variable.
fn env_key(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}
