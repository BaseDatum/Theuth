// Live model catalog supervisor methods (design 255).
// Spliced into `supervisor` by `crates/agent/src/supervisor/core/mod.rs`.
//
// **FROZEN CONTRACT (L3 owns implementation of `todo!()` bodies).**

impl Agents {
    /// Current `models.dev` catalog status snapshot (read-only, no network).
    fn model_catalog_status(&self) -> crate::ModelCatalogStatus {
        todo!("L3: implement Agents::model_catalog_status")
    }

    /// URL to fetch `models.dev` from: test override, else `cfg.model_catalog.effective_url()`.
    fn effective_catalog_url(&self) -> String {
        todo!("L3: implement Agents::effective_catalog_url")
    }

    /// Finish a live `models.dev` refresh after the off-mailbox HTTP fetch returned `outcome`:
    /// reload the catalog if `Updated` (or if the active source changed), compute per-provider
    /// diff against `before`, persist `last_diff` when non-empty, and return the full result.
    async fn finish_live_catalog_refresh(
        &mut self,
        before: Arc<Catalog>,
        outcome: crate::catalog_refresh::CatalogFetchOutcome,
    ) -> crate::ModelCatalogRefreshResult {
        todo!("L3: implement Agents::finish_live_catalog_refresh")
    }

    /// Refresh a subscription / login-only provider (`anthropic`, `anthropic-work`, `xai`, ...)
    /// that has no API key: fetches the live `models.dev` catalog (never touching or dropping
    /// user `models.json` entries), reloads the catalog, and returns `RefreshedModels` for `name`
    /// with its per-provider `(added, removed)` diff.
    async fn refresh_login_provider_from_catalog(
        &mut self,
        name: &str,
    ) -> Result<RefreshedModels, String> {
        todo!("L3: implement Agents::refresh_login_provider_from_catalog")
    }

    /// Reload the catalog after the file watcher detected an external edit to
    /// `<data_dir>/models.dev.json` or `<data_dir>/models.json`.
    async fn reload_catalog_from_disk(&mut self) {
        todo!("L3: implement Agents::reload_catalog_from_disk")
    }

    /// Test seam: pin the `models.dev` fetch URL to a local `wiremock` server.
    #[cfg(test)]
    pub(crate) fn set_test_catalog_url(&mut self, url: Option<String>) {
        self.catalog_url_override = url;
    }
}
