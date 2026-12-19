//! The engine ↔ desktop token round trip (CONTRACT.md §4). The engine publishes
//! [`M365TokenRequest`] on its event feed; the desktop app that holds the hidden Outlook on the
//! web view answers with the RPC `m365_token_answer(id, answer)` ([`M365TokenAnswer`]). After a
//! 401 the engine publishes [`M365TokenInvalidate`] so the desktop drops the token it holds too.
//! Neither event carries a token; tokens travel only in the RPC answer and are never logged.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::token::Resource;

/// Correlates an [`M365TokenRequest`] with its answers.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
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
    /// The rejection carried a CAE claims challenge (`WWW-Authenticate: … insufficient_claims`):
    /// the token was revoked mid-life. A reload may serve the same cached token; if the next
    /// capture is the rejected token again, show the window for an interactive sign-in.
    #[serde(default)]
    pub claims_challenge: bool,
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

/// Event `m365.signin-show` (engine → desktop): the user pressed "Show sign-in window" on the
/// sign-in Attention item: raise and focus the Microsoft 365 sign-in window. `machine` is the one
/// the item named (from `signin_required`); a desktop on another machine ignores it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct M365SigninShow {
    /// The machine whose window to show; `None` = any.
    #[serde(default)]
    pub machine: Option<String>,
}

impl wire::WireEvent for M365SigninShow {
    const TOPIC: &'static str = "m365.signin-show";
    /// An engine-to-shell request, not an event of the world.
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Event `m365.token-cancel` (engine → desktop, additive; fix plan F8): the tool call that made
/// request `id` was cancelled before an answer. Drop that request's waiter; when nothing of the
/// site waits any more and the sign-in window is not visible, stop the load (a visible window is
/// left alone: the user may be mid-sign-in). Later answers for `id` are refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct M365TokenCancel {
    /// The cancelled request.
    pub id: M365TokenRequestId,
    /// Its resource (logs; the id alone identifies it).
    pub resource: Resource,
}

impl wire::WireEvent for M365TokenCancel {
    const TOPIC: &'static str = "m365.token-cancel";
    /// An engine-to-shell request, not an event of the world.
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Event `m365.signed-in` (engine → listeners, additive; fix plan F5): the user signed in
/// explicitly (RPC `m365_signin_reset`), so the sign-in latch was lifted. Carries no token;
/// listeners re-read `m365_status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct M365SignedIn {}

impl wire::WireEvent for M365SignedIn {
    const TOPIC: &'static str = "m365.signed-in";
    /// Engine state for the owner's shells, not an event of the world.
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
    /// The desktop is showing the sign-in window now (the user must act). Keeps the claim alive
    /// (binds an unclaimed request to this connection, restarting the wait); the engine raises
    /// the "Sign in to Microsoft 365" Attention item. Send once per request.
    SigninRequired {
        /// The machine showing the window (its host name), as the item names it.
        machine: String,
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
        /// The signed-in account, `<tid>:<oid>` (no personal data). When it changes the engine
        /// drops every cached token. Default: read from the token's `tid`/`oid` claims.
        #[serde(default)]
        account: Option<String>,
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
            Self::SigninRequired { machine } => f
                .debug_struct("SigninRequired")
                .field("machine", machine)
                .finish(),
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
