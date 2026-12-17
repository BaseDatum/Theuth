//! The few claims read out of a captured bearer token (ported from opencalendarcompanion `JwtClaims.cs`).
//!
//! The payload is decoded, the signature never checked: the token came from a Microsoft page the webview
//! is pinned to, so this only describes the token we hold, it proves nothing about who minted it.
//! Anything unreadable is `None`, never guessed.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Claims {
    /// `aud`, as a list (a string `aud` is one entry).
    pub audiences: Vec<String>,
    pub tenant: Option<String>,
    /// `oid`: the user's object id in the tenant.
    pub object: Option<String>,
    /// `scp`: the delegated scopes, space-separated.
    pub scopes: Option<String>,
    /// `exp`, Unix seconds.
    pub expires: Option<i64>,
    /// The signed-in account: `upn`, else `preferred_username`, else `unique_name`.
    pub user: Option<String>,
}

impl Claims {
    /// The claims of `bearer` (with or without its `Bearer ` prefix), or `None` when it is not a JWT
    /// whose payload is a JSON object.
    pub(crate) fn read(bearer: &str) -> Option<Self> {
        let jwt = strip_bearer(bearer);
        let mut parts = jwt.split('.');
        let (_, payload) = (parts.next()?, parts.next()?);
        let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
        let Value::Object(root) = serde_json::from_slice::<Value>(&bytes).ok()? else {
            return None;
        };
        let text = |k: &str| root.get(k).and_then(Value::as_str).map(str::to_owned);
        let audiences = match root.get("aud") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        Some(Self {
            audiences,
            tenant: text("tid"),
            object: text("oid"),
            scopes: text("scp"),
            expires: root.get("exp").and_then(Value::as_i64),
            user: text("upn")
                .or_else(|| text("preferred_username"))
                .or_else(|| text("unique_name")),
        })
    }

    /// The account the token belongs to, `tid:oid` (ids only, no name), when both are readable.
    pub(crate) fn account(&self) -> Option<String> {
        Some(format!(
            "{}:{}",
            self.tenant.as_deref()?,
            self.object.as_deref()?
        ))
    }

    /// A Substrate token for search and working-set files (crates/m365/TEAMS-TOKENS.md §2): its `scp`
    /// names `SubstrateSearch` in any of the known forms.
    pub(crate) fn substrate_search(&self) -> bool {
        self.scopes
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains("substratesearch"))
    }

    /// The audiences joined for a log line.
    pub(crate) fn audience_text(&self) -> String {
        if self.audiences.is_empty() {
            "(no audience)".into()
        } else {
            self.audiences.join(" ")
        }
    }
}

/// `Bearer xyz` → `xyz` (scheme compared without case); anything else unchanged.
pub(crate) fn strip_bearer(value: &str) -> &str {
    let value = value.trim();
    match value.split_once(' ') {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => rest.trim(),
        _ => value,
    }
}

/// One sign-in, one tenant (and one account, [`Claims::account`]): the first readable value pins the
/// session; a token of another is refused. A value that cannot be read neither pins nor is refused.
pub(crate) fn same_tenant(pinned: Option<&str>, candidate: Option<&str>) -> bool {
    match (pinned, candidate) {
        (Some(p), Some(c)) => p.eq_ignore_ascii_case(c),
        _ => true,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn jwt(payload: Value) -> String {
        format!(
            "header.{}.signature",
            URL_SAFE_NO_PAD.encode(payload.to_string())
        )
    }

    #[test]
    fn reads_audience_tenant_expiry_and_user() {
        let c = Claims::read(&jwt(json!({
            "aud": "https://outlook.office.com", "iss": "https://sts.windows.net/x/", "tid": "tenant-a",
            "exp": 1_893_456_000, "upn": "ada@contoso.test", "preferred_username": "other@contoso.test", "oid": "o-1"
        })))
        .unwrap();
        assert_eq!(c.account().as_deref(), Some("tenant-a:o-1"));
        assert!(!c.substrate_search());
        let s = Claims::read(&jwt(
            json!({ "scp": "User.Read substratesearch-internal.readwrite" }),
        ))
        .unwrap();
        assert!(s.substrate_search());
        assert_eq!(c.audiences, vec!["https://outlook.office.com"]);
        assert_eq!(c.tenant.as_deref(), Some("tenant-a"));
        assert_eq!(c.expires, Some(1_893_456_000));
        assert_eq!(c.user.as_deref(), Some("ada@contoso.test"));
    }

    #[test]
    fn falls_back_to_preferred_username_then_unique_name() {
        let c = Claims::read(&jwt(
            json!({ "preferred_username": "p@x.test", "unique_name": "u@x.test" }),
        ))
        .unwrap();
        assert_eq!(c.user.as_deref(), Some("p@x.test"));
        let c = Claims::read(&jwt(json!({ "unique_name": "u@x.test" }))).unwrap();
        assert_eq!(c.user.as_deref(), Some("u@x.test"));
    }

    #[test]
    fn reads_an_audience_list() {
        let c = Claims::read(&jwt(json!({ "aud": ["https://outlook.office.com", "00000002-0000-0ff1-ce00-000000000000"] })))
            .unwrap();
        assert_eq!(c.audiences.len(), 2);
        assert_eq!(
            c.audience_text(),
            "https://outlook.office.com 00000002-0000-0ff1-ce00-000000000000"
        );
    }

    #[test]
    fn reads_the_token_with_or_without_its_bearer_prefix() {
        let t = jwt(json!({ "tid": "tenant-a" }));
        assert_eq!(
            Claims::read(&t).unwrap().tenant.as_deref(),
            Some("tenant-a")
        );
        assert_eq!(
            Claims::read(&format!("Bearer {t}"))
                .unwrap()
                .tenant
                .as_deref(),
            Some("tenant-a")
        );
        assert_eq!(
            Claims::read(&format!("bearer {t}"))
                .unwrap()
                .tenant
                .as_deref(),
            Some("tenant-a")
        );
    }

    #[test]
    fn padded_payloads_are_read_too() {
        let payload =
            base64::engine::general_purpose::URL_SAFE.encode(json!({ "tid": "t" }).to_string());
        assert_eq!(
            Claims::read(&format!("h.{payload}.s"))
                .unwrap()
                .tenant
                .as_deref(),
            Some("t")
        );
    }

    #[test]
    fn reports_nothing_it_cannot_describe() {
        for bad in [
            "not a token at all",
            "",
            "abc.def",
            "eyJ0aWQidGVuYW50LWEifQ",
            "h.WzEsMl0.s",
        ] {
            assert_eq!(Claims::read(bad), None, "{bad}");
        }
    }

    #[test]
    fn missing_or_mistyped_claims_are_none() {
        assert_eq!(Claims::read(&jwt(json!({}))), Some(Claims::default()));
        let c = Claims::read(&jwt(
            json!({ "tid": 12345, "exp": "1893456000", "aud": 7, "upn": false }),
        ))
        .unwrap();
        assert_eq!(c, Claims::default());
    }

    #[test]
    fn tenant_pinning() {
        assert!(same_tenant(None, None));
        assert!(same_tenant(None, Some("tenant-a")));
        assert!(same_tenant(Some("tenant-a"), None));
        assert!(same_tenant(Some("tenant-a"), Some("TENANT-A")));
        assert!(!same_tenant(Some("tenant-a"), Some("tenant-b")));
    }
}
