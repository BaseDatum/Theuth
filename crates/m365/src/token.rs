//! Where Microsoft 365 bearer tokens come from: the [`TokenSource`] trait and the resources
//! Outlook on the web holds tokens for. Tokens live in memory only; no type here implements
//! `Display`/`Debug` over a token value.

/// The Microsoft 365 API a token is for (its audience).
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Resource {
    /// Microsoft Graph (`https://graph.microsoft.com`).
    Graph,
    /// Outlook REST (`https://outlook.office.com` / `https://outlook.office365.com`).
    Outlook,
    /// Teams presence (`https://presence.teams.microsoft.com`).
    Presence,
    /// Microsoft Teams' Substrate API (`https://substrate.office.com`): a bearer token a pinned
    /// Teams-on-the-web page sends there (meeting transcripts and recordings, TEAMS-TOKENS.md).
    Teams,
}

impl Resource {
    /// The serde name: `graph` | `outlook` | `presence` | `teams`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Graph => "graph",
            Self::Outlook => "outlook",
            Self::Presence => "presence",
            Self::Teams => "teams",
        }
    }

    /// Every resource, in a fixed order.
    pub const ALL: [Self; 4] = [Self::Graph, Self::Outlook, Self::Presence, Self::Teams];
}

impl std::fmt::Display for Resource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why no token could be had. The messages are what the model (and through it the user) reads.
#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    /// The desktop app answered that Outlook on the web is not signed in.
    #[error("not signed in to Microsoft 365: {0}")]
    NotSignedIn(String),
    /// No desktop app claimed the token request.
    #[error("no desktop app connected to capture a Microsoft 365 token")]
    NoHost,
    /// Outlook on the web is signed in but never sent a token for this resource.
    #[error("{0:?} token not available from Outlook on the web")]
    Unavailable(Resource),
    /// Anything else (timeout, malformed answer, ...).
    #[error("{0}")]
    Other(String),
    /// A sign-in failed and is latched ([`crate::latch`], fix plan F5/F6): the engine publishes
    /// nothing until `retry_after_s` passes (`None`: until the user signs in explicitly). Final for
    /// the agent: its text says not to call Microsoft 365 tools again now.
    #[error("{}", crate::latch::signin_failed_message(.reason))]
    SigninFailed {
        /// What failed, for the user (never a token).
        reason: String,
        /// Seconds until a call may try again on its own; `None` = only an explicit sign-in.
        retry_after_s: Option<u64>,
    },
}

/// A source of bearer tokens per [`Resource`]. Implementations cache; `invalidate` drops the
/// cached token so the next `token` fetches a fresh one (called after a 401).
#[async_trait::async_trait]
pub trait TokenSource: Send + Sync {
    /// A bearer token for `resource` (without the `Bearer ` prefix).
    async fn token(&self, resource: Resource) -> Result<String, TokenError>;
    /// Forget the cached token of `resource`.
    fn invalidate(&self, resource: Resource);
    /// Microsoft rejected the token of `resource` with a 401; `claims_challenge` when the
    /// `WWW-Authenticate` carried a CAE claims challenge (the token was revoked mid-life). The
    /// next `token` must be a genuinely new acquisition. Default: [`Self::invalidate`].
    fn invalidate_after_rejection(&self, resource: Resource, claims_challenge: bool) {
        let _ = claims_challenge;
        self.invalidate(resource);
    }
}

/// The `exp` claim (seconds since the epoch) of a JWT, read without verifying the signature;
/// `None` when the token is not a JWT or has no numeric `exp`.
#[must_use]
pub fn jwt_exp(token: &str) -> Option<u64> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    claims.get("exp").and_then(|e| {
        e.as_u64()
            .or_else(|| e.as_f64().filter(|f| *f > 0.0).map(|f| f as u64))
    })
}

fn claims(token: &str) -> Option<serde_json::Value> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The `scp` claim (space-separated delegated scopes) of a JWT, unverified; logged on a 403 so a
/// missing permission is told apart from a sign-in problem.
#[must_use]
pub fn jwt_scp(token: &str) -> Option<String> {
    claims(token)?
        .get("scp")
        .and_then(|s| s.as_str())
        .map(str::to_owned)
}

/// The account a JWT is for, `<tid>:<oid>` (directory ids, no personal data), unverified.
#[must_use]
pub fn jwt_account(token: &str) -> Option<String> {
    let c = claims(token)?;
    let tid = c.get("tid").and_then(|v| v.as_str())?;
    let oid = c.get("oid").and_then(|v| v.as_str())?;
    Some(format!("{tid}:{oid}"))
}

/// How a token's audience fits a resource (lesson 8 of the prior-art review): URL and
/// first-party app-id forms both count; an audience we do not know is `Unknown`, never refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudienceMatch {
    /// The audience is this resource.
    Matches,
    /// The audience is another of our resources: the token would be replayed across services.
    Contradicts,
    /// Not one we know.
    Unknown,
}

fn audience_of(aud: &str) -> Option<Resource> {
    let a = aud.trim().trim_end_matches('/').to_ascii_lowercase();
    match a.as_str() {
        "https://graph.microsoft.com" | "00000003-0000-0000-c000-000000000000" => {
            Some(Resource::Graph)
        }
        "https://outlook.office.com"
        | "https://outlook.office365.com"
        | "https://outlook.cloud.microsoft"
        | "00000002-0000-0ff1-ce00-000000000000" => Some(Resource::Outlook),
        "https://presence.teams.microsoft.com" => Some(Resource::Presence),
        _ => None,
    }
}

/// [`AudienceMatch`] of `aud` for `resource`.
#[must_use]
pub fn audience_match(resource: Resource, aud: &str) -> AudienceMatch {
    match audience_of(aud) {
        Some(r) if r == resource => AudienceMatch::Matches,
        Some(_) => AudienceMatch::Contradicts,
        None => AudienceMatch::Unknown,
    }
}

/// The `aud` claim of a JWT, read without verifying (for logs: which audience a token is for).
#[must_use]
pub fn jwt_aud(token: &str) -> Option<String> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    claims
        .get("aud")
        .and_then(|a| a.as_str())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    fn jwt(claims: &serde_json::Value) -> String {
        let e = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        format!(
            "{}.{}.sig",
            e.encode(br#"{"alg":"none"}"#),
            e.encode(claims.to_string())
        )
    }

    #[test]
    fn reads_exp_and_aud_without_verifying() {
        let t =
            jwt(&serde_json::json!({"exp": 1_800_000_000, "aud": "https://graph.microsoft.com"}));
        assert_eq!(jwt_exp(&t), Some(1_800_000_000));
        assert_eq!(jwt_aud(&t).as_deref(), Some("https://graph.microsoft.com"));
        assert_eq!(jwt_exp("opaque-token"), None);
        assert_eq!(jwt_exp(&jwt(&serde_json::json!({"aud": "x"}))), None);
    }
}
