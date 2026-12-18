//! The [`MailBackend`] trait every account kind implements (CONTRACT.md §2) and the
//! protocol-neutral types it speaks. JMAP lives in [`crate::jmap`], IMAP/SMTP in
//! [`crate::imap`]; the tools ([`crate::tools`]) only ever see this trait.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::AccountKind;

/// Everything a backend can fail with. [`MailError::user_message`] is what the model reads.
#[derive(Debug, thiserror::Error)]
pub enum MailError {
    /// The account's configuration is unusable (missing field, literal password, unknown name).
    #[error("{0}")]
    Config(String),
    /// The server refused the credentials (HTTP 401/403, IMAP `NO [AUTHENTICATIONFAILED]`).
    #[error("authentication failed: {0}")]
    Auth(String),
    /// The vault is sealed or the referenced secret does not exist.
    #[error("{0}")]
    Secret(String),
    /// No such message, mailbox or attachment.
    #[error("not found: {0}")]
    NotFound(String),
    /// The server could not be reached (DNS, TCP, TLS, timeout).
    #[error("could not reach the mail server: {0}")]
    Network(String),
    /// The server answered something this client cannot use.
    #[error("mail server error: {0}")]
    Protocol(String),
    /// The backend does not do this (yet), e.g. the IMAP backend before its lane lands.
    #[error("{0}")]
    Unsupported(String),
    /// Anything else.
    #[error("{0}")]
    Other(String),
}

impl MailError {
    /// One sentence for the model and the Settings UI: what went wrong and what the user can do.
    #[must_use]
    pub fn user_message(&self) -> String {
        match self {
            Self::Auth(m) => format!(
                "The mail server rejected the account's credentials ({m}). Ask the user to check \
                 the username and the vault secret in Settings › Mail (an app password, not the \
                 web login, for Fastmail/Gmail/iCloud)."
            ),
            Self::Secret(m) => format!(
                "{m}. Ask the user to unlock the vault or re-enter the password in Settings › Mail."
            ),
            other => other.to_string(),
        }
    }
}

/// Shorthand for backend results.
pub type MailResult<T> = Result<T, MailError>;

/// One mailbox/folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MailboxInfo {
    /// Backend id: the JMAP mailbox id, or the IMAP folder path.
    pub id: String,
    /// Display name (the last path segment for IMAP).
    pub name: String,
    /// Full path with `/` separators when the backend has hierarchy (`Archive/2026`).
    pub path: String,
    /// RFC 8621 / RFC 6154 role, lower case: `inbox`, `sent`, `drafts`, `trash`, `junk`, `archive`, `all`, `flagged`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Message count, when the server reports it cheaply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u32>,
    /// Unread count, when the server reports it cheaply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<u32>,
}

/// Narrowing for [`MailBackend::list`]. Every field is optional; all given fields must match.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Filter {
    /// `true`: only unread; `false`: only read.
    #[serde(default)]
    pub unread: Option<bool>,
    /// Sender address or name substring.
    #[serde(default)]
    pub from: Option<String>,
    /// Received at or after.
    #[serde(default)]
    pub since: Option<DateTime<Utc>>,
    /// Received before.
    #[serde(default)]
    pub until: Option<DateTime<Utc>>,
    /// `true`: only with attachments; `false`: only without.
    #[serde(default)]
    pub has_attachment: Option<bool>,
}

/// One page request: newest first, `limit` items after `cursor` (from the previous page's
/// [`Listing::next_cursor`]; `None` = the first page). Cursors are opaque and backend-specific.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Page {
    /// Items per page, 1..=100.
    pub limit: u32,
    /// Continue after this cursor.
    #[serde(default)]
    pub cursor: Option<String>,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            limit: 20,
            cursor: None,
        }
    }
}

/// A mailbox address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Address {
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `local@domain`.
    pub email: String,
}

impl Address {
    /// A bare address.
    pub fn new(email: impl Into<String>) -> Self {
        Self {
            name: None,
            email: email.into(),
        }
    }

    /// `Name <email>` or `email`.
    #[must_use]
    pub fn display(&self) -> String {
        match self.name.as_deref().filter(|n| !n.trim().is_empty()) {
            Some(n) => format!("{n} <{}>", self.email),
            None => self.email.clone(),
        }
    }

    /// Parse `Name <a@b>`, `<a@b>` or `a@b`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if let (Some(lt), true) = (s.rfind('<'), s.ends_with('>')) {
            let email = s[lt + 1..s.len() - 1].trim();
            let name = s[..lt].trim().trim_matches('"').trim();
            return email.contains('@').then(|| Self {
                name: (!name.is_empty()).then(|| name.to_owned()),
                email: email.to_owned(),
            });
        }
        (s.contains('@') && !s.contains(char::is_whitespace)).then(|| Self::new(s))
    }
}

/// A message in a listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Summary {
    /// Backend message id (JMAP email id; IMAP `<mailbox>:<uidvalidity>:<uid>`), stable for
    /// [`MailBackend::get`] and the mutating calls.
    pub id: String,
    /// Conversation id when the backend has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Mailboxes holding it (ids).
    #[serde(default)]
    pub mailbox_ids: Vec<String>,
    /// Sender(s).
    #[serde(default)]
    pub from: Vec<Address>,
    /// Primary recipients.
    #[serde(default)]
    pub to: Vec<Address>,
    /// Subject, decoded.
    #[serde(default)]
    pub subject: String,
    /// When the server received it.
    pub received_at: DateTime<Utc>,
    /// Up to ~256 chars of body text.
    #[serde(default)]
    pub preview: String,
    /// `$seen`.
    #[serde(default)]
    pub seen: bool,
    /// `$flagged`.
    #[serde(default)]
    pub flagged: bool,
    /// Has a non-inline attachment.
    #[serde(default)]
    pub has_attachment: bool,
    /// Size in bytes.
    #[serde(default)]
    pub size: u64,
}

/// One page of [`Summary`]s.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Listing {
    /// Newest first.
    pub items: Vec<Summary>,
    /// Pass as [`Page::cursor`] for the next page; `None` at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Total matches when the server says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

/// Attachment metadata on a [`Message`]; bytes come from [`MailBackend::attachment`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentMeta {
    /// Pass to [`MailBackend::attachment`]: the JMAP blob id, or the IMAP MIME part number.
    pub part: String,
    /// File name, when the sender gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// MIME type.
    pub mime: String,
    /// Size in bytes (encoded size when the server knows nothing better).
    #[serde(default)]
    pub size: u64,
    /// `Content-Disposition: inline` (images in the HTML).
    #[serde(default)]
    pub inline: bool,
}

/// A full message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Message {
    /// Listing fields.
    #[serde(flatten)]
    pub summary: Summary,
    /// Carbon copy.
    #[serde(default)]
    pub cc: Vec<Address>,
    /// Blind copy (only on messages this account sent or drafted).
    #[serde(default)]
    pub bcc: Vec<Address>,
    /// `Reply-To`.
    #[serde(default)]
    pub reply_to: Vec<Address>,
    /// `Message-ID` values without angle brackets.
    #[serde(default)]
    pub message_id: Vec<String>,
    /// `In-Reply-To` values without angle brackets.
    #[serde(default)]
    pub in_reply_to: Vec<String>,
    /// `References` values without angle brackets.
    #[serde(default)]
    pub references: Vec<String>,
    /// `Date:` header (the sender's clock).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<DateTime<Utc>>,
    /// Other headers worth showing (`List-Unsubscribe`, `Authentication-Results`, ...), name/value.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// The `text/plain` body, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The `text/html` body converted to plain text, when there is no `text/plain` body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_as_text: Option<String>,
    /// Attachments (inline images included, flagged `inline`).
    #[serde(default)]
    pub attachments: Vec<AttachmentMeta>,
}

/// An outgoing message for [`MailBackend::send`] / [`MailBackend::save_draft`]. `From` is the
/// account's `address` / `display_name`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Draft {
    /// Primary recipients.
    #[serde(default)]
    pub to: Vec<Address>,
    /// Carbon copy.
    #[serde(default)]
    pub cc: Vec<Address>,
    /// Blind copy.
    #[serde(default)]
    pub bcc: Vec<Address>,
    /// Subject.
    #[serde(default)]
    pub subject: String,
    /// Plain-text body (always sent).
    #[serde(default)]
    pub text: String,
    /// Optional HTML alternative.
    #[serde(default)]
    pub html: Option<String>,
    /// Local files to attach.
    #[serde(default)]
    pub attachments: Vec<PathBuf>,
    /// `In-Reply-To` message id, without angle brackets.
    #[serde(default)]
    pub in_reply_to: Option<String>,
    /// `References` message ids, without angle brackets, oldest first.
    #[serde(default)]
    pub references: Vec<String>,
}

impl Draft {
    /// Every recipient (to, cc, bcc).
    pub fn recipients(&self) -> impl Iterator<Item = &Address> {
        self.to.iter().chain(&self.cc).chain(&self.bcc)
    }
}

/// What changed since a state token ([`MailBackend::changes`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Changes {
    /// New messages (any mailbox).
    pub created: Vec<String>,
    /// Messages whose flags or mailboxes changed.
    pub updated: Vec<String>,
    /// Messages gone.
    pub destroyed: Vec<String>,
    /// Pass back as `since_state` next time.
    pub new_state: String,
    /// More changes are waiting: call again with `new_state` at once.
    #[serde(default)]
    pub has_more: bool,
}

/// The answer of [`MailBackend::test`] and the `mail_account_test` RPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountHealth {
    /// Signed in and listed mailboxes.
    pub ok: bool,
    /// The account's protocol.
    pub kind: AccountKind,
    /// The server talked to (JMAP API URL, or `imap.host:port`).
    pub server: String,
    /// Mailbox count when `ok`.
    #[serde(default)]
    pub mailboxes: u32,
    /// Why not `ok`, as [`MailError::user_message`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl AccountHealth {
    /// A failed check.
    #[must_use]
    pub fn failed(kind: AccountKind, server: impl Into<String>, e: &MailError) -> Self {
        Self {
            ok: false,
            kind,
            server: server.into(),
            mailboxes: 0,
            error: Some(e.user_message()),
        }
    }
}

/// One mail account's protocol client. Implementations are cheap to share (`Arc`) and
/// internally synchronised; every method is safe to call concurrently.
///
/// Mailbox arguments accept a mailbox id, its full path, its name, or its role (`inbox`,
/// `sent`, `drafts`, `trash`, `junk`, `archive`), case-insensitive, resolved in that order.
#[async_trait::async_trait]
pub trait MailBackend: Send + Sync {
    /// The protocol.
    fn kind(&self) -> AccountKind;

    /// Every mailbox, inbox first, then by path.
    async fn mailboxes(&self) -> MailResult<Vec<MailboxInfo>>;

    /// Messages in `mailbox` matching `filter`, newest first.
    async fn list(&self, mailbox: &str, filter: &Filter, page: &Page) -> MailResult<Listing>;

    /// Full-text search across all mailboxes (subject, addresses, body), newest first.
    async fn search(&self, query: &str, page: &Page) -> MailResult<Listing>;

    /// One message with bodies and attachment metadata. Does not mark it read.
    async fn get(&self, id: &str) -> MailResult<Message>;

    /// The decoded bytes of attachment `part` of message `id`.
    async fn attachment(&self, id: &str, part: &str) -> MailResult<Vec<u8>>;

    /// Send `draft` from the account's address and keep a copy in Sent; the sent message's id.
    async fn send(&self, draft: &Draft) -> MailResult<String>;

    /// Store `draft` in Drafts (`$draft`, `$seen`); the draft's id.
    async fn save_draft(&self, draft: &Draft) -> MailResult<String>;

    /// Move messages to `mailbox` (removed from every other mailbox).
    async fn move_to(&self, ids: &[String], mailbox: &str) -> MailResult<()>;

    /// Set or clear `$seen` / `$flagged`; `None` leaves a flag alone.
    async fn set_flags(
        &self,
        ids: &[String],
        seen: Option<bool>,
        flagged: Option<bool>,
    ) -> MailResult<()>;

    /// Move messages to Trash (the `trash` role mailbox). Never expunges.
    async fn delete(&self, ids: &[String]) -> MailResult<()>;

    /// Messages created/updated/destroyed since `since_state`. `None` returns the current
    /// state with no ids (the inbound lane's baseline). A state the server no longer knows is
    /// [`MailError::Protocol`] with `cannotCalculateChanges` in the text; re-baseline with `None`.
    async fn changes(&self, since_state: Option<&str>) -> MailResult<Changes>;

    /// Sign in and list mailboxes; never errors (a failure is `ok: false`).
    async fn test(&self) -> AccountHealth;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_addresses() {
        assert_eq!(
            Address::parse("Ada Lovelace <ada@example.com>"),
            Some(Address {
                name: Some("Ada Lovelace".into()),
                email: "ada@example.com".into()
            })
        );
        assert_eq!(
            Address::parse("\"Bob\" <b@x.io>").unwrap().name.as_deref(),
            Some("Bob")
        );
        assert_eq!(Address::parse(" c@x.io ").unwrap(), Address::new("c@x.io"));
        assert_eq!(Address::parse("not an address"), None);
        assert_eq!(Address::parse("Nobody <>"), None);
        assert_eq!(
            Address::parse("Ada <ada@example.com>").unwrap().display(),
            "Ada <ada@example.com>"
        );
    }
}
