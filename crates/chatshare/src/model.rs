//! Chat-share wire types (251 §2): the owner's records, the one-time create answer, presence and
//! the two events. Guest-protocol frames live in [`crate::socket`] and [`crate::project`]; they
//! never reach the owner RPC.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a guest may do: watch, or also type into the chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ChatShareMode {
    /// Read-only live view.
    Observe,
    /// Live view plus a composer; guest messages run as capped guest turns.
    Interact,
}

impl ChatShareMode {
    /// The serde / SQL name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Interact => "interact",
        }
    }

    /// Parse the SQL name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "observe" => Some(Self::Observe),
            "interact" => Some(Self::Interact),
            _ => None,
        }
    }
}

/// Who created the share.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ChatShareCreatedBy {
    /// The owner's own press in the app.
    Ui,
    /// `chat_share`, after the owner allowed the in-person card.
    Agent,
}

impl ChatShareCreatedBy {
    /// The serde / SQL name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ui => "ui",
            Self::Agent => "agent",
        }
    }

    /// Parse the SQL name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ui" => Some(Self::Ui),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

/// Why a share ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ChatShareEndedBy {
    /// Revoked by the owner (chat, Settings, or `chat_share_revoke`).
    User,
    /// Its expiry passed.
    Expiry,
    /// Public sharing was switched off.
    SwitchOff,
    /// Stop all.
    StopAll,
    /// The shared session was deleted or moved.
    SessionDeleted,
    /// The edge stopped the chat mount.
    Edge,
}

impl ChatShareEndedBy {
    /// The serde / SQL name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Expiry => "expiry",
            Self::SwitchOff => "switch_off",
            Self::StopAll => "stop_all",
            Self::SessionDeleted => "session_deleted",
            Self::Edge => "edge",
        }
    }

    /// Parse the SQL name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "user" => Some(Self::User),
            "expiry" => Some(Self::Expiry),
            "switch_off" => Some(Self::SwitchOff),
            "stop_all" => Some(Self::StopAll),
            "session_deleted" => Some(Self::SessionDeleted),
            "edge" => Some(Self::Edge),
            _ => None,
        }
    }
}

/// A share's state as the owner sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ChatShareState {
    /// Open to guests.
    Live,
    /// The global wrong-key cap was hit; the owner must rotate the key to reopen it.
    Locked,
    /// Revoked, expired or stopped.
    Ended,
}

/// One chat share (no token, no key: safe to show anywhere in the owner's app).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ChatShare {
    /// UUIDv7.
    pub id: String,
    /// The shared chat's `SessionId`.
    pub session: String,
    /// Observe or interact.
    pub mode: ChatShareMode,
    /// The tool ceiling of guest turns; `None` iff observe.
    pub ceiling: Option<tools::Risk>,
    /// Guests must enter the access key.
    pub key_required: bool,
    /// The owner's note ("for Ana").
    pub label: Option<String>,
    /// `chat.<name>.<domain>` (no token).
    pub host: String,
    /// Unix ms.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub created_ms: u64,
    /// Unix ms.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expires_ms: u64,
    /// Unix ms, once ended.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub ended_ms: Option<u64>,
    /// Why it ended.
    pub ended_by: Option<ChatShareEndedBy>,
    /// The app or an agent (after the owner's approval).
    pub created_by: ChatShareCreatedBy,
    /// Live, locked or ended.
    pub state: ChatShareState,
    /// Distinct guests with a live socket.
    pub viewers: u32,
}

/// `chat_share_create` / `chat_share_rotate_key` answer: the only place the key appears.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ChatShareCreated {
    /// The record.
    pub share: ChatShare,
    /// `https://chat.<name>.<domain>/c/#<token>`; again later through `chat_share_link`.
    pub url: String,
    /// `ABCD-EFGH`; shown once, never again. `None` = key off.
    pub key: Option<String>,
}

/// `chat_share_link` answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ChatShareLink {
    /// The guest link with its token.
    pub url: String,
}

/// One guest present on a share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ChatShareViewer {
    /// `g_` + 8 hex, random per join.
    pub guest: String,
    /// The display name the guest picked.
    pub name: String,
    /// First socket of this join, Unix ms.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since_ms: u64,
    /// Open sockets (tabs).
    pub sockets: u32,
}

/// Event `chatshare.changed@1`: the full record after any change (create, end, lock, rotate).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct ChatShareChanged {
    /// The record.
    pub share: ChatShare,
}

impl wire::WireEvent for ChatShareChanged {
    const TOPIC: &'static str = "chatshare.changed";
    /// Who the owner shared a chat with is the owner's business, not an external plugin's.
    const EXPOSURE: wire::Exposure = wire::Exposure::Private;
}

/// Event `chatshare.presence@1`: at most one per second per share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct ChatSharePresence {
    /// The share id.
    pub share: String,
    /// The shared chat's `SessionId`.
    pub session: String,
    /// Guests present.
    pub viewers: Vec<ChatShareViewer>,
    /// `viewers.len()`.
    pub count: u32,
}

impl wire::WireEvent for ChatSharePresence {
    const TOPIC: &'static str = "chatshare.presence";
    const EXPOSURE: wire::Exposure = wire::Exposure::Private;
}
