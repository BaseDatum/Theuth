//! Owner-only RPCs behind Settings › Mail (CONTRACT.md §5). Over these methods an account's
//! `password` is the bare vault secret NAME (the UI stores the password in the vault first);
//! `config.yaml` keeps `{{secret:NAME}}`.

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, failed, owner};

use crate::backend::AccountHealth;
use crate::config::{AccountConfig, TlsMode};
use crate::tls::{CertFingerprint, ProbeProtocol};

fn registry() -> RpcResult<std::sync::Arc<crate::MailRegistry>> {
    crate::registry_handle()
        .ok_or_else(|| failed("mail is not running in this engine (mail.enabled is false)"))
}

/// Mail account management owned by the `mail` plugin.
#[rpc_core_macros::rpc_descriptors(owner = "mail", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait MailApi {
    /// Every configured account, in order (the first is the tools' default); `password` is the
    /// vault secret name.
    #[method(name = "mail_account_list", with_extensions)]
    async fn mail_account_list(&self) -> RpcResult<Vec<AccountConfig>>;

    /// Add or replace (by `name`) an account, live and in `config.yaml`. `password` is the name
    /// of a vault secret the caller already stored; a literal password is refused.
    #[method(name = "mail_account_put", with_extensions)]
    async fn mail_account_put(&self, account: AccountConfig) -> RpcResult<()>;

    /// Remove an account (live and in `config.yaml`); `false` when there was none. The vault
    /// secret is left alone.
    #[method(name = "mail_account_delete", with_extensions)]
    async fn mail_account_delete(&self, name: String) -> RpcResult<bool>;

    /// Connect to a configured account's server, sign in and count its mailboxes.
    #[method(name = "mail_account_test", with_extensions)]
    async fn mail_account_test(&self, name: String) -> RpcResult<AccountHealth>;

    /// Connect to an IMAP or SMTP server (implicit TLS or STARTTLS) without sending credentials
    /// and return its leaf certificate's DER SHA-256 fingerprint for the user to confirm and pin.
    #[method(name = "mail_cert_fingerprint", with_extensions)]
    async fn mail_cert_fingerprint(
        &self,
        host: String,
        port: u16,
        tls: TlsMode,
        protocol: Option<ProbeProtocol>,
    ) -> RpcResult<CertFingerprint>;
}

#[async_trait]
impl MailApiServer for Server {
    async fn mail_account_list(&self, ext: &Extensions) -> RpcResult<Vec<AccountConfig>> {
        owner(ext)?;
        Ok(registry()?
            .accounts()
            .iter()
            .map(AccountConfig::to_rpc)
            .collect())
    }

    async fn mail_account_put(&self, ext: &Extensions, account: AccountConfig) -> RpcResult<()> {
        owner(ext)?;
        let account = account.from_rpc().map_err(|e| failed(e.user_message()))?;
        registry()?
            .put(account)
            .await
            .map_err(|e| failed(e.user_message()))
    }

    async fn mail_account_delete(&self, ext: &Extensions, name: String) -> RpcResult<bool> {
        owner(ext)?;
        registry()?
            .delete(&name)
            .await
            .map_err(|e| failed(e.user_message()))
    }

    async fn mail_account_test(&self, ext: &Extensions, name: String) -> RpcResult<AccountHealth> {
        owner(ext)?;
        Ok(registry()?.test(&name).await)
    }

    async fn mail_cert_fingerprint(
        &self,
        ext: &Extensions,
        host: String,
        port: u16,
        tls: TlsMode,
        protocol: Option<ProbeProtocol>,
    ) -> RpcResult<CertFingerprint> {
        owner(ext)?;
        crate::tls::probe_cert_fingerprint(&host, port, tls, protocol.unwrap_or_default())
            .await
            .map_err(|e| failed(e.user_message()))
    }
}

/// Build this plugin's RPC module (account management and deprecated inbound item RPCs).
#[must_use]
pub fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::merge_described([
        rpc_core::DescribedModule::new(MailApiServer::into_rpc(server.clone()), rpc_descriptors())
            .expect("mail RPC descriptors"),
        crate::inbound::rpc::rpc_module(server),
    ])
    .expect("mail RPC modules")
}
