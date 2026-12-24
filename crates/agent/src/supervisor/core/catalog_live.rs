// Live model catalog supervisor methods (design 256).
// Spliced into `supervisor` by `crates/agent/src/supervisor/core/mod.rs`.

impl Agents {
    /// Current `models.dev` catalog status snapshot (read-only, no network).
    fn model_catalog_status(&self) -> crate::ModelCatalogStatus {
        self.catalog_refresh
            .status(&self.catalog, &self.cfg.model_catalog)
    }

    /// URL to fetch `models.dev` from: test override, else `cfg.model_catalog.effective_url()`.
    fn effective_catalog_url(&self) -> String {
        self.catalog_url_override
            .clone()
            .unwrap_or_else(|| self.cfg.model_catalog.effective_url().to_owned())
    }

    /// Finish a live `models.dev` refresh after the off-mailbox HTTP fetch returned `outcome`:
    /// reload the catalog if `Updated`, compute per-provider diff against `before`, persist
    /// `last_diff` when non-empty, and return the full result.
    async fn finish_live_catalog_refresh(
        &mut self,
        before: Arc<Catalog>,
        outcome: crate::catalog_refresh::CatalogFetchOutcome,
    ) -> crate::ModelCatalogRefreshResult {
        match outcome {
            crate::catalog_refresh::CatalogFetchOutcome::Updated { fetched_at_ms, .. } => {
                self.reload_catalog().await;
                let diff = models::catalog_live::diff_catalogs(&before, &self.catalog);
                if !diff.is_empty() {
                    self.catalog_refresh
                        .record_diff(fetched_at_ms, diff.clone());
                }
                crate::ModelCatalogRefreshResult {
                    outcome: models::catalog_live::CatalogRefreshOutcome::Updated,
                    diff,
                    status: self.model_catalog_status(),
                }
            }
            crate::catalog_refresh::CatalogFetchOutcome::NotModified { .. } => {
                crate::ModelCatalogRefreshResult {
                    outcome: models::catalog_live::CatalogRefreshOutcome::NotModified,
                    diff: Vec::new(),
                    status: self.model_catalog_status(),
                }
            }
        }
    }

    /// Whether `refresh_provider_models(name)` takes the keyless login path: a login kind
    /// or account with no API key that is neither Cursor nor a ChatGPT Codex login. Mirrors
    /// the match order in `refresh_provider_models`.
    fn refreshes_from_catalog(&self, name: &str) -> bool {
        self.login_kind(name).is_some_and(|kind| {
            let ns: &str = &kind.ns;
            ns != "cursor"
                && !(ns == "openai" && self.uses_codex_backend(name))
                && self.login_kind_key(name).is_none()
        })
    }

    /// Refresh a subscription / login-only provider (`anthropic`, `anthropic-work`, `xai`, ...)
    /// that has no API key: fetches the live `models.dev` catalog (never touching or dropping
    /// user `models.json` entries), reloads the catalog, and returns `RefreshedModels` for `name`
    /// with its per-provider `(added, removed)` diff.
    async fn refresh_login_provider_from_catalog(
        &mut self,
        name: &str,
    ) -> Result<RefreshedModels, String> {
        self.refresh_login_providers_from_catalog(&[name.to_owned()])
            .await
            .pop()
            .unwrap_or_else(|| Err(format!("no provider {name}")))
    }

    /// [`Self::refresh_login_provider_from_catalog`] for several rows with ONE `models.dev`
    /// fetch: every row's diff is taken against the same pre-fetch catalog. One reply per
    /// name, in order; a failed fetch fails every row with the same message.
    async fn refresh_login_providers_from_catalog(
        &mut self,
        names: &[String],
    ) -> Vec<Result<RefreshedModels, String>> {
        let before = self.catalog.clone();
        let url = self.effective_catalog_url();
        let outcome = match self.catalog_refresh.fetch_and_persist(&url).await {
            Ok(o) => o,
            Err(e) => return names.iter().map(|_| Err(e.clone())).collect(),
        };
        let _ = self
            .finish_live_catalog_refresh(before.clone(), outcome)
            .await;
        names
            .iter()
            .map(|name| {
                let (added, removed) =
                    models::catalog_live::diff_provider(&before, &self.catalog, name);
                self.refreshed(name, added, removed)
            })
            .collect()
    }

    /// Reload the catalog after the file watcher detected an external edit to
    /// `<data_dir>/models.dev.json` or `<data_dir>/models.json`.
    async fn reload_catalog_from_disk(&mut self) {
        tracing::info!("reloading model catalog after disk change");
        self.reload_catalog().await;
    }

    /// Test seam: pin the `models.dev` fetch URL to a local `wiremock` server.
    #[cfg(test)]
    pub(crate) fn set_test_catalog_url(&mut self, url: Option<String>) {
        self.catalog_url_override = url;
    }
}
