//! Apple Push Notification service (APNs) HTTP/2 sender with ES256 JWT auth via `aws-lc-rs`
//! (design doc 42 §4.5, contract §3.4 & §3.5).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{self, EcdsaKeyPair};
use serde::Deserialize;
use serde_json::json;

use crate::frame::gone;
use crate::push::SendOutcome;
use crate::push::auth::{b64url_encode, decode_pem, unix_now};
use crate::record::{NOTIFICATION_TITLE, Record};

const PROD_BASE: &str = "https://api.push.apple.com";
const SANDBOX_BASE: &str = "https://api.sandbox.push.apple.com";
/// Reissue ES256 JWT every 50 minutes (Apple requires 20–60 min).
const JWT_TTL: Duration = Duration::from_secs(50 * 60);
/// Per-request timeout.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// ES256 provider JWT signer and cache for one APNs `.p8` key.
struct ApnsAuth {
    team: String,
    kid: String,
    key: EcdsaKeyPair,
    jwt: Mutex<Option<(Instant, String)>>,
}

impl ApnsAuth {
    fn new(pem: &str, kid: String, team: String) -> anyhow::Result<Self> {
        let (label, der) = decode_pem(pem).context("decoding APNs .p8 PEM")?;
        if label != "PRIVATE KEY" {
            bail!("APNs key must be a PKCS#8 PRIVATE KEY PEM, got {label:?}");
        }
        let key = EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &der)
            .map_err(|e| anyhow::anyhow!("invalid APNs P-256 PKCS#8 key: {e:?}"))?;
        Ok(Self {
            team,
            kid,
            key,
            jwt: Mutex::new(None),
        })
    }

    fn mint_jwt_at(&self, iat: u64) -> anyhow::Result<String> {
        let header = json!({ "alg": "ES256", "kid": self.kid }).to_string();
        let claims = json!({ "iss": self.team, "iat": iat }).to_string();
        let signing_input = format!(
            "{}.{}",
            b64url_encode(header.as_bytes()),
            b64url_encode(claims.as_bytes())
        );
        let rng = SystemRandom::new();
        let sig = self
            .key
            .sign(&rng, signing_input.as_bytes())
            .map_err(|_| anyhow::anyhow!("APNs ES256 signing failed"))?;
        Ok(format!("{signing_input}.{}", b64url_encode(sig.as_ref())))
    }

    fn jwt(&self) -> anyhow::Result<String> {
        let mut guard = self.jwt.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some((issued_at, token)) = guard.as_ref()
            && now.duration_since(*issued_at) < JWT_TTL
        {
            return Ok(token.clone());
        }
        let fresh = self.mint_jwt_at(unix_now())?;
        *guard = Some((now, fresh.clone()));
        Ok(fresh)
    }

    fn invalidate_jwt(&self, used_jwt: &str) {
        let mut guard = self.jwt.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|(_, cur)| cur == used_jwt) {
            *guard = None;
        }
    }
}

/// APNs sender holding a team `.p8` key (plus an optional separate sandbox `.p8` key) and serving
/// one or more bundle topics for both `alert` and `widgets` push types.
pub struct Apns {
    http: reqwest::Client,
    prod_auth: ApnsAuth,
    sandbox_auth: Option<ApnsAuth>,
    prod_base: String,
    sandbox_base: String,
}

#[derive(Deserialize)]
struct ApnsErrorBody {
    reason: Option<String>,
}

impl Apns {
    /// Create an APNs sender from a PKCS#8 `.p8` PEM string, Key ID, and Team ID.
    pub fn new(
        pem: &str,
        kid: String,
        team: String,
        host_override: Option<String>,
    ) -> anyhow::Result<Self> {
        let prod_auth = ApnsAuth::new(pem, kid, team)?;

        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("building APNs HTTP client")?;

        let (prod_base, sandbox_base) = match host_override {
            Some(h) => {
                let h = h.trim_end_matches('/').to_owned();
                (h.clone(), h)
            }
            None => (PROD_BASE.to_owned(), SANDBOX_BASE.to_owned()),
        };

        Ok(Self {
            http,
            prod_auth,
            sandbox_auth: None,
            prod_base,
            sandbox_base,
        })
    }

    /// Attach a dedicated sandbox APNs `.p8` key (used when `rec.sandbox()` is true and the
    /// primary `.p8` key is scoped to production only).
    pub fn with_sandbox_credentials(
        mut self,
        pem: &str,
        kid: String,
        team: String,
    ) -> anyhow::Result<Self> {
        self.sandbox_auth = Some(ApnsAuth::new(pem, kid, team)?);
        Ok(self)
    }

    /// Construct with separate production and sandbox base URLs (tests only).
    #[cfg(test)]
    pub fn with_hosts(
        pem: &str,
        kid: String,
        team: String,
        prod_base: String,
        sandbox_base: String,
    ) -> anyhow::Result<Self> {
        let mut s = Self::new(pem, kid, team, None)?;
        s.prod_base = prod_base.trim_end_matches('/').to_owned();
        s.sandbox_base = sandbox_base.trim_end_matches('/').to_owned();
        Ok(s)
    }

    /// Mint a fresh ES256 JWT for the given `iat` Unix timestamp using the primary credentials.
    #[cfg(test)]
    pub fn mint_jwt_at(&self, iat: u64) -> anyhow::Result<String> {
        self.prod_auth.mint_jwt_at(iat)
    }

    /// Return a cached ES256 JWT for the primary credentials, minting a new one if absent or older
    /// than 50 minutes.
    #[cfg(test)]
    pub fn jwt(&self) -> anyhow::Result<String> {
        self.prod_auth.jwt()
    }

    /// Invalidate the primary cached JWT once if it still matches `used_jwt`.
    #[cfg(test)]
    fn invalidate_jwt(&self, used_jwt: &str) {
        self.prod_auth.invalidate_jwt(used_jwt);
    }

    fn auth_for(&self, sandbox: bool) -> &ApnsAuth {
        if sandbox {
            self.sandbox_auth.as_ref().unwrap_or(&self.prod_auth)
        } else {
            &self.prod_auth
        }
    }

    /// Send one validated APNs push record (alert or WidgetKit) and map the provider answer per contract §3.4.
    pub async fn send(&self, rec: &Record) -> SendOutcome {
        let sandbox = rec.sandbox();
        let auth = self.auth_for(sandbox);
        let jwt = match auth.jwt() {
            Ok(j) => j,
            Err(e) => {
                tracing::error!(err = %e, sandbox, "apns: failed to mint provider JWT");
                return SendOutcome::ProviderError;
            }
        };
        let base = if sandbox {
            &self.sandbox_base
        } else {
            &self.prod_base
        };
        let url = format!("{base}/3/device/{}", rec.apns_token_hex());
        let expiration = unix_now().saturating_add(3600).to_string();
        let topic = rec.apns_topic();
        let push_type = rec.apns_push_type();
        let (priority, payload) = if rec.is_widget() {
            (
                "5",
                json!({
                    "aps": {
                        "content-changed": true,
                    }
                }),
            )
        } else {
            let mut aps = serde_json::Map::new();
            aps.insert(
                "alert".into(),
                json!({
                    "title": NOTIFICATION_TITLE,
                    "body": rec.body_text(),
                }),
            );
            aps.insert("sound".into(), json!("default"));
            if let Some(category) = rec.apns_category() {
                aps.insert("category".into(), json!(category));
            }
            aps.insert("thread-id".into(), json!(rec.apns_thread_id()));
            if rec.has_encrypted_content() {
                aps.insert("mutable-content".into(), json!(1));
            }
            let mut root = serde_json::Map::new();
            root.insert("aps".into(), serde_json::Value::Object(aps));
            if let Some(meta) = rec.meta.as_ref().filter(|m| !m.is_empty()) {
                root.insert(
                    "theuth".into(),
                    serde_json::to_value(meta).unwrap_or_default(),
                );
            }
            ("10", serde_json::Value::Object(root))
        };

        let res = self
            .http
            .post(&url)
            .header("authorization", format!("bearer {jwt}"))
            .header("apns-topic", &topic)
            .header("apns-push-type", push_type)
            .header("apns-priority", priority)
            .header("apns-expiration", expiration)
            .header("apns-collapse-id", rec.collapse_id())
            .json(&payload)
            .send()
            .await;

        let res = match res {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(
                    err = %e.without_url(),
                    app = %topic,
                    push_type,
                    tok = %rec.token_log_prefix(),
                    "apns: request failed"
                );
                return SendOutcome::ProviderError;
            }
        };

        let status = res.status().as_u16();
        if status == 200 {
            return SendOutcome::Sent;
        }
        let body = res.bytes().await.unwrap_or_default();
        let reason = serde_json::from_slice::<ApnsErrorBody>(&body)
            .ok()
            .and_then(|b| b.reason);
        let reason_str = reason.as_deref().unwrap_or("");

        match (status, reason_str) {
            (410, "Unregistered" | "ExpiredToken") => SendOutcome::Gone(gone::UNREGISTERED),
            (400, "BadDeviceToken") => SendOutcome::Gone(gone::BAD_TOKEN),
            (400, "DeviceTokenNotForTopic" | "TopicDisallowed") => {
                SendOutcome::Gone(gone::WRONG_APP)
            }
            (429, "TooManyProviderTokenUpdates") => {
                tracing::error!(
                    status,
                    reason = reason_str,
                    "apns: provider token updated too frequently"
                );
                SendOutcome::ProviderError
            }
            (429, _) => SendOutcome::RateLimited,
            (403, "ExpiredProviderToken") => {
                auth.invalidate_jwt(&jwt);
                tracing::error!(
                    status,
                    reason = reason_str,
                    "apns: provider token expired; invalidated cached JWT"
                );
                SendOutcome::ProviderError
            }
            (403, _) => {
                tracing::error!(
                    status,
                    reason = reason_str,
                    sandbox,
                    push_type,
                    "apns: provider credential rejected"
                );
                SendOutcome::ProviderError
            }
            _ => {
                tracing::warn!(
                    status,
                    reason = reason_str,
                    app = %topic,
                    push_type,
                    tok = %rec.token_log_prefix(),
                    "apns: provider error"
                );
                SendOutcome::ProviderError
            }
        }
    }
}

/// Generate an ephemeral PKCS#8 P-256 PEM private key for APNs integration tests.
#[doc(hidden)]
pub fn generate_test_p256_pem() -> String {
    use base64::Engine as _;
    let kp = EcdsaKeyPair::generate(&signature::ECDSA_P256_SHA256_FIXED_SIGNING)
        .expect("generate test P-256 key");
    let der = kp.to_pkcs8v1().expect("encode PKCS#8 v1");
    let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
    format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----\n")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use aws_lc_rs::signature::{KeyPair, UnparsedPublicKey};
    use axum::Router;
    use axum::extract::Path;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use base64::Engine;
    use tokio::sync::Mutex as AsyncMutex;

    use super::*;
    use crate::record::{
        EVENT_NEEDS_YOU, EVENT_RESPONSE_READY, EVENT_WIDGET_RELOAD, FAMILY_APNS, FLAG_APNS_SANDBOX,
    };

    pub(crate) fn gen_test_p256_pem() -> (String, Vec<u8>) {
        let kp = EcdsaKeyPair::generate(&signature::ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        let pub_bytes = kp.public_key().as_ref().to_vec();
        let der = kp.to_pkcs8v1().unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----\n");
        (pem, pub_bytes)
    }

    #[test]
    fn jwt_shape_signature_and_cache() {
        let (pem, pub_bytes) = gen_test_p256_pem();
        let apns = Apns::new(&pem, "KEY1234567".into(), "8H548FVL95".into(), None).unwrap();
        let jwt = apns.mint_jwt_at(1_700_000_000).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);

        let hdr: serde_json::Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(parts[0])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(hdr["alg"], "ES256");
        assert_eq!(hdr["kid"], "KEY1234567");

        let claims: serde_json::Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(parts[1])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["iss"], "8H548FVL95");
        assert_eq!(claims["iat"], 1_700_000_000);

        let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(parts[2])
            .unwrap();
        assert_eq!(sig.len(), 64, "ES256 JWS fixed r||s signature is 64 bytes");
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &pub_bytes)
            .verify(signing_input.as_bytes(), &sig)
            .unwrap();

        // Cached JWT stays stable until invalidated
        let j1 = apns.jwt().unwrap();
        let j2 = apns.jwt().unwrap();
        assert_eq!(j1, j2);
        apns.invalidate_jwt(&j1);
        assert!(apns.prod_auth.jwt.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn stub_apns_request_shape_and_error_mapping() {
        #[derive(Default)]
        struct Capture {
            next: (StatusCode, String),
            last_path: String,
            last_headers: HeaderMap,
            last_body: serde_json::Value,
        }

        let cap = Arc::new(AsyncMutex::new(Capture {
            next: (StatusCode::OK, String::new()),
            ..Default::default()
        }));
        let cap_route = cap.clone();
        let router = Router::new().route(
            "/3/device/{tok}",
            post(
                move |Path(tok): Path<String>, headers: HeaderMap, body: axum::body::Bytes| {
                    let cap = cap_route.clone();
                    async move {
                        let mut g = cap.lock().await;
                        g.last_path = tok;
                        g.last_headers = headers;
                        g.last_body = serde_json::from_slice(&body).unwrap_or_default();
                        g.next.clone()
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });

        let (pem, _) = gen_test_p256_pem();
        let apns = Apns::new(
            &pem,
            "KEY1234567".into(),
            "8H548FVL95".into(),
            Some(format!("http://{addr}")),
        )
        .unwrap();

        let rec = Record {
            event: EVENT_NEEDS_YOU,
            family: FAMILY_APNS,
            flags: FLAG_APNS_SANDBOX,
            app: "io.theuth.ios".into(),
            token: vec![0xab; 32],
            meta: None,
        };

        // 200 OK -> Sent, verify headers & payload shape
        assert_eq!(apns.send(&rec).await, SendOutcome::Sent);
        {
            let g = cap.lock().await;
            assert_eq!(g.last_path, "ab".repeat(32));
            assert!(
                g.last_headers
                    .get("authorization")
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("bearer ")
            );
            assert_eq!(g.last_headers.get("apns-topic").unwrap(), "io.theuth.ios");
            assert_eq!(g.last_headers.get("apns-push-type").unwrap(), "alert");
            assert_eq!(g.last_headers.get("apns-priority").unwrap(), "10");
            assert_eq!(g.last_headers.get("apns-collapse-id").unwrap(), "e2");
            assert_eq!(g.last_body["aps"]["alert"]["title"], "theuth");
            assert_eq!(g.last_body["aps"]["alert"]["body"], "Needs you");
            assert_eq!(g.last_body["aps"]["sound"], "default");
            assert_eq!(g.last_body["aps"]["thread-id"], "theuth");
        }

        // Full contract §3.4 APNs error mapping table
        let cases = [
            (
                StatusCode::GONE,
                r#"{"reason":"Unregistered"}"#,
                SendOutcome::Gone(gone::UNREGISTERED),
            ),
            (
                StatusCode::GONE,
                r#"{"reason":"ExpiredToken"}"#,
                SendOutcome::Gone(gone::UNREGISTERED),
            ),
            (
                StatusCode::BAD_REQUEST,
                r#"{"reason":"BadDeviceToken"}"#,
                SendOutcome::Gone(gone::BAD_TOKEN),
            ),
            (
                StatusCode::BAD_REQUEST,
                r#"{"reason":"DeviceTokenNotForTopic"}"#,
                SendOutcome::Gone(gone::WRONG_APP),
            ),
            (
                StatusCode::BAD_REQUEST,
                r#"{"reason":"TopicDisallowed"}"#,
                SendOutcome::Gone(gone::WRONG_APP),
            ),
            (
                StatusCode::TOO_MANY_REQUESTS,
                r#"{"reason":"TooManyRequests"}"#,
                SendOutcome::RateLimited,
            ),
            (
                StatusCode::TOO_MANY_REQUESTS,
                r#"{"reason":"TooManyProviderTokenUpdates"}"#,
                SendOutcome::ProviderError,
            ),
            (
                StatusCode::FORBIDDEN,
                r#"{"reason":"InvalidProviderToken"}"#,
                SendOutcome::ProviderError,
            ),
            (
                StatusCode::FORBIDDEN,
                r#"{"reason":"ExpiredProviderToken"}"#,
                SendOutcome::ProviderError,
            ),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                r#"{"reason":"InternalServerError"}"#,
                SendOutcome::ProviderError,
            ),
        ];

        let rec1 = Record {
            event: EVENT_RESPONSE_READY,
            family: FAMILY_APNS,
            flags: 0,
            app: "io.theuth.ios".into(),
            token: vec![0xcd; 32],
            meta: None,
        };
        for (status, body, expected) in cases {
            cap.lock().await.next = (status, body.to_owned());
            let got = apns.send(&rec1).await;
            assert_eq!(got, expected, "status={status} body={body}");
            if body.contains("ExpiredProviderToken") {
                assert!(
                    apns.prod_auth.jwt.lock().unwrap().is_none(),
                    "ExpiredProviderToken must invalidate cached JWT"
                );
            }
        }
    }

    #[tokio::test]
    async fn sandbox_flag_selects_sandbox_vs_prod_host() {
        let prod_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sand_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let ph = prod_hits.clone();
        let prod_router = Router::new().route(
            "/3/device/{tok}",
            post(move || {
                let ph = ph.clone();
                async move {
                    ph.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    StatusCode::OK
                }
            }),
        );
        let prod_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let prod_addr = prod_l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(prod_l, prod_router).await });

        let sh = sand_hits.clone();
        let sand_router = Router::new().route(
            "/3/device/{tok}",
            post(move || {
                let sh = sh.clone();
                async move {
                    sh.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    StatusCode::OK
                }
            }),
        );
        let sand_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sand_addr = sand_l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(sand_l, sand_router).await });

        let (pem, _) = gen_test_p256_pem();
        let apns = Apns::with_hosts(
            &pem,
            "KEY1234567".into(),
            "8H548FVL95".into(),
            format!("http://{prod_addr}"),
            format!("http://{sand_addr}"),
        )
        .unwrap();

        let rec_prod = Record {
            event: EVENT_RESPONSE_READY,
            family: FAMILY_APNS,
            flags: 0,
            app: "io.theuth.ios".into(),
            token: vec![0x11; 32],
            meta: None,
        };
        let rec_sand = Record {
            event: EVENT_RESPONSE_READY,
            family: FAMILY_APNS,
            flags: FLAG_APNS_SANDBOX,
            app: "io.theuth.ios".into(),
            token: vec![0x22; 32],
            meta: None,
        };

        assert_eq!(apns.send(&rec_prod).await, SendOutcome::Sent);
        assert_eq!(prod_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(sand_hits.load(std::sync::atomic::Ordering::SeqCst), 0);

        assert_eq!(apns.send(&rec_sand).await, SendOutcome::Sent);
        assert_eq!(prod_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(sand_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn widget_push_sets_widgets_headers_topic_body_and_sandbox_key() {
        #[derive(Default)]
        struct Capture {
            path: String,
            headers: HeaderMap,
            body: serde_json::Value,
        }

        async fn spawn_mock() -> (String, Arc<AsyncMutex<Capture>>) {
            let cap = Arc::new(AsyncMutex::new(Capture::default()));
            let c = cap.clone();
            let router = Router::new().route(
                "/3/device/{tok}",
                post(
                    move |Path(tok): Path<String>, headers: HeaderMap, body: axum::body::Bytes| {
                        let c = c.clone();
                        async move {
                            let mut g = c.lock().await;
                            g.path = tok;
                            g.headers = headers;
                            g.body = serde_json::from_slice(&body).unwrap_or_default();
                            StatusCode::OK
                        }
                    },
                ),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, router).await });
            (format!("http://{addr}"), cap)
        }

        let (prod_url, prod_cap) = spawn_mock().await;
        let (sand_url, sand_cap) = spawn_mock().await;

        let (prod_pem, prod_pub) = gen_test_p256_pem();
        let (sand_pem, sand_pub) = gen_test_p256_pem();
        let apns = Apns::with_hosts(
            &prod_pem,
            "PRODKEY123".into(),
            "8H548FVL95".into(),
            prod_url,
            sand_url,
        )
        .unwrap()
        .with_sandbox_credentials(&sand_pem, "SANDKEY456".into(), "8H548FVL95".into())
        .unwrap();

        let prod_widget = Record {
            event: EVENT_WIDGET_RELOAD,
            family: FAMILY_APNS,
            flags: 0,
            app: "io.theuth.ios".into(),
            token: vec![0x42; 64],
            meta: None,
        };
        assert_eq!(apns.send(&prod_widget).await, SendOutcome::Sent);
        {
            let g = prod_cap.lock().await;
            assert_eq!(g.path, "42".repeat(64));
            assert_eq!(g.headers.get("apns-push-type").unwrap(), "widgets");
            assert_eq!(
                g.headers.get("apns-topic").unwrap(),
                "io.theuth.ios.push-type.widgets"
            );
            assert_eq!(g.headers.get("apns-priority").unwrap(), "5");
            assert_eq!(g.headers.get("apns-collapse-id").unwrap(), "w");
            assert_eq!(g.body, json!({ "aps": { "content-changed": true } }));
            // Verify JWT signed with production key & kid.
            let bearer = g
                .headers
                .get("authorization")
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("bearer ")
                .unwrap();
            let parts: Vec<&str> = bearer.split('.').collect();
            let hdr: serde_json::Value = serde_json::from_slice(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(parts[0])
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(hdr["kid"], "PRODKEY123");
            let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(parts[2])
                .unwrap();
            UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &prod_pub)
                .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
                .unwrap();
        }

        let sand_widget = Record {
            event: EVENT_WIDGET_RELOAD,
            family: FAMILY_APNS,
            flags: FLAG_APNS_SANDBOX,
            app: "io.theuth.ios".into(),
            token: vec![0x99; 48],
            meta: None,
        };
        assert_eq!(apns.send(&sand_widget).await, SendOutcome::Sent);
        {
            let g = sand_cap.lock().await;
            assert_eq!(g.path, "99".repeat(48));
            assert_eq!(g.headers.get("apns-push-type").unwrap(), "widgets");
            assert_eq!(
                g.headers.get("apns-topic").unwrap(),
                "io.theuth.ios.push-type.widgets"
            );
            assert_eq!(g.body, json!({ "aps": { "content-changed": true } }));
            // Verify JWT signed with sandbox key & kid.
            let bearer = g
                .headers
                .get("authorization")
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("bearer ")
                .unwrap();
            let parts: Vec<&str> = bearer.split('.').collect();
            let hdr: serde_json::Value = serde_json::from_slice(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(parts[0])
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(hdr["kid"], "SANDKEY456");
            let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(parts[2])
                .unwrap();
            UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &sand_pub)
                .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
                .unwrap();
        }
    }

    #[tokio::test]
    async fn v2_alert_sets_category_thread_id_mutable_content_and_theuth_keys() {
        let cap: Arc<AsyncMutex<Option<serde_json::Value>>> = Arc::new(AsyncMutex::new(None));
        let c = cap.clone();
        let router = Router::new().route(
            "/3/device/{tok}",
            post(move |body: axum::body::Bytes| {
                let c = c.clone();
                async move {
                    *c.lock().await = serde_json::from_slice(&body).ok();
                    StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });

        let (pem, _) = gen_test_p256_pem();
        let apns = Apns::new(
            &pem,
            "KEY1234567".into(),
            "8H548FVL95".into(),
            Some(format!("http://{addr}")),
        )
        .unwrap();

        let rec = Record {
            event: EVENT_NEEDS_YOU,
            family: FAMILY_APNS,
            flags: 0,
            app: "io.theuth.ios".into(),
            token: vec![0x33; 32],
            meta: Some(crate::record::PushMeta {
                session: Some("sess-42".into()),
                turn: Some("7".into()),
                attention: Some("ask:99".into()),
                engine: Some("eng-123".into()),
                enc: Some("AQIDBA".into()),
            }),
        };
        assert_eq!(apns.send(&rec).await, SendOutcome::Sent);
        let body = cap.lock().await.clone().expect("captured APNs JSON");
        assert_eq!(body["aps"]["category"], "theuth.needs_you");
        assert_eq!(body["aps"]["thread-id"], "sess-42");
        assert_eq!(body["aps"]["mutable-content"], 1);
        assert_eq!(body["aps"]["alert"]["title"], "theuth");
        assert_eq!(body["aps"]["alert"]["body"], "Needs you");
        assert_eq!(body["theuth"]["session"], "sess-42");
        assert_eq!(body["theuth"]["turn"], "7");
        assert_eq!(body["theuth"]["attention"], "ask:99");
        assert_eq!(body["theuth"]["engine"], "eng-123");
        assert_eq!(body["theuth"]["enc"], "AQIDBA");
    }
}
