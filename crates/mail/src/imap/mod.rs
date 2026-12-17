//! IMAP (read) + SMTP (send) backend. Owned by the IMAP lane, which replaces this module; the
//! constructor signature and the [`MailBackend`] impl are the contract (CONTRACT.md §2, §3).

use crate::backend::{
    AccountHealth, Changes, Draft, Filter, Listing, MailBackend, MailError, MailResult,
    MailboxInfo, Message, Page,
};
use crate::config::{AccountConfig, AccountKind};

const NOT_BUILT: &str = "the IMAP/SMTP mail backend is not built yet; use a JMAP account";

/// An IMAP/SMTP account.
pub struct ImapBackend {
    server: String,
}

impl ImapBackend {
    /// Connect and sign in to `account.imap` with `password` (the resolved vault secret).
    pub async fn connect(account: &AccountConfig, password: &str) -> MailResult<Self> {
        let _ = (account, password);
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
}

#[async_trait::async_trait]
impl MailBackend for ImapBackend {
    fn kind(&self) -> AccountKind {
        AccountKind::Imap
    }
    async fn mailboxes(&self) -> MailResult<Vec<MailboxInfo>> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn list(&self, _: &str, _: &Filter, _: &Page) -> MailResult<Listing> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn search(&self, _: &str, _: &Page) -> MailResult<Listing> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn get(&self, _: &str) -> MailResult<Message> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn attachment(&self, _: &str, _: &str) -> MailResult<Vec<u8>> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn send(&self, _: &Draft) -> MailResult<String> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn save_draft(&self, _: &Draft) -> MailResult<String> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn move_to(&self, _: &[String], _: &str) -> MailResult<()> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn set_flags(&self, _: &[String], _: Option<bool>, _: Option<bool>) -> MailResult<()> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn delete(&self, _: &[String]) -> MailResult<()> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn changes(&self, _: Option<&str>) -> MailResult<Changes> {
        Err(MailError::Unsupported(NOT_BUILT.into()))
    }
    async fn test(&self) -> AccountHealth {
        AccountHealth::failed(
            AccountKind::Imap,
            self.server.clone(),
            &MailError::Unsupported(NOT_BUILT.into()),
        )
    }
}
