//! Firebase Cloud Messaging (FCM) HTTP v1 sender with RS256 service-account OAuth via `aws-lc-rs`
//! (design doc 42 §4.6, contract §3.4 & §3.5).

use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeyPair as RsaKeyPair;
use aws_lc_rs::signature;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::frame::gone;
use crate::push::SendOutcome;
use crate::push::auth::{b64url_encode, decode_pem, unix_now};
use crate::record::{NOTIFICATION_TITLE, Record};

const DEFAULT_FCM_BASE: &str = "https://fcm.googleapis.com";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const FCM_SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Safety margin subtracted from `expires_in` when caching the OAuth access token.
const ACCESS_TOKEN_MARGIN_SECS: u64 = 300;

#[derive(Deserialize)]
struct ServiceAccount {
    client_email: String,
    private_key: String,
    #[serde(default = "default_token_uri")]
    token_uri: String,
    project_id: String,
}

fn default_token_uri() -> String {
    DEFAULT_TOKEN_URI.to_owned()
}

#[derive(Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    #[serde(default = "default_expires_in")]
    expires_in: u64,
}

fn default_expires_in() -> u64 {
    3600
}

/// FCM HTTP v1 sender authenticated with a Google service account JSON.
pub struct Fcm {
    http: reqwest::Client,
    project_id: String,
    client_email: String,
    token_uri: String,
    fcm_base: String,
    key: RsaKeyPair,
    access: Mutex<Option<(Instant, String)>>,
}

impl Fcm {
    /// Parse a Google service account JSON string and construct an FCM sender.
    pub fn new(service_account_json: &str, host_override: Option<String>) -> anyhow::Result<Self> {
        let sa: ServiceAccount = serde_json::from_str(service_account_json)
            .context("parsing FCM service-account JSON")?;
        if sa.client_email.is_empty() || sa.project_id.is_empty() || sa.token_uri.is_empty() {
            bail!("FCM service-account JSON missing client_email, project_id, or token_uri");
        }
        let (label, der) = decode_pem(&sa.private_key).context("decoding FCM private_key PEM")?;
        let key = match label.as_str() {
            "PRIVATE KEY" => RsaKeyPair::from_pkcs8(&der)
                .map_err(|e| anyhow::anyhow!("invalid FCM RSA PKCS#8 key: {e:?}"))?,
            "RSA PRIVATE KEY" => RsaKeyPair::from_der(&der)
                .map_err(|e| anyhow::anyhow!("invalid FCM RSA PKCS#1 key: {e:?}"))?,
            other => bail!("unsupported FCM PEM label {other:?}"),
        };

        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("building FCM HTTP client")?;

        let fcm_base = host_override
            .unwrap_or_else(|| DEFAULT_FCM_BASE.to_owned())
            .trim_end_matches('/')
            .to_owned();

        Ok(Self {
            http,
            project_id: sa.project_id,
            client_email: sa.client_email,
            token_uri: sa.token_uri,
            fcm_base,
            key,
            access: Mutex::new(None),
        })
    }

    /// Mint an RS256 OAuth assertion JWT for `iat` Unix seconds.
    pub fn mint_assertion_at(&self, iat: u64) -> anyhow::Result<String> {
        let header = json!({ "alg": "RS256", "typ": "JWT" }).to_string();
        let claims = json!({
            "iss": self.client_email,
            "scope": FCM_SCOPE,
            "aud": self.token_uri,
            "iat": iat,
            "exp": iat.saturating_add(3600),
        })
        .to_string();
        let signing_input = format!(
            "{}.{}",
            b64url_encode(header.as_bytes()),
            b64url_encode(claims.as_bytes())
        );
        let rng = SystemRandom::new();
        let mut sig = vec![0u8; self.key.public_modulus_len()];
        self.key
            .sign(
                &signature::RSA_PKCS1_SHA256,
                &rng,
                signing_input.as_bytes(),
                &mut sig,
            )
            .map_err(|_| anyhow::anyhow!("FCM RS256 signing failed"))?;
        Ok(format!("{signing_input}.{}", b64url_encode(&sig)))
    }

    /// Fetch (or return cached) Google OAuth bearer access token.
    pub async fn access_token(&self) -> anyhow::Result<String> {
        let mut guard = self.access.lock().await;
        let now = Instant::now();
        if let Some((expires_at, tok)) = guard.as_ref()
            && now < *expires_at
        {
            return Ok(tok.clone());
        }
        let assertion = self.mint_assertion_at(unix_now())?;
        let res = self
            .http
            .post(&self.token_uri)
            .form(&[
                ("grant_type", GRANT_TYPE),
                ("assertion", assertion.as_str()),
            ])
            .send()
            .await
            .context("FCM OAuth token exchange request failed")?;
        let status = res.status();
        let body = res
            .bytes()
            .await
            .context("reading FCM OAuth token response")?;
        if !status.is_success() {
            bail!("FCM OAuth token exchange returned HTTP {}", status.as_u16());
        }
        let parsed: OAuthTokenResponse =
            serde_json::from_slice(&body).context("parsing FCM OAuth token JSON")?;
        if parsed.access_token.is_empty() {
            bail!("FCM OAuth token response missing access_token");
        }
        let ttl = parsed.expires_in.saturating_sub(ACCESS_TOKEN_MARGIN_SECS);
        *guard = Some((
            Instant::now() + Duration::from_secs(ttl),
            parsed.access_token.clone(),
        ));
        Ok(parsed.access_token)
    }

    /// Invalidate the cached OAuth access token once if it still matches `used`.
    async fn invalidate_access_token(&self, used: &str) {
        let mut guard = self.access.lock().await;
        if guard.as_ref().is_some_and(|(_, cur)| cur == used) {
            *guard = None;
        }
    }

    /// Send one validated FCM push record targeting `fid` and map the provider answer per contract §3.4.
    pub async fn send(&self, rec: &Record) -> SendOutcome {
        let access = match self.access_token().await {
            Ok(t) => t,
            Err(e) => {
                tracing::error!(err = %e, "fcm: OAuth access token exchange failed");
                return SendOutcome::ProviderError;
            }
        };

        let url = format!(
            "{}/v1/projects/{}/messages:send",
            self.fcm_base, self.project_id
        );
        let collapse = rec.collapse_id();
        let mut message = serde_json::Map::new();
        message.insert("fid".into(), json!(rec.fcm_fid()));
        message.insert(
            "android".into(),
            json!({
                "priority": "HIGH",
                "ttl": "3600s",
                "collapse_key": collapse,
                "restricted_package_name": rec.app,
            }),
        );
        // Data-only message: `TheuthMessagingService.onMessageReceived` posts the notification itself
        // so it can carry the "Call me" / "Read aloud" actions and a tap intent with the routing
        // metadata. Title and body stay the fixed generic strings (never plaintext content).
        let mut data = serde_json::Map::new();
        data.insert("title".into(), json!(NOTIFICATION_TITLE));
        data.insert("body".into(), json!(rec.body_text()));
        data.insert("channel".into(), json!(rec.fcm_channel()));
        data.insert("tag".into(), json!(collapse));
        if let Some(cat) = rec.apns_category() {
            data.insert("category".into(), json!(cat));
        }
        if let Some(meta) = rec.meta.as_ref() {
            if let Some(s) = &meta.session {
                data.insert("session".into(), json!(s));
            }
            if let Some(t) = &meta.turn {
                data.insert("turn".into(), json!(t));
            }
            if let Some(a) = &meta.attention {
                data.insert("attention".into(), json!(a));
            }
            if let Some(e) = &meta.engine {
                data.insert("engine".into(), json!(e));
            }
            if let Some(enc) = &meta.enc {
                data.insert("enc".into(), json!(enc));
            }
        }
        message.insert("data".into(), Value::Object(data));
        let payload = json!({ "message": Value::Object(message) });

        let res = self
            .http
            .post(&url)
            .header("authorization", format!("Bearer {access}"))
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
                    "fcm: request failed"
                );
                return SendOutcome::ProviderError;
            }
        };

        let status = res.status().as_u16();
        if status == 200 {
            return SendOutcome::Sent;
        }
        let body = res.bytes().await.unwrap_or_default();
        let parsed = parse_fcm_error(&body);

        match status {
            404 if parsed.is_code("UNREGISTERED") => SendOutcome::Gone(gone::UNREGISTERED),
            400 if parsed.is_code("INVALID_ARGUMENT") && parsed.has_target_field_violation() => {
                SendOutcome::Gone(gone::BAD_TOKEN)
            }
            403 if parsed.is_code("SENDER_ID_MISMATCH") => SendOutcome::Gone(gone::WRONG_APP),
            429 => SendOutcome::RateLimited,
            401 => {
                self.invalidate_access_token(&access).await;
                tracing::error!(
                    status,
                    code = ?parsed.error_code,
                    "fcm: OAuth credential rejected; invalidated cached access token"
                );
                SendOutcome::ProviderError
            }
            _ => {
                tracing::warn!(
                    status,
                    error_status = ?parsed.status,
                    code = ?parsed.error_code,
                    app = %rec.app,
                    tok = %rec.token_log_prefix(),
                    "fcm: provider error"
                );
                SendOutcome::ProviderError
            }
        }
    }
}

#[derive(Default)]
struct FcmErrorInfo {
    status: Option<String>,
    error_code: Option<String>,
    field_violations: Vec<String>,
}

impl FcmErrorInfo {
    fn is_code(&self, code: &str) -> bool {
        self.error_code.as_deref() == Some(code) || self.status.as_deref() == Some(code)
    }

    fn has_target_field_violation(&self) -> bool {
        self.field_violations
            .iter()
            .any(|f| f == "message.fid" || f == "message.token")
    }
}

fn parse_fcm_error(body: &[u8]) -> FcmErrorInfo {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return FcmErrorInfo::default();
    };
    let Some(err) = v.get("error") else {
        return FcmErrorInfo::default();
    };
    let mut info = FcmErrorInfo {
        status: err.get("status").and_then(Value::as_str).map(str::to_owned),
        error_code: None,
        field_violations: Vec::new(),
    };
    if let Some(details) = err.get("details").and_then(Value::as_array) {
        for detail in details {
            if info.error_code.is_none()
                && let Some(c) = detail.get("errorCode").and_then(Value::as_str)
            {
                info.error_code = Some(c.to_owned());
            }
            if let Some(violations) = detail.get("fieldViolations").and_then(Value::as_array) {
                for fv in violations {
                    if let Some(field) = fv.get("field").and_then(Value::as_str) {
                        info.field_violations.push(field.to_owned());
                    }
                }
            }
        }
    }
    info
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der};
    use aws_lc_rs::rsa::KeySize;
    use aws_lc_rs::signature::{KeyPair, UnparsedPublicKey};
    use axum::Router;
    use axum::extract::Form;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use base64::Engine;
    use tokio::sync::Mutex as AsyncMutex;

    use super::*;
    use crate::record::{EVENT_NEEDS_YOU, EVENT_TURN_FAILED, FAMILY_FCM};

    pub(crate) fn gen_test_rsa_sa_json(token_uri: &str) -> (String, Vec<u8>) {
        let kp = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        let pub_bytes = kp.public_key().as_ref().to_vec();
        let der: Pkcs8V1Der<'static> = kp.as_der().unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----\n");
        let sa = json!({
            "client_email": "fcm-sender@theuth-test.iam.gserviceaccount.com",
            "private_key": pem,
            "token_uri": token_uri,
            "project_id": "theuth-test-proj",
        })
        .to_string();
        (sa, pub_bytes)
    }

    #[test]
    fn rs256_assertion_shape_and_verification() {
        let (sa, pub_bytes) = gen_test_rsa_sa_json("https://oauth2.googleapis.com/token");
        let fcm = Fcm::new(&sa, None).unwrap();
        let jwt = fcm.mint_assertion_at(1_700_000_000).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);

        let hdr: Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(parts[0])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(hdr["alg"], "RS256");
        assert_eq!(hdr["typ"], "JWT");

        let claims: Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(parts[1])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            claims["iss"],
            "fcm-sender@theuth-test.iam.gserviceaccount.com"
        );
        assert_eq!(claims["scope"], FCM_SCOPE);
        assert_eq!(claims["aud"], "https://oauth2.googleapis.com/token");
        assert_eq!(claims["iat"], 1_700_000_000);
        assert_eq!(claims["exp"], 1_700_003_600);

        let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(parts[2])
            .unwrap();
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, &pub_bytes)
            .verify(signing_input.as_bytes(), &sig)
            .unwrap();
    }

    #[tokio::test]
    async fn stub_fcm_oauth_cache_payload_and_error_mapping() {
        #[derive(Default)]
        struct Capture {
            next: (StatusCode, String),
            last_auth: String,
            last_body: Value,
        }

        let token_hits = Arc::new(AtomicUsize::new(0));
        let cap = Arc::new(AsyncMutex::new(Capture {
            next: (StatusCode::OK, r#"{"name":"projects/p/messages/1"}"#.into()),
            ..Default::default()
        }));

        let hits_r = token_hits.clone();
        let cap_r = cap.clone();
        let router = Router::new()
            .route(
                "/token",
                post(move |Form(f): Form<HashMap<String, String>>| {
                    let hits = hits_r.clone();
                    async move {
                        assert_eq!(f.get("grant_type").map(String::as_str), Some(GRANT_TYPE));
                        assert!(
                            f.get("assertion")
                                .is_some_and(|a| a.split('.').count() == 3)
                        );
                        let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                        (
                            StatusCode::OK,
                            json!({ "access_token": format!("ya29.tok-{n}"), "expires_in": 3600 })
                                .to_string(),
                        )
                    }
                }),
            )
            .route(
                "/v1/projects/theuth-test-proj/messages:send",
                post(move |headers: HeaderMap, body: axum::body::Bytes| {
                    let cap = cap_r.clone();
                    async move {
                        let mut g = cap.lock().await;
                        g.last_auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned();
                        g.last_body = serde_json::from_slice(&body).unwrap_or_default();
                        g.next.clone()
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });

        let (sa, _) = gen_test_rsa_sa_json(&format!("http://{addr}/token"));
        let fcm = Fcm::new(&sa, Some(format!("http://{addr}"))).unwrap();

        let rec = Record {
            event: EVENT_NEEDS_YOU,
            family: FAMILY_FCM,
            flags: 0,
            app: "io.theuth.android".into(),
            token: b"fcm-fid-abc123".to_vec(),
            meta: Some(crate::record::PushMeta {
                session: Some("sess-1".into()),
                turn: None,
                attention: Some("ask:sess-1:q1".into()),
                engine: Some("eng-a".into()),
                enc: Some("AQID".into()),
            }),
        };

        // First send exchanges token and sends an exact FCM v1 data-only fid payload: the app's
        // messaging service posts the notification (with actions) from these fields.
        assert_eq!(fcm.send(&rec).await, SendOutcome::Sent);
        assert_eq!(token_hits.load(Ordering::SeqCst), 1);
        {
            let g = cap.lock().await;
            assert_eq!(g.last_auth, "Bearer ya29.tok-1");
            assert_eq!(g.last_body["message"]["fid"], "fcm-fid-abc123");
            assert!(g.last_body["message"].get("token").is_none());
            assert!(g.last_body["message"].get("notification").is_none());
            assert!(
                g.last_body["message"]["android"]
                    .get("notification")
                    .is_none()
            );
            assert_eq!(g.last_body["message"]["android"]["priority"], "HIGH");
            assert_eq!(g.last_body["message"]["android"]["ttl"], "3600s");
            assert_eq!(g.last_body["message"]["android"]["collapse_key"], "e2");
            assert_eq!(
                g.last_body["message"]["android"]["restricted_package_name"],
                "io.theuth.android"
            );
            assert_eq!(
                g.last_body["message"]["data"],
                json!({
                    "title": "theuth",
                    "body": "Needs you",
                    "channel": "needs_you",
                    "tag": "e2",
                    "category": "theuth.needs_you",
                    "session": "sess-1",
                    "attention": "ask:sess-1:q1",
                    "engine": "eng-a",
                    "enc": "AQID",
                })
            );
        }

        // Second send reuses cached OAuth token
        let rec3 = Record {
            event: EVENT_TURN_FAILED,
            family: FAMILY_FCM,
            flags: 0,
            app: "io.theuth.android".into(),
            token: b"fcm-fid-abc123".to_vec(),
            meta: None,
        };
        assert_eq!(fcm.send(&rec3).await, SendOutcome::Sent);
        assert_eq!(token_hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            cap.lock().await.last_body["message"]["data"],
            json!({
                "title": "theuth",
                "body": "Turn failed",
                "channel": "turns",
                "tag": "e3",
                "category": "theuth.turn_failed",
            })
        );

        // Full contract §3.4 FCM error mapping table
        let cases = [
            (
                StatusCode::NOT_FOUND,
                r#"{"error":{"code":404,"status":"NOT_FOUND","details":[{"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"UNREGISTERED"}]}}"#,
                SendOutcome::Gone(gone::UNREGISTERED),
            ),
            (
                StatusCode::BAD_REQUEST,
                r#"{"error":{"code":400,"status":"INVALID_ARGUMENT","details":[{"@type":"type.googleapis.com/google.rpc.BadRequest","fieldViolations":[{"field":"message.fid","description":"bad"}]}]}}"#,
                SendOutcome::Gone(gone::BAD_TOKEN),
            ),
            (
                StatusCode::BAD_REQUEST,
                r#"{"error":{"code":400,"status":"INVALID_ARGUMENT","details":[{"@type":"type.googleapis.com/google.rpc.BadRequest","fieldViolations":[{"field":"message.token","description":"bad"}]}]}}"#,
                SendOutcome::Gone(gone::BAD_TOKEN),
            ),
            (
                StatusCode::BAD_REQUEST,
                r#"{"error":{"code":400,"status":"INVALID_ARGUMENT","details":[{"@type":"type.googleapis.com/google.rpc.BadRequest","fieldViolations":[{"field":"message.android.ttl","description":"bad"}]}]}}"#,
                SendOutcome::ProviderError,
            ),
            (
                StatusCode::FORBIDDEN,
                r#"{"error":{"code":403,"status":"PERMISSION_DENIED","details":[{"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"SENDER_ID_MISMATCH"}]}}"#,
                SendOutcome::Gone(gone::WRONG_APP),
            ),
            (
                StatusCode::TOO_MANY_REQUESTS,
                r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"QUOTA_EXCEEDED"}]}}"#,
                SendOutcome::RateLimited,
            ),
            (
                StatusCode::UNAUTHORIZED,
                r#"{"error":{"code":401,"status":"UNAUTHENTICATED","details":[{"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"THIRD_PARTY_AUTH_ERROR"}]}}"#,
                SendOutcome::ProviderError,
            ),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                r#"{"error":{"code":500,"status":"INTERNAL"}}"#,
                SendOutcome::ProviderError,
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                r#"{"error":{"code":503,"status":"UNAVAILABLE"}}"#,
                SendOutcome::ProviderError,
            ),
        ];

        for (status, body, expected) in cases {
            cap.lock().await.next = (status, body.to_owned());
            let got = fcm.send(&rec).await;
            assert_eq!(got, expected, "status={status} body={body}");
        }

        // 401 invalidated the token, so next 200 triggers a fresh token exchange
        cap.lock().await.next = (StatusCode::OK, r#"{"name":"ok"}"#.into());
        assert_eq!(fcm.send(&rec).await, SendOutcome::Sent);
        assert_eq!(token_hits.load(Ordering::SeqCst), 2);
        assert_eq!(cap.lock().await.last_auth, "Bearer ya29.tok-2");
    }
}
