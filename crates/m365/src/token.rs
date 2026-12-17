//! Where Microsoft 365 bearer tokens come from: the [`TokenSource`] trait and the three resources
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
}

/// A source of bearer tokens per [`Resource`]. Implementations cache; `invalidate` drops the
/// cached token so the next `token` fetches a fresh one (called after a 401).
#[async_trait::async_trait]
pub trait TokenSource: Send + Sync {
    /// A bearer token for `resource` (without the `Bearer ` prefix).
    async fn token(&self, resource: Resource) -> Result<String, TokenError>;
    /// Forget the cached token of `resource`.
    fn invalidate(&self, resource: Resource);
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

/// The `aud` claim of a JWT, read without verifying (for logs: which audience a token is for).
#[must_use]
pub fn jwt_aud(token: &str) -> Option<String> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    claims.get("aud").and_then(|a| a.as_str()).map(str::to_owned)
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
        let t = jwt(&serde_json::json!({"exp": 1_800_000_000, "aud": "https://graph.microsoft.com"}));
        assert_eq!(jwt_exp(&t), Some(1_800_000_000));
        assert_eq!(jwt_aud(&t).as_deref(), Some("https://graph.microsoft.com"));
        assert_eq!(jwt_exp("opaque-token"), None);
        assert_eq!(jwt_exp(&jwt(&serde_json::json!({"aud": "x"}))), None);
    }
}
