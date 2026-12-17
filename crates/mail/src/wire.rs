//! Events the mail plugin declares (CONTRACT.md §6).

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Event `mail.new`: a message arrived in a watched mailbox. Produced by the inbound lane
/// (one per new message after its baseline, never for the backlog); Attention and routines
/// consume it. Subject and sender are untrusted text. Private: external plugins never see mail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct MailNew {
    /// The account's `name`.
    pub account: String,
    /// The mailbox it arrived in (role when it has one, e.g. `inbox`, else the path).
    pub mailbox: String,
    /// Message id for `mail_read` (with `account`).
    pub id: String,
    /// Sender, `Name <addr>`.
    pub from: String,
    /// Subject.
    pub subject: String,
    /// Server receive time.
    pub received_at: DateTime<Utc>,
}

impl wire::WireEvent for MailNew {
    const TOPIC: &'static str = "mail.new";
    /// The user's mail: owner consumers only.
    const EXPOSURE: wire::Exposure = wire::Exposure::Private;
}
