//! Account name → backend (CONTRACT.md §3). Accounts come from `mail.accounts` at start and
//! change live through the `mail_account_put` / `mail_account_delete` RPCs, which also rewrite
//! `mail.accounts` in `config.yaml`. Backends connect lazily on first use and are dropped when
//! their account changes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::RwLock;

use crate::backend::{AccountHealth, MailBackend, MailError, MailResult};
use crate::config::{AccountConfig, AccountKind};

/// Resolves the vault secret an account's `password` names.
#[async_trait::async_trait]
pub trait SecretSource: Send + Sync {
    /// The value of secret `name`.
    async fn secret(&self, name: &str) -> MailResult<String>;
}

/// The engine's vault ([`secrets::handle`]).
pub struct VaultSecrets(pub runtime::Runtime);

#[async_trait::async_trait]
impl SecretSource for VaultSecrets {
    async fn secret(&self, name: &str) -> MailResult<String> {
        let Some(vault) = secrets::handle(&self.0).await else {
            return Err(MailError::Secret(match secrets::sealed() {
                Some(e) => e.to_string(),
                None => "the secrets vault is not available".into(),
            }));
        };
        vault
            .get(name, 0)
            .map(|v| v.as_str().to_owned())
            .ok_or_else(|| MailError::Secret(format!("vault secret `{name}` does not exist")))
    }
}

/// Fixed secrets for tests and tooling.
#[derive(Default)]
pub struct StaticSecrets(pub HashMap<String, String>);

#[async_trait::async_trait]
impl SecretSource for StaticSecrets {
    async fn secret(&self, name: &str) -> MailResult<String> {
        self.0
            .get(name)
            .cloned()
            .ok_or_else(|| MailError::Secret(format!("vault secret `{name}` does not exist")))
    }
}

/// A boxed `Send` future.
pub type BoxFuture<T> = std::pin::Pin<Box<dyn Future<Output = T> + Send>>;

/// Builds a backend for an account given its resolved password. The default is [`connect`];
/// tests swap in fakes.
pub type Connector =
    Arc<dyn Fn(AccountConfig, String) -> BoxFuture<MailResult<Arc<dyn MailBackend>>> + Send + Sync>;

/// Connect `account` with `password` using the backend for its `kind`.
pub async fn connect(account: AccountConfig, password: String) -> MailResult<Arc<dyn MailBackend>> {
    account.validate()?;
    Ok(match account.kind {
        AccountKind::Jmap => {
            Arc::new(crate::jmap::JmapBackend::connect(&account, &password).await?)
        }
        AccountKind::Imap => {
            Arc::new(crate::imap::ImapBackend::connect(&account, &password).await?)
        }
    })
}

/// The live account table.
pub struct MailRegistry {
    accounts: RwLock<Vec<AccountConfig>>,
    backends: tokio::sync::Mutex<HashMap<String, Arc<dyn MailBackend>>>,
    secrets: Arc<dyn SecretSource>,
    connector: Connector,
    config_path: Option<PathBuf>,
}

impl MailRegistry {
    /// A registry over `accounts` (invalid ones are kept and fail at use with their reason).
    /// `config_path` is the `config.yaml` that [`MailRegistry::put`] / [`MailRegistry::delete`]
    /// rewrite; `None` keeps changes in memory (tests).
    pub fn new(
        accounts: Vec<AccountConfig>,
        secrets: Arc<dyn SecretSource>,
        config_path: Option<PathBuf>,
    ) -> Self {
        Self {
            accounts: RwLock::new(accounts),
            backends: tokio::sync::Mutex::new(HashMap::new()),
            secrets,
            connector: Arc::new(|a, p| Box::pin(connect(a, p))),
            config_path,
        }
    }

    /// Replace how backends are built (tests).
    #[must_use]
    pub fn with_connector(mut self, connector: Connector) -> Self {
        self.connector = connector;
        self
    }

    /// Every account, in config order.
    #[must_use]
    pub fn accounts(&self) -> Vec<AccountConfig> {
        self.accounts.read().clone()
    }

    /// The account called `name`; `None` = the first (default) account.
    pub fn account(&self, name: Option<&str>) -> MailResult<AccountConfig> {
        let accounts = self.accounts.read();
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        match name {
            Some(n) => accounts
                .iter()
                .find(|a| a.name == n)
                .cloned()
                .ok_or_else(|| {
                    let known: Vec<&str> = accounts.iter().map(|a| a.name.as_str()).collect();
                    MailError::Config(format!(
                        "no mail account `{n}`; configured: {}",
                        if known.is_empty() {
                            "none".to_owned()
                        } else {
                            known.join(", ")
                        }
                    ))
                }),
            None => accounts.first().cloned().ok_or_else(|| {
                MailError::Config(
                    "no mail account is configured; ask the user to add one in Settings › Mail"
                        .into(),
                )
            }),
        }
    }

    /// The connected backend for account `name` (`None` = default), connecting on first use.
    pub async fn backend(
        &self,
        name: Option<&str>,
    ) -> MailResult<(AccountConfig, Arc<dyn MailBackend>)> {
        let account = self.account(name)?;
        let mut backends = self.backends.lock().await;
        if let Some(b) = backends.get(&account.name) {
            return Ok((account, b.clone()));
        }
        account.validate()?;
        let secret = account
            .secret_name()
            .ok_or_else(|| MailError::Config("password is not a vault reference".into()))?;
        let password = self.secrets.secret(secret).await?;
        let b = (self.connector)(account.clone(), password).await?;
        backends.insert(account.name.clone(), b.clone());
        Ok((account, b))
    }

    /// Drop a cached backend so the next call reconnects (after an auth failure).
    pub async fn forget(&self, name: &str) {
        self.backends.lock().await.remove(name);
    }

    /// Add or replace (by `name`) an account, persist `mail.accounts`, drop its cached backend.
    pub async fn put(&self, account: AccountConfig) -> MailResult<()> {
        account.validate()?;
        let name = account.name.clone();
        let all = {
            let mut accounts = self.accounts.write();
            match accounts.iter_mut().find(|a| a.name == name) {
                Some(slot) => *slot = account,
                None => accounts.push(account),
            }
            accounts.clone()
        };
        self.forget(&name).await;
        self.persist(&all)
    }

    /// Remove an account; `false` if there was none. Persists `mail.accounts`.
    pub async fn delete(&self, name: &str) -> MailResult<bool> {
        let (removed, all) = {
            let mut accounts = self.accounts.write();
            let before = accounts.len();
            accounts.retain(|a| a.name != name);
            (accounts.len() != before, accounts.clone())
        };
        self.forget(name).await;
        if removed {
            self.persist(&all)?;
        }
        Ok(removed)
    }

    /// Connect (fresh, never cached) and run [`MailBackend::test`].
    pub async fn test(&self, name: &str) -> AccountHealth {
        let account = match self.account(Some(name)) {
            Ok(a) => a,
            Err(e) => return AccountHealth::failed(crate::config::AccountKind::Jmap, "", &e),
        };
        let server = match account.kind {
            AccountKind::Jmap => account.jmap_session_base(),
            AccountKind::Imap => account
                .imap
                .as_ref()
                .map(|i| format!("{}:{}", i.host, i.port))
                .unwrap_or_default(),
        };
        let connected = async {
            account.validate()?;
            let secret = account
                .secret_name()
                .ok_or_else(|| MailError::Config("password is not a vault reference".into()))?;
            let password = self.secrets.secret(secret).await?;
            (self.connector)(account.clone(), password).await
        }
        .await;
        match connected {
            Ok(b) => {
                let health = b.test().await;
                if health.ok {
                    self.backends.lock().await.insert(account.name.clone(), b);
                }
                health
            }
            Err(e) => AccountHealth::failed(account.kind, server, &e),
        }
    }

    fn persist(&self, all: &[AccountConfig]) -> MailResult<()> {
        let Some(path) = &self.config_path else {
            return Ok(());
        };
        // JSON is YAML flow syntax: one line, no quoting surprises, comments elsewhere kept.
        let value = serde_json::to_string(all).map_err(|e| MailError::Other(e.to_string()))?;
        runtime::write_config_value(path, "mail", "accounts", &value)
            .map_err(|e| MailError::Other(format!("write {}: {e}", path.display())))
    }
}
