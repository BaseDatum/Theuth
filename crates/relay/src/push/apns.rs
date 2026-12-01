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

/// APNs sender holding one team `.p8` key and serving one or more bundle topics.
pub struct Apns {
    http: reqwest::Client,
    team: String,
    kid: String,
    key: EcdsaKeyPair,
    jwt: Mutex<Option<(Instant, String)>>,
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
        let (label, der) = decode_pem(pem).context("decoding APNs .p8 PEM")?;
        if label != "PRIVATE KEY" {
            bail!("APNs key must be a PKCS#8 PRIVATE KEY PEM, got {label:?}");
        }
        let key = EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &der)
            .map_err(|e| anyhow::anyhow!("invalid APNs P-256 PKCS#8 key: {e:?}"))?;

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
            team,
            kid,
            key,
            jwt: Mutex::new(None),
            prod_base,
            sandbox_base,
        })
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

    /// Mint a fresh ES256 JWT for the given `iat` Unix timestamp.
    pub fn mint_jwt_at(&self, iat: u64) -> anyhow::Result<String> {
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

    /// Return a cached ES256 JWT, minting a new one if absent or older than 50 minutes.
    pub fn jwt(&self) -> anyhow::Result<String> {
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

    /// Invalidate the cached JWT once if it still matches `used_jwt`.
    fn invalidate_jwt(&self, used_jwt: &str) {
        let mut guard = self.jwt.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|(_, cur)| cur == used_jwt) {
            *guard = None;
        }
    }

    /// Send one validated APNs push record and map the provider answer per contract §3.4.
    pub async fn send(&self, rec: &Record) -> SendOutcome {
        let jwt = match self.jwt() {
            Ok(j) => j,
            Err(e) => {
                tracing::error!(err = %e, "apns: failed to mint provider JWT");
                return SendOutcome::ProviderError;
            }
        };
        let base = if rec.sandbox() {
            &self.sandbox_base
        } else {
            &self.prod_base
        };
        let url = format!("{base}/3/device/{}", rec.apns_token_hex());
        let expiration = unix_now().saturating_add(3600).to_string();
        let payload = json!({
            "aps": {
                "alert": {
                    "title": NOTIFICATION_TITLE,
                    "body": rec.body_text(),
                },
                "sound": "default",
                "thread-id": NOTIFICATION_TITLE,
            }
        });

        let res = self
            .http
            .post(&url)
            .header("authorization", format!("bearer {jwt}"))
            .header("apns-topic", &rec.app)
            .header("apns-push-type", "alert")
            .header("apns-priority", "10")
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
                    app = %rec.app,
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
                self.invalidate_jwt(&jwt);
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
                    "apns: provider credential rejected"
                );
                SendOutcome::ProviderError
            }
            _ => {
                tracing::warn!(
                    status,
                    reason = reason_str,
                    app = %rec.app,
                    tok = %rec.token_log_prefix(),
                    "apns: provider error"
                );
                SendOutcome::ProviderError
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use axum::Router;
    use axum::extract::Path;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use aws_lc_rs::signature::{KeyPair, UnparsedPublicKey};
    use base64::Engine;
    use tokio::sync::Mutex as AsyncMutex;

    use super::*;
    use crate::record::{EVENT_NEEDS_YOU, EVENT_RESPONSE_READY, FAMILY_APNS, FLAG_APNS_SANDBOX};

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
        assert!(apns.jwt.lock().unwrap().is_none());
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
        };
        for (status, body, expected) in cases {
            cap.lock().await.next = (status, body.to_owned());
            let got = apns.send(&rec1).await;
            assert_eq!(got, expected, "status={status} body={body}");
            if body.contains("ExpiredProviderToken") {
                assert!(
                    apns.jwt.lock().unwrap().is_none(),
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
        };
        let rec_sand = Record {
            event: EVENT_RESPONSE_READY,
            family: FAMILY_APNS,
            flags: FLAG_APNS_SANDBOX,
            app: "io.theuth.ios".into(),
            token: vec![0x22; 32],
        };

        assert_eq!(apns.send(&rec_prod).await, SendOutcome::Sent);
        assert_eq!(prod_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(sand_hits.load(std::sync::atomic::Ordering::SeqCst), 0);

        assert_eq!(apns.send(&rec_sand).await, SendOutcome::Sent);
        assert_eq!(prod_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(sand_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
