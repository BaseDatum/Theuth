//! The engine ↔ desktop token round trip (CONTRACT.md §4). The engine publishes
//! [`M365TokenRequest`] on its event feed; the desktop app that holds the hidden Outlook on the
//! web view answers with the RPC `m365_token_answer(id, answer)` ([`M365TokenAnswer`]). After a
//! 401 the engine publishes [`M365TokenInvalidate`] so the desktop drops the token it holds too.
//! Neither event carries a token; tokens travel only in the RPC answer and are never logged.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::token::Resource;

/// Correlates an [`M365TokenRequest`] with its answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct M365TokenRequestId(pub uuid::Uuid);

/// Event `m365.token-request` (engine → desktop): capture a bearer token for `resource` from
/// Outlook on the web and answer with `m365_token_answer`. Show the sign-in window only if
/// interaction is needed. Answer `Claimed` within [`crate::host::CLAIM_WAIT`] when the token
/// cannot be answered at once (the web view is loading, the user must sign in); the engine then
/// waits up to `timeout_ms` from the claim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct M365TokenRequest {
    /// Use in `m365_token_answer`.
    pub id: M365TokenRequestId,
    /// The API the token is for.
    pub resource: Resource,
    /// How long the engine waits after a `Claimed` before failing the call.
    pub timeout_ms: u64,
    /// `true` when the engine's previous token for `resource` was just rejected (401): do not
    /// answer with that same token again.
    #[serde(default)]
    pub after_rejection: bool,
}

impl wire::WireEvent for M365TokenRequest {
    const TOPIC: &'static str = "m365.token-request";
    /// An engine-to-shell request, not an event of the world.
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Event `m365.token-invalidate` (engine → desktop): Microsoft rejected the token the engine
/// held for `resource`; drop any copy the desktop caches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct M365TokenInvalidate {
    /// The API whose token was rejected.
    pub resource: Resource,
}

impl wire::WireEvent for M365TokenInvalidate {
    const TOPIC: &'static str = "m365.token-invalidate";
    /// An engine-to-shell request, not an event of the world.
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Why the desktop could not produce a token ([`M365TokenAnswer::Failed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum M365TokenFailure {
    /// Outlook on the web is not signed in and the user did not sign in in time (or closed the
    /// sign-in window). Maps to [`crate::TokenError::NotSignedIn`].
    NotSignedIn,
    /// Signed in, but Outlook on the web never sent a request carrying a token for this resource.
    /// Maps to [`crate::TokenError::Unavailable`].
    Unavailable,
    /// Anything else. Maps to [`crate::TokenError::Other`].
    Other,
}

/// The desktop's answer to an [`M365TokenRequest`] (RPC `m365_token_answer`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum M365TokenAnswer {
    /// "This app captures it": the first claim wins and binds the request to the claiming
    /// connection; later claims are refused (`false`).
    Claimed {
        /// Who answers (free text, e.g. the app's install id; logs only).
        client: String,
    },
    /// The captured token. Taken from the claimer, or from anyone while unclaimed.
    Token {
        /// The bearer token, without `Bearer `.
        token: String,
        /// When it expires (ms since the epoch), as the desktop knows it; `0` = unknown. The
        /// engine prefers the JWT `exp` claim.
        #[serde(default)]
        expires_at_ms: u64,
        /// The origin the token was seen going to (`https://graph.microsoft.com`), for logs.
        #[serde(default)]
        origin: Option<String>,
    },
    /// No token. Taken from the claimer, or from anyone while unclaimed.
    Failed {
        /// The failure class.
        error: M365TokenFailure,
        /// For the log and the model: what happened (never a token).
        message: String,
    },
}

impl std::fmt::Debug for M365TokenAnswer {
    /// Never prints a token.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Claimed { client } => f.debug_struct("Claimed").field("client", client).finish(),
            Self::Token {
                expires_at_ms,
                origin,
                ..
            } => f
                .debug_struct("Token")
                .field("token", &"<redacted>")
                .field("expires_at_ms", expires_at_ms)
                .field("origin", origin)
                .finish(),
            Self::Failed { error, message } => f
                .debug_struct("Failed")
                .field("error", error)
                .field("message", message)
                .finish(),
        }
    }
}
