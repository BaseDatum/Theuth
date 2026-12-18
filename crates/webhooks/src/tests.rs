//! Comprehensive unit and pipeline tests for `webhooks` (no network).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::Bytes;
use hmac::{Hmac, KeyInit as _, Mac as _};
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt as _, Full};
use jsonrpsee::Extensions;
use parking_lot::Mutex;
use sha1::Sha1;
use sha2::Sha256;
use tempfile::TempDir;

use crate::endpoint::{
    BodySizeSpec, Endpoint, EndpointFile, HmacAlgo, HmacConfig, HmacEncoding, Scheme, parse_bytes,
    render_yaml, write_atomic,
};
use crate::grants;
use crate::handler::{RateLimitConfig, WebhookHandler};
use crate::press::HumanPress;
use crate::rpc::WebhooksApiServer as _;
use crate::service::{ApprovalStatus, CreateEndpointRequest, WebhookService, WebhooksError};
use crate::store::{NewEvent, RETENTION_MAX_AGE_MS, RETENTION_MAX_ROWS, Store};
use crate::verify::{VerifyError, verify_with_secrets};
use crate::watch;
use crate::wire::{Host, Inbound, Match, ReceiverStatus};

type HmacSha256 = Hmac<Sha256>;
type HmacSha1 = Hmac<Sha1>;

fn hmac_sha256_bytes(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = HmacSha256::new_from_slice(key).unwrap();
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

fn hmac_sha1_bytes(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = HmacSha1::new_from_slice(key).unwrap();
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

/// Recording mock [`Host`] for tests.
#[derive(Default)]
struct MockHost {
    dispatched: Mutex<Vec<(Inbound, bool, Option<String>)>>,
    receiver: Mutex<ReceiverStatus>,
    disabled: Mutex<bool>,
    ensure_calls: Mutex<Vec<Option<String>>>,
    enable_calls: Mutex<Vec<Option<String>>>,
    disable_calls: Mutex<usize>,
    reply_matches: Mutex<Vec<Match>>,
}

impl MockHost {
    fn new(state: &str) -> Self {
        Self {
            dispatched: Mutex::new(Vec::new()),
            receiver: Mutex::new(ReceiverStatus {
                host: "events.sky.tun.zip".into(),
                url_base: "https://events.sky.tun.zip".into(),
                engine: "test-engine".into(),
                state: state.into(),
                share_id: (state == "live").then(|| "sh_1".into()),
            }),
            disabled: Mutex::new(false),
            ensure_calls: Mutex::new(Vec::new()),
            enable_calls: Mutex::new(Vec::new()),
            disable_calls: Mutex::new(0),
            reply_matches: Mutex::new(vec![Match {
                routine: "ci-watch".into(),
                outcome: "fired".into(),
                reason: None,
                target: None,
            }]),
        }
    }
}

#[async_trait::async_trait]
impl Host for MockHost {
    async fn dispatch(
        &self,
        ev: Inbound,
        dry_run: bool,
        only: Option<String>,
    ) -> Result<Vec<Match>, String> {
        self.dispatched.lock().push((ev, dry_run, only));
        Ok(self.reply_matches.lock().clone())
    }

    async fn receiver_status(&self) -> ReceiverStatus {
        self.receiver.lock().clone()
    }

    async fn receiver_ensure(
        &self,
        _press: share::receiver::OwnerPress,
        name: Option<String>,
    ) -> Result<ReceiverStatus, String> {
        self.ensure_calls.lock().push(name);
        if *self.disabled.lock() {
            return Ok(self.receiver.lock().clone());
        }
        let mut st = self.receiver.lock();
        st.state = "live".into();
        st.share_id = Some("sh_live".into());
        Ok(st.clone())
    }

    async fn receiver_enable(
        &self,
        _press: share::receiver::OwnerPress,
        name: Option<String>,
    ) -> Result<ReceiverStatus, String> {
        self.enable_calls.lock().push(name);
        *self.disabled.lock() = false;
        let mut st = self.receiver.lock();
        st.state = "live".into();
        st.share_id = Some("sh_live".into());
        Ok(st.clone())
    }

    async fn receiver_disable(&self) -> Result<ReceiverStatus, String> {
        *self.disable_calls.lock() += 1;
        *self.disabled.lock() = true;
        let mut st = self.receiver.lock();
        if st.state != "none" {
            st.state = "stopped".into();
        }
        Ok(st.clone())
    }
}

struct TestEnv {
    _dir: TempDir,
    service: Arc<WebhookService>,
    handler: WebhookHandler,
    vault: Arc<secrets::Vault>,
    host: Arc<MockHost>,
    clock_ms: Arc<AtomicU64>,
}

impl TestEnv {
    async fn new(rate_limit: RateLimitConfig) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let events_dir = dir.path().join("events");
        std::fs::create_dir_all(&events_dir).unwrap();
        let store = Store::open(&dir.path().join("webhooks.sqlite"))
            .await
            .unwrap();
        let vault = Arc::new(
            secrets::Vault::open(dir.path(), secrets::KeyStore::File)
                .await
                .unwrap(),
        );
        let host = Arc::new(MockHost::new("live"));
        let now = platform::time::now_ms();
        let clock_ms = Arc::new(AtomicU64::new(now));
        let clock_clone = clock_ms.clone();
        let service = Arc::new(
            WebhookService::new(events_dir, store, host.clone())
                .with_rate_limit(rate_limit)
                .with_clock(Arc::new(move || clock_clone.load(Ordering::SeqCst))),
        );
        service.attach_vault(vault.clone()).await.unwrap();
        let handler = WebhookHandler::new(service.clone());
        Self {
            _dir: dir,
            service,
            handler,
            vault,
            host,
            clock_ms,
        }
    }

    async fn add_endpoint(&self, name: &str, file: EndpointFile, approve: bool) -> Endpoint {
        let yaml = render_yaml(&file).unwrap();
        write_atomic(self.service.events_dir(), name, &yaml).unwrap();
        self.service.reload_all().await.unwrap();
        if approve {
            self.service
                .approve_endpoint(name, None, &HumanPress::for_test())
                .await
                .unwrap();
        }
        parse_bytes(name, yaml.as_bytes()).unwrap()
    }
}

async fn read_json(resp: http::Response<crate::RespBody>) -> (StatusCode, serde_json::Value) {
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, val)
}

fn visitor_v4(a: u8, b: u8, c: u8, d: u8) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(a, b, c, d)), 44321)
}

fn base_file(id: &str, scheme: Scheme, secret: &str) -> EndpointFile {
    EndpointFile {
        id: id.into(),
        scheme,
        secret: secret.into(),
        grace: "24h".into(),
        max_body: BodySizeSpec::Text("1MiB".into()),
        allow_ips: vec![],
        enabled: true,
        note: "test".into(),
        hmac: None,
        type_from: None,
        id_from: None,
    }
}

// ============================================================================
// 1. Endpoint YAML validation
// ============================================================================

#[test]
fn endpoint_yaml_validation() {
    let good = r#"
id: k7Qx2mPa9rTe4vWb
scheme: github
secret: events.github-theuth
grace: 24h
max_body: 1MiB
allow_ips:
  - 192.30.252.0/22
  - 140.82.112.1
enabled: true
note: "GitHub App"
"#;
    let ep = parse_bytes("github-theuth", good.as_bytes()).unwrap();
    assert_eq!(ep.id, "k7Qx2mPa9rTe4vWb");
    assert_eq!(ep.scheme, Scheme::Github);
    assert_eq!(ep.max_body, 1024 * 1024);
    assert_eq!(ep.grace, Duration::from_secs(24 * 3600));
    assert_eq!(ep.allow_ips.len(), 2);
    assert!(ep.allows_ip(IpAddr::V4(Ipv4Addr::new(192, 30, 252, 5))));
    assert!(ep.allows_ip(IpAddr::V4(Ipv4Addr::new(140, 82, 112, 1))));
    // IPv4-mapped IPv6 canonicalizes to IPv4.
    assert!(ep.allows_ip(IpAddr::V6(Ipv6Addr::new(
        0, 0, 0, 0, 0, 0xffff, 0xc01e, 0xfc05
    ))));
    assert!(!ep.allows_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));

    // Bad names
    assert!(parse_bytes("", good.as_bytes()).is_err());
    assert!(parse_bytes("-bad", good.as_bytes()).is_err());
    assert!(parse_bytes("BadUpper", good.as_bytes()).is_err());
    assert!(parse_bytes(&"a".repeat(33), good.as_bytes()).is_err());

    // Bad id (too short / non-alnum)
    let bad_id = good.replace("k7Qx2mPa9rTe4vWb", "short");
    assert!(parse_bytes("ok-name", bad_id.as_bytes()).is_err());
    let bad_id2 = good.replace("k7Qx2mPa9rTe4vWb", "k7Qx2mPa9rTe4vW_");
    assert!(parse_bytes("ok-name", bad_id2.as_bytes()).is_err());

    // Bad secret name (slash forbidden)
    let bad_secret = good.replace("events.github-theuth", "events/github");
    assert!(parse_bytes("ok-name", bad_secret.as_bytes()).is_err());

    // max_body ceiling (5MiB) and zero
    let too_big = good.replace("1MiB", "6MiB");
    assert!(parse_bytes("ok-name", too_big.as_bytes()).is_err());
    let zero_body = good.replace("1MiB", "0");
    assert!(parse_bytes("ok-name", zero_body.as_bytes()).is_err());
    let at_cap = good.replace("1MiB", "5MiB");
    assert_eq!(
        parse_bytes("ok-name", at_cap.as_bytes()).unwrap().max_body,
        5 * 1024 * 1024
    );

    // Bad CIDR
    let bad_cidr = good.replace("192.30.252.0/22", "not-an-ip/99");
    assert!(parse_bytes("ok-name", bad_cidr.as_bytes()).is_err());

    // hmac block required for scheme: hmac, forbidden for others
    let hmac_missing = "id: k7Qx2mPa9rTe4vWb\nscheme: hmac\nsecret: events.h\n";
    assert!(parse_bytes("my-hmac", hmac_missing.as_bytes()).is_err());
    let hmac_extra = "id: k7Qx2mPa9rTe4vWb\nscheme: github\nsecret: events.g\nhmac: { header: X-Sig, algo: sha256, encoding: hex }\n";
    assert!(parse_bytes("my-gh", hmac_extra.as_bytes()).is_err());

    let hmac_good = r#"
id: k7Qx2mPa9rTe4vWb
scheme: hmac
secret: events.h
hmac: { header: X-Signature, algo: sha256, encoding: hex, prefix: "sha256=" }
type_from: header:X-Event-Type
id_from: json:meta.delivery_id
"#;
    let ep = parse_bytes("my-hmac", hmac_good.as_bytes()).unwrap();
    assert_eq!(ep.scheme, Scheme::Hmac);
    assert!(ep.hmac.is_some());

    // Invalid type_from
    let bad_src = hmac_good.replace("header:X-Event-Type", "cookie:foo");
    assert!(parse_bytes("my-hmac", bad_src.as_bytes()).is_err());

    // Unknown YAML field rejected
    let unknown_field = format!("{good}\nextra_field: 123\n");
    assert!(parse_bytes("ok-name", unknown_field.as_bytes()).is_err());
}

// ============================================================================
// 2. All six verification presets: known-good, tampered body, wrong secret, stale timestamp
// ============================================================================

#[test]
fn verify_github_preset() {
    let secret = "gh-secret-123";
    let body = br#"{"action":"opened","number":42}"#;
    let sig = format!(
        "sha256={}",
        hex::encode(hmac_sha256_bytes(secret.as_bytes(), body))
    );
    let ep = parse_bytes(
        "gh",
        render_yaml(&base_file("AbCdEfGh12345678", Scheme::Github, "events.gh"))
            .unwrap()
            .as_bytes(),
    )
    .unwrap();

    let mut headers = http::HeaderMap::new();
    headers.insert("x-hub-signature-256", sig.parse().unwrap());
    headers.insert("x-github-event", "pull_request".parse().unwrap());
    headers.insert("x-github-delivery", "deliv-1".parse().unwrap());

    let now_ms = 1_700_000_000_000;
    let v = verify_with_secrets(&ep, &headers, body, secret, None, now_ms).unwrap();
    assert_eq!(v.event_type, "pull_request");
    assert_eq!(v.delivery_id, "deliv-1");
    assert!(!v.used_previous_secret);

    // Tampered body
    assert_eq!(
        verify_with_secrets(
            &ep,
            &headers,
            br#"{"action":"closed"}"#,
            secret,
            None,
            now_ms
        ),
        Err(VerifyError::InvalidSignature)
    );
    // Wrong secret
    assert_eq!(
        verify_with_secrets(&ep, &headers, body, "wrong-secret", None, now_ms),
        Err(VerifyError::InvalidSignature)
    );
}

#[test]
fn verify_stripe_preset() {
    let secret = "whsec_stripe_test_key";
    let body = br#"{"id":"evt_123","type":"invoice.paid"}"#;
    let now_secs: i64 = 1_700_000_000;
    let now_ms = (now_secs as u64) * 1000;
    let payload = [format!("{now_secs}.").as_bytes(), body].concat();
    let v1 = hex::encode(hmac_sha256_bytes(secret.as_bytes(), &payload));
    let ep = parse_bytes(
        "stripe",
        render_yaml(&base_file(
            "StRiPe1234567890",
            Scheme::Stripe,
            "events.stripe",
        ))
        .unwrap()
        .as_bytes(),
    )
    .unwrap();

    let mut headers = http::HeaderMap::new();
    headers.insert(
        "stripe-signature",
        format!("t={now_secs},v1=deadbeef,v1={v1}").parse().unwrap(),
    );

    let v = verify_with_secrets(&ep, &headers, body, secret, None, now_ms).unwrap();
    assert_eq!(v.event_type, "invoice.paid");
    assert_eq!(v.delivery_id, "evt_123");

    // Tampered body
    assert_eq!(
        verify_with_secrets(&ep, &headers, br#"{"id":"evt_999"}"#, secret, None, now_ms),
        Err(VerifyError::InvalidSignature)
    );
    // Wrong secret
    assert_eq!(
        verify_with_secrets(&ep, &headers, body, "wrong", None, now_ms),
        Err(VerifyError::InvalidSignature)
    );
    // Stale timestamp (> 5 min old)
    assert_eq!(
        verify_with_secrets(&ep, &headers, body, secret, None, now_ms + 301_000),
        Err(VerifyError::StaleTimestamp)
    );
    // Future timestamp (> 5 min ahead)
    assert_eq!(
        verify_with_secrets(&ep, &headers, body, secret, None, now_ms - 301_000),
        Err(VerifyError::StaleTimestamp)
    );
}

#[test]
fn verify_slack_preset() {
    let secret = "slack-signing-secret";
    let body = br#"{"type":"event_callback","event_id":"Ev01","event":{"type":"app_mention"}}"#;
    let now_secs: i64 = 1_700_000_000;
    let now_ms = (now_secs as u64) * 1000;
    let payload = [format!("v0:{now_secs}:").as_bytes(), body].concat();
    let sig = format!(
        "v0={}",
        hex::encode(hmac_sha256_bytes(secret.as_bytes(), &payload))
    );
    let ep = parse_bytes(
        "slack",
        render_yaml(&base_file(
            "SlAcK12345678901",
            Scheme::Slack,
            "events.slack",
        ))
        .unwrap()
        .as_bytes(),
    )
    .unwrap();

    let mut headers = http::HeaderMap::new();
    headers.insert("x-slack-signature", sig.parse().unwrap());
    headers.insert(
        "x-slack-request-timestamp",
        now_secs.to_string().parse().unwrap(),
    );

    let v = verify_with_secrets(&ep, &headers, body, secret, None, now_ms).unwrap();
    assert_eq!(v.event_type, "app_mention");
    assert_eq!(v.delivery_id, "Ev01");
    assert!(v.slack_challenge.is_none());

    // Tampered body
    assert_eq!(
        verify_with_secrets(&ep, &headers, br#"{"type":"other"}"#, secret, None, now_ms),
        Err(VerifyError::InvalidSignature)
    );
    // Wrong secret
    assert_eq!(
        verify_with_secrets(&ep, &headers, body, "wrong", None, now_ms),
        Err(VerifyError::InvalidSignature)
    );
    // Stale timestamp
    assert_eq!(
        verify_with_secrets(&ep, &headers, body, secret, None, now_ms + 305_000),
        Err(VerifyError::StaleTimestamp)
    );
}

#[test]
fn verify_standard_webhooks_preset() {
    let key_bytes = [0x42u8; 32];
    let secret = format!("whsec_{}", B64.encode(key_bytes));
    let msg_id = "msg_2KWPBgLlAfxdpx2AI54pPJ85f4W";
    let now_secs: i64 = 1_700_000_000;
    let now_ms = (now_secs as u64) * 1000;
    let body = br#"{"type":"order.created","data":{"id":7}}"#;
    let payload = [format!("{msg_id}.{now_secs}.").as_bytes(), body].concat();
    let sig_b64 = B64.encode(hmac_sha256_bytes(&key_bytes, &payload));
    let ep = parse_bytes(
        "std",
        render_yaml(&base_file(
            "StAnDaRd12345678",
            Scheme::Standard,
            "events.std",
        ))
        .unwrap()
        .as_bytes(),
    )
    .unwrap();

    let mut headers = http::HeaderMap::new();
    headers.insert("webhook-id", msg_id.parse().unwrap());
    headers.insert("webhook-timestamp", now_secs.to_string().parse().unwrap());
    headers.insert(
        "webhook-signature",
        format!("v1,AAAA v1,{sig_b64}").parse().unwrap(),
    );

    let v = verify_with_secrets(&ep, &headers, body, &secret, None, now_ms).unwrap();
    assert_eq!(v.event_type, "order.created");
    assert_eq!(v.delivery_id, msg_id);

    // Tampered body
    assert_eq!(
        verify_with_secrets(
            &ep,
            &headers,
            br#"{"type":"tampered"}"#,
            &secret,
            None,
            now_ms
        ),
        Err(VerifyError::InvalidSignature)
    );
    // Wrong secret
    let wrong_secret = format!("whsec_{}", B64.encode([0x99u8; 32]));
    assert_eq!(
        verify_with_secrets(&ep, &headers, body, &wrong_secret, None, now_ms),
        Err(VerifyError::InvalidSignature)
    );
    // Stale timestamp
    assert_eq!(
        verify_with_secrets(&ep, &headers, body, &secret, None, now_ms + 360_000),
        Err(VerifyError::StaleTimestamp)
    );
}

#[test]
fn verify_hmac_preset_sha256_hex_and_sha1_base64() {
    let secret = "custom-hmac-secret";
    let body = br#"{"meta":{"id":"m-99"},"kind":"deploy"}"#;
    let now_ms = 1_700_000_000_000;

    // 1. SHA-256 + hex + prefix
    let mut f = base_file("HmAc256Hex123456", Scheme::Hmac, "events.hmac1");
    f.hmac = Some(HmacConfig {
        header: "X-Custom-Sig".into(),
        algo: HmacAlgo::Sha256,
        encoding: HmacEncoding::Hex,
        prefix: "sha256=".into(),
    });
    f.type_from = Some("json:kind".into());
    f.id_from = Some("json:meta.id".into());
    let ep = parse_bytes("hmac1", render_yaml(&f).unwrap().as_bytes()).unwrap();
    let sig = format!(
        "sha256={}",
        hex::encode(hmac_sha256_bytes(secret.as_bytes(), body))
    );
    let mut headers = http::HeaderMap::new();
    headers.insert("x-custom-sig", sig.parse().unwrap());
    let v = verify_with_secrets(&ep, &headers, body, secret, None, now_ms).unwrap();
    assert_eq!(v.event_type, "deploy");
    assert_eq!(v.delivery_id, "m-99");
    assert_eq!(
        verify_with_secrets(&ep, &headers, b"tampered", secret, None, now_ms),
        Err(VerifyError::InvalidSignature)
    );
    assert_eq!(
        verify_with_secrets(&ep, &headers, body, "wrong", None, now_ms),
        Err(VerifyError::InvalidSignature)
    );

    // 2. SHA-1 + base64 + no prefix
    let mut f2 = base_file("HmAcSha1B6412345", Scheme::Hmac, "events.hmac2");
    f2.hmac = Some(HmacConfig {
        header: "X-Sha1-Sig".into(),
        algo: HmacAlgo::Sha1,
        encoding: HmacEncoding::Base64,
        prefix: String::new(),
    });
    f2.type_from = Some("header:X-Ev".into());
    let ep2 = parse_bytes("hmac2", render_yaml(&f2).unwrap().as_bytes()).unwrap();
    let sig2 = B64.encode(hmac_sha1_bytes(secret.as_bytes(), body));
    let mut h2 = http::HeaderMap::new();
    h2.insert("x-sha1-sig", sig2.parse().unwrap());
    h2.insert("x-ev", "build.done".parse().unwrap());
    let v2 = verify_with_secrets(&ep2, &h2, body, secret, None, now_ms).unwrap();
    assert_eq!(v2.event_type, "build.done");
    assert_eq!(v2.delivery_id, crate::endpoint::sha256_hex(body));
    assert_eq!(
        verify_with_secrets(&ep2, &h2, b"tampered-sha1", secret, None, now_ms),
        Err(VerifyError::InvalidSignature)
    );
    assert_eq!(
        verify_with_secrets(&ep2, &h2, body, "wrong", None, now_ms),
        Err(VerifyError::InvalidSignature)
    );
}

#[test]
fn verify_bearer_preset() {
    let secret = "bearer-tok-987654";
    let body = br#"{"event":"ping"}"#;
    let now_ms = 1_700_000_000_000;
    let mut f = base_file("BeArEr1234567890", Scheme::Bearer, "events.bearer");
    f.type_from = Some("json:event".into());
    f.id_from = Some("header:X-Delivery".into());
    let ep = parse_bytes("bearer", render_yaml(&f).unwrap().as_bytes()).unwrap();

    let mut headers = http::HeaderMap::new();
    headers.insert("authorization", format!("Bearer {secret}").parse().unwrap());
    headers.insert("x-delivery", "b-1".parse().unwrap());

    let v = verify_with_secrets(&ep, &headers, body, secret, None, now_ms).unwrap();
    assert_eq!(v.event_type, "ping");
    assert_eq!(v.delivery_id, "b-1");

    // Wrong secret
    assert_eq!(
        verify_with_secrets(&ep, &headers, body, "other-tok", None, now_ms),
        Err(VerifyError::InvalidSignature)
    );
    // Missing Authorization header
    assert!(verify_with_secrets(&ep, &http::HeaderMap::new(), body, secret, None, now_ms).is_err());
    // Wrong scheme prefix
    let mut bad_scheme = http::HeaderMap::new();
    bad_scheme.insert("authorization", format!("Basic {secret}").parse().unwrap());
    assert!(verify_with_secrets(&ep, &bad_scheme, body, secret, None, now_ms).is_err());
}

// ============================================================================
// 3. Grace window for rotated secret (back = 1)
// ============================================================================

#[tokio::test]
async fn grace_window_accepts_previous_secret_only_within_grace() {
    let env = TestEnv::new(RateLimitConfig::default()).await;
    let mut f = base_file("GrAcE12345678901", Scheme::Github, "events.grace");
    f.grace = "1h".into();
    let _ep = env.add_endpoint("grace", f, true).await;

    // Write v1, then rotate to v2.
    env.vault
        .set("events.grace", "secret-v1", Some("v1"), "test")
        .await
        .unwrap();
    env.vault
        .set("events.grace", "secret-v2", Some("v2"), "test")
        .await
        .unwrap();

    // Sign with v1 (the rotated-out secret).
    let body = br#"{"action":"ping"}"#;
    let sig_v1 = format!(
        "sha256={}",
        hex::encode(hmac_sha256_bytes(b"secret-v1", body))
    );

    // Within 1h grace window (30 min after rotation) -> 202 Accepted.
    let base_now = env.clock_ms.load(Ordering::SeqCst);
    env.clock_ms
        .store(base_now + 30 * 60 * 1000, Ordering::SeqCst);
    let req1 = Request::builder()
        .method(Method::POST)
        .header("x-hub-signature-256", &sig_v1)
        .header("x-github-event", "ping")
        .header("x-github-delivery", "grace-ok")
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();
    let (status, _) = read_json(
        env.handler
            .handle_request(req1, "/GrAcE12345678901", visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    // Past 1h grace window (61 min after rotation) -> 401 Unauthorized.
    env.clock_ms
        .store(base_now + 61 * 60 * 1000, Ordering::SeqCst);
    let req2 = Request::builder()
        .method(Method::POST)
        .header("x-hub-signature-256", &sig_v1)
        .header("x-github-event", "ping")
        .header("x-github-delivery", "grace-expired")
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();
    let (status2, _) = read_json(
        env.handler
            .handle_request(req2, "/GrAcE12345678901", visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(status2, StatusCode::UNAUTHORIZED);

    // Current secret v2 still works after grace expires.
    let sig_v2 = format!(
        "sha256={}",
        hex::encode(hmac_sha256_bytes(b"secret-v2", body))
    );
    let req3 = Request::builder()
        .method(Method::POST)
        .header("x-hub-signature-256", &sig_v2)
        .header("x-github-event", "ping")
        .header("x-github-delivery", "current-ok")
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();
    let (status3, _) = read_json(
        env.handler
            .handle_request(req3, "/GrAcE12345678901", visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(status3, StatusCode::ACCEPTED);
}

// ============================================================================
// 4. Slack url_verification
// ============================================================================

#[tokio::test]
async fn slack_url_verification_returns_challenge_without_dispatch() {
    let env = TestEnv::new(RateLimitConfig::default()).await;
    let f = base_file("SlAcKuRl12345678", Scheme::Slack, "events.slack");
    env.add_endpoint("slack", f, true).await;
    env.vault
        .set("events.slack", "slack-sec", None, "test")
        .await
        .unwrap();

    let now_secs = env.clock_ms.load(Ordering::SeqCst) / 1000;
    let body = br#"{"type":"url_verification","challenge":"ch_abc123"}"#;
    let payload = [format!("v0:{now_secs}:").as_bytes(), body].concat();
    let sig = format!(
        "v0={}",
        hex::encode(hmac_sha256_bytes(b"slack-sec", &payload))
    );

    let req = Request::builder()
        .method(Method::POST)
        .header("x-slack-signature", &sig)
        .header("x-slack-request-timestamp", now_secs.to_string())
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();

    let (status, val) = read_json(
        env.handler
            .handle_request(req, "/SlAcKuRl12345678", visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(val, serde_json::json!({ "challenge": "ch_abc123" }));
    // Not persisted and not dispatched.
    assert!(
        env.service
            .list_events(Some("slack"), Some(10))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(env.host.dispatched.lock().is_empty());

    // Invalid signature on url_verification is rejected with 401.
    let bad_req = Request::builder()
        .method(Method::POST)
        .header("x-slack-signature", "v0=deadbeef")
        .header("x-slack-request-timestamp", now_secs.to_string())
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();
    let (bad_s, _) = read_json(
        env.handler
            .handle_request(bad_req, "/SlAcKuRl12345678", visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(bad_s, StatusCode::UNAUTHORIZED);
}

// ============================================================================
// 5. Pipeline checks: 405, 404 (unapproved + changed), 403, 413, 429, 503, 401, 200 dup, 202
// ============================================================================

#[tokio::test]
async fn handler_pipeline_status_codes_and_dedupe() {
    let env = TestEnv::new(RateLimitConfig::default()).await;
    let mut f = base_file("PiPeLiNe12345678", Scheme::Github, "events.pipe");
    f.max_body = BodySizeSpec::Text("64".into());
    f.allow_ips = vec!["10.0.0.0/8".into()];
    // Start unapproved.
    env.add_endpoint("pipe", f.clone(), false).await;
    env.vault
        .set("events.pipe", "pipe-secret", None, "test")
        .await
        .unwrap();

    // 405 Method Not Allowed (GET)
    let get_req = Request::builder()
        .method(Method::GET)
        .body(Full::new(Bytes::new()))
        .unwrap();
    let (s, _) = read_json(
        env.handler
            .handle_request(get_req, "/PiPeLiNe12345678", visitor_v4(10, 0, 0, 1))
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);

    // 404 when unapproved
    let body = br#"{"ok":true}"#;
    let sig = format!(
        "sha256={}",
        hex::encode(hmac_sha256_bytes(b"pipe-secret", body))
    );
    let make_req = |deliv: &str, b: &'static [u8]| {
        Request::builder()
            .method(Method::POST)
            .header("x-hub-signature-256", &sig)
            .header("x-github-event", "push")
            .header("x-github-delivery", deliv)
            .body(Full::new(Bytes::from_static(b)))
            .unwrap()
    };
    let (s, _) = read_json(
        env.handler
            .handle_request(
                make_req("d0", body),
                "/PiPeLiNe12345678",
                visitor_v4(10, 0, 0, 1),
            )
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Approve it now.
    env.service
        .approve_endpoint("pipe", None, &HumanPress::for_test())
        .await
        .unwrap();

    // 403 IP denied
    let (s, _) = read_json(
        env.handler
            .handle_request(
                make_req("d1", body),
                "/PiPeLiNe12345678",
                visitor_v4(192, 168, 1, 1),
            )
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // 413 via Content-Length header
    let req_cl = Request::builder()
        .method(Method::POST)
        .header("content-length", "100")
        .body(Full::new(Bytes::from_static(b"small")))
        .unwrap();
    let (s, _) = read_json(
        env.handler
            .handle_request(req_cl, "/PiPeLiNe12345678", visitor_v4(10, 0, 0, 1))
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);

    // 413 via streamed body without Content-Length (> 64 bytes)
    let big_body = vec![b'x'; 65];
    let req_stream = Request::builder()
        .method(Method::POST)
        .body(Full::new(Bytes::from(big_body)))
        .unwrap();
    let (s, _) = read_json(
        env.handler
            .handle_request(req_stream, "/PiPeLiNe12345678", visitor_v4(10, 0, 0, 1))
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);

    // 202 Accepted on valid request
    let (s, val) = read_json(
        env.handler
            .handle_request(
                make_req("d-dup", body),
                "/PiPeLiNe12345678?foo=1",
                visitor_v4(10, 0, 0, 1),
            )
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let ev_id = val["id"].as_str().unwrap().to_owned();
    assert!(ev_id.starts_with("ev_"));
    assert_eq!(ev_id.len(), 29);

    // Let async dispatch task complete.
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(env.host.dispatched.lock().len(), 1);
    let stored = env
        .service
        .store()
        .get_event(&ev_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.record.status, "dispatched");
    assert_eq!(stored.record.matched.len(), 1);

    // 200 duplicate on same delivery_id within 24 h (no second dispatch)
    let (s, val) = read_json(
        env.handler
            .handle_request(
                make_req("d-dup", body),
                "/PiPeLiNe12345678",
                visitor_v4(10, 0, 0, 1),
            )
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(val, serde_json::json!({ "duplicate": true }));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(env.host.dispatched.lock().len(), 1);

    // Edit file on disk after approval -> 404 until re-approved!
    let mut edited = f.clone();
    edited.note = "edited without approval".into();
    let edited_yaml = render_yaml(&edited).unwrap();
    write_atomic(env.service.events_dir(), "pipe", &edited_yaml).unwrap();
    env.service.reload_all().await.unwrap();
    let list = env.service.list_endpoints().await.unwrap();
    assert_eq!(list[0].approval, ApprovalStatus::Changed);
    let (s, _) = read_json(
        env.handler
            .handle_request(
                make_req("d-after-edit", body),
                "/PiPeLiNe12345678",
                visitor_v4(10, 0, 0, 1),
            )
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn handler_503_when_secret_missing_or_vault_sealed() {
    let env = TestEnv::new(RateLimitConfig::default()).await;
    let f = base_file("MiSsInGsEc123456", Scheme::Github, "events.missing");
    env.add_endpoint("missing", f, true).await;

    // Secret does not exist in vault -> 503
    let req = Request::builder()
        .method(Method::POST)
        .body(Full::new(Bytes::from_static(b"{}")))
        .unwrap();
    let (s, _) = read_json(
        env.handler
            .handle_request(req, "/MiSsInGsEc123456", visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);

    // Store secret, then seal vault -> still 503
    env.vault
        .set("events.missing", "now-present", None, "test")
        .await
        .unwrap();
    env.vault.seal("locked by owner".into());
    let req2 = Request::builder()
        .method(Method::POST)
        .body(Full::new(Bytes::from_static(b"{}")))
        .unwrap();
    let (s2, _) = read_json(
        env.handler
            .handle_request(req2, "/MiSsInGsEc123456", visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(s2, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn handler_429_rate_limit_bucket() {
    let env = TestEnv::new(RateLimitConfig {
        per_minute: NonZeroU32::new(60).unwrap(),
        burst: NonZeroU32::new(2).unwrap(),
    })
    .await;
    let f = base_file("RaTeLiMiT1234567", Scheme::Github, "events.rl");
    env.add_endpoint("rl", f, true).await;
    env.vault
        .set("events.rl", "rl-sec", None, "test")
        .await
        .unwrap();

    // Even invalid signatures consume bucket tokens (429 triggers BEFORE verification).
    for i in 0..2 {
        let req = Request::builder()
            .method(Method::POST)
            .header("x-hub-signature-256", "sha256=0000")
            .body(Full::new(Bytes::from_static(b"{}")))
            .unwrap();
        let (s, _) = read_json(
            env.handler
                .handle_request(req, "/RaTeLiMiT1234567", visitor_v4(1, 2, 3, 4))
                .await,
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "request {i}");
    }
    let req3 = Request::builder()
        .method(Method::POST)
        .header("x-hub-signature-256", "sha256=0000")
        .body(Full::new(Bytes::from_static(b"{}")))
        .unwrap();
    let resp3 = env
        .handler
        .handle_request(req3, "/RaTeLiMiT1234567", visitor_v4(1, 2, 3, 4))
        .await;
    assert!(resp3.headers().get("retry-after").is_some());
    let (s3, _) = read_json(resp3).await;
    assert_eq!(s3, StatusCode::TOO_MANY_REQUESTS);
}

// ============================================================================
// 6. Grant MAC tamper rejected
// ============================================================================

#[tokio::test]
async fn grant_mac_tamper_rejected() {
    let env = TestEnv::new(RateLimitConfig::default()).await;
    let f = base_file("TaMpErGrAnT12345", Scheme::Github, "events.tamper");
    env.add_endpoint("tamper", f, true).await;
    env.vault
        .set("events.tamper", "sec", None, "test")
        .await
        .unwrap();

    let grant = env
        .service
        .store()
        .get_grant("tamper")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grant.mac.len(), 64);

    // Tamper directly with `approved_via` in SQLite without updating MAC.
    sqlx::query("UPDATE grants SET approved_via = 'attacker' WHERE name = 'tamper'")
        .execute(env.service.store().pool())
        .await
        .unwrap();
    env.service.reload_all().await.unwrap();

    let list = env.service.list_endpoints().await.unwrap();
    assert_eq!(list[0].approval, ApprovalStatus::Changed);

    // Handler rejects with 404.
    let body = b"{}";
    let sig = format!("sha256={}", hex::encode(hmac_sha256_bytes(b"sec", body)));
    let req = Request::builder()
        .method(Method::POST)
        .header("x-hub-signature-256", sig)
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();
    let (s, _) = read_json(
        env.handler
            .handle_request(req, "/TaMpErGrAnT12345", visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Pure grant helper check: flipping any byte of mac or sha256 fails verify_grant.
    let key = [0x11u8; 32];
    let g = grants::sign_grant(
        &key,
        "ep",
        "aa".repeat(32).as_str(),
        "2026-12-01T00:00:00Z",
        "desktop",
    )
    .unwrap();
    assert!(grants::verify_grant(&key, &g, "ep", &"aa".repeat(32)));
    assert!(!grants::verify_grant(&key, &g, "other", &"aa".repeat(32)));
    assert!(!grants::verify_grant(
        &[0x22u8; 32],
        &g,
        "ep",
        &"aa".repeat(32)
    ));
    let mut bad_mac = g.clone();
    bad_mac
        .mac
        .replace_range(0..2, if g.mac.starts_with("00") { "ff" } else { "00" });
    assert!(!grants::verify_grant(
        &key,
        &bad_mac,
        "ep",
        &"aa".repeat(32)
    ));
}

// ============================================================================
// 7. Store retention (7 days / 1000 rows per endpoint)
// ============================================================================

#[tokio::test]
async fn store_retention_age_and_row_cap() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("webhooks.sqlite"))
        .await
        .unwrap();
    let now_ms: u64 = 1_800_000_000_000;

    // 1. Insert 1005 recent rows -> pruned to 1000 newest rows.
    for i in 0..1005u64 {
        let ts = now_ms + i;
        let id = format!("ev_{i:026}");
        let deliv = format!("d-{i}");
        sqlx::query(
            "INSERT INTO events (id, endpoint, delivery_id, type, received_ms, visitor_ip, bytes, body, matched, status)
             VALUES (?1, 'ep1', ?2, 'push', ?3, '1.2.3.4', 2, X'7B7D', '[]', 'accepted')",
        )
        .bind(&id)
        .bind(&deliv)
        .bind(i64::try_from(ts).unwrap())
        .execute(store.pool())
        .await
        .unwrap();
    }
    let deleted = store.prune_endpoint("ep1", now_ms + 1005).await.unwrap();
    assert_eq!(deleted, 5);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE endpoint = 'ep1'")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(count, RETENTION_MAX_ROWS);

    // 2. Insert an event older than 7 days -> pruned by age.
    let old_ts = now_ms.saturating_sub(RETENTION_MAX_AGE_MS + 1000);
    store
        .record_or_dedupe(&NewEvent {
            id: "ev_00000000000000000000000001",
            endpoint: "ep2",
            delivery_id: "old",
            event_type: "push",
            received_ms: old_ts,
            visitor_ip: "1.2.3.4",
            body: b"{}",
        })
        .await
        .unwrap();
    store
        .record_or_dedupe(&NewEvent {
            id: "ev_00000000000000000000000002",
            endpoint: "ep2",
            delivery_id: "fresh",
            event_type: "push",
            received_ms: now_ms,
            visitor_ip: "1.2.3.4",
            body: b"{}",
        })
        .await
        .unwrap();
    let remaining = store.list_events(Some("ep2"), 10).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].delivery_id, "fresh");
}

// ============================================================================
// 8. Endpoint create, secret generation, approval card, set_enabled, dry_run, replay, HumanPress
// ============================================================================

#[tokio::test]
async fn create_approve_reveal_dry_run_replay_and_set_enabled() {
    let env = TestEnv::new(RateLimitConfig::default()).await;
    // Start with receiver state "none" so approve exercises receiver_ensure.
    env.host.receiver.lock().state = "none".into();

    // Create GitHub endpoint -> 32-byte hex secret generated, attention card filed.
    let created = env
        .service
        .create_endpoint(CreateEndpointRequest {
            name: "gh-main".into(),
            scheme: Scheme::Github,
            note: Some("Main repo".into()),
            secret: None,
            hmac: None,
            type_from: None,
            id_from: None,
            allow_ips: None,
            max_body: None,
        })
        .await
        .unwrap();
    assert_eq!(created.status, "pending approval");
    assert!(created.secret_created);
    assert_eq!(created.secret, "events.gh-main");
    let gh_val = env.vault.get("events.gh-main", 0).unwrap();
    assert_eq!(gh_val.len(), 64); // 32 random bytes hex
    assert!(hex::decode(&*gh_val).is_ok());

    // Create Standard endpoint -> "whsec_" + base64(32 bytes).
    let created_std = env
        .service
        .create_endpoint(CreateEndpointRequest {
            name: "std-hook".into(),
            scheme: Scheme::Standard,
            note: None,
            secret: None,
            hmac: None,
            type_from: None,
            id_from: None,
            allow_ips: None,
            max_body: None,
        })
        .await
        .unwrap();
    assert!(created_std.secret_created);
    let std_val = env.vault.get("events.std-hook", 0).unwrap();
    let b64 = std_val.strip_prefix("whsec_").expect("whsec_ prefix");
    assert_eq!(B64.decode(b64).unwrap().len(), 32);

    // Attention card titled "Approve webhook endpoint gh-main" is filed.
    let cards = env.service.inbox().lock().unwrap().cards();
    let card = cards.iter().find(|c| c.name == "gh-main").unwrap();
    assert_eq!(
        crate::attention::card_item(card).title,
        "Approve webhook endpoint gh-main"
    );

    // set_enabled on unapproved endpoint does NOT approve it.
    let toggled_unapproved = env.service.set_enabled("gh-main", false).await.unwrap();
    assert_eq!(toggled_unapproved.approval, ApprovalStatus::Pending);
    assert!(!toggled_unapproved.enabled);
    env.service.set_enabled("gh-main", true).await.unwrap();

    // Approve with HumanPress -> withdraws card + calls receiver_ensure.
    let approved = env
        .service
        .approve_endpoint("gh-main", None, &HumanPress::for_test())
        .await
        .unwrap();
    assert_eq!(approved.approval, ApprovalStatus::Approved);
    assert_eq!(env.host.ensure_calls.lock().len(), 1);
    assert!(
        env.service
            .inbox()
            .lock()
            .unwrap()
            .cards()
            .iter()
            .all(|c| c.name != "gh-main")
    );

    // set_enabled on approved endpoint keeps approval intact.
    let disabled = env.service.set_enabled("gh-main", false).await.unwrap();
    assert_eq!(disabled.approval, ApprovalStatus::Approved);
    assert!(!disabled.enabled);
    let reenabled = env.service.set_enabled("gh-main", true).await.unwrap();
    assert_eq!(reenabled.approval, ApprovalStatus::Approved);
    assert!(reenabled.enabled);

    // Reveal secret with HumanPress.
    let revealed = env
        .service
        .reveal_secret("gh-main", &HumanPress::for_test())
        .await
        .unwrap();
    assert_eq!(revealed.value, *gh_val);

    // Persist an event and test dry_run + replay.
    let body = br#"{"action":"opened"}"#;
    let sig = format!(
        "sha256={}",
        hex::encode(hmac_sha256_bytes(gh_val.as_bytes(), body))
    );
    let req = Request::builder()
        .method(Method::POST)
        .header("x-hub-signature-256", sig)
        .header("x-github-event", "pull_request")
        .header("x-github-delivery", "deliv-dry")
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();
    let (status, val) = read_json(
        env.handler
            .handle_request(req, &format!("/{}", created.id), visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let ev_id = val["id"].as_str().unwrap().to_owned();

    let _ = env.service.dry_run(&ev_id, None).await.unwrap();
    let _ = env.service.replay(&ev_id, "ci-watch".into()).await.unwrap();
    let calls = env.host.dispatched.lock();
    assert!(
        calls
            .iter()
            .any(|(ev, dry, only)| ev.event_id == ev_id && *dry && only.is_none())
    );
    assert!(calls.iter().any(|(ev, dry, only)| ev.event_id == ev_id
        && !*dry
        && only.as_deref() == Some("ci-watch")));
}

#[tokio::test]
async fn human_press_rpc_guards() {
    // Direct HumanPress checks
    let mut internal_ext = Extensions::new();
    internal_ext.insert(rpc_core::RpcPeer::internal());
    assert_eq!(
        HumanPress::from_rpc(&internal_ext).unwrap_err(),
        WebhooksError::NotAPress
    );
    assert_eq!(
        HumanPress::from_rpc(&Extensions::new()).unwrap_err(),
        WebhooksError::NotAPress
    );

    let (guest_peer, _g1) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
    let mut guest_ext = Extensions::new();
    guest_ext.insert(guest_peer);
    assert_eq!(
        HumanPress::from_rpc(&guest_ext).unwrap_err(),
        WebhooksError::NotAPress
    );

    let (closed_peer, guard) = rpc_core::RpcPeer::open();
    drop(guard);
    let mut closed_ext = Extensions::new();
    closed_ext.insert(closed_peer);
    assert_eq!(
        HumanPress::from_rpc(&closed_ext).unwrap_err(),
        WebhooksError::NotAPress
    );

    let (ok_peer, _g2) = rpc_core::RpcPeer::open();
    let mut ok_ext = Extensions::new();
    ok_ext.insert(ok_peer);
    ok_ext.insert(rpc_core::Client("ios"));
    let press = HumanPress::from_rpc(&ok_ext).unwrap();
    assert_eq!(press.client(), "ios");

    // RPC Server refuses internal peer with -32002 on all three HumanPress-gated methods.
    let server = rpc_core::Server::new(runtime::Runtime::new(
        Default::default(),
        std::env::temp_dir(),
    ));
    let e1 = server
        .events_endpoint_approve(&internal_ext, "gh".into(), None)
        .await
        .unwrap_err();
    assert_eq!(e1.code(), -32002);
    let e2 = server
        .events_secret_reveal(&internal_ext, "gh".into())
        .await
        .unwrap_err();
    assert_eq!(e2.code(), -32002);
    let e3 = server
        .events_receiver_enable(&internal_ext, None)
        .await
        .unwrap_err();
    assert_eq!(e3.code(), -32002);
}

#[test]
fn watch_endpoint_of_filters_non_yaml_and_hidden() {
    let root = std::path::Path::new("/d/events");
    assert_eq!(
        watch::endpoint_of(root, std::path::Path::new("/d/events/github.yaml")).as_deref(),
        Some("github")
    );
    assert_eq!(
        watch::endpoint_of(root, std::path::Path::new("/d/events/.github.1.tmp")),
        None
    );
    assert_eq!(
        watch::endpoint_of(root, std::path::Path::new("/d/events/.hidden.yaml")),
        None
    );
    assert_eq!(
        watch::endpoint_of(root, std::path::Path::new("/d/events/readme.md")),
        None
    );
    assert_eq!(
        watch::endpoint_of(root, std::path::Path::new("/d/events/sub/a.yaml")),
        None
    );
    assert_eq!(
        watch::endpoint_of(root, std::path::Path::new("/other/github.yaml")),
        None
    );
}

#[tokio::test]
async fn agent_tools_and_rpc_descriptors() {
    use tools::{Risk, Tool as _, ToolCx};

    let env = TestEnv::new(RateLimitConfig::default()).await;
    let cx = ToolCx {
        session: runtime::SessionId::new(),
        call_id: String::new(),
        quiet: false,
        resources: Arc::new(tools::SessionResources {
            root: env._dir.path().to_path_buf(),
            retention: tools::Retention::Durable,
            generation: 1,
        }),
        cancel: tools::CancellationToken::new(),
        promote_after: None,
    };

    // 1. event_endpoint_create (Mutating)
    assert_eq!(crate::tools::EventEndpointCreateTool::RISK, Risk::Mutating);
    let create_tool = crate::tools::EventEndpointCreateTool {
        service: env.service.clone(),
    };
    let created_out = create_tool
        .call(
            crate::tools::EventEndpointCreateArgs {
                name: "tool-ep".into(),
                scheme: Scheme::Github,
                note: Some("from tool".into()),
                secret: None,
                hmac: None,
                type_from: None,
                id_from: None,
                allow_ips: None,
                max_body: None,
            },
            cx.clone(),
        )
        .await
        .unwrap();
    assert!(!created_out.is_error, "{}", created_out.content);
    assert!(created_out.content.contains("pending approval"));
    let ep_id = created_out.structured.as_ref().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. event_endpoint_list (ReadOnly)
    assert_eq!(crate::tools::EventEndpointListTool::RISK, Risk::ReadOnly);
    let list_tool = crate::tools::EventEndpointListTool {
        service: env.service.clone(),
    };
    let list_out = list_tool
        .call(crate::tools::EventEndpointListArgs {}, cx.clone())
        .await
        .unwrap();
    assert!(!list_out.is_error);
    assert!(list_out.content.contains("tool-ep"));

    // Approve + send one valid event so event_log, event_dry_run, event_replay all work.
    env.service
        .approve_endpoint("tool-ep", None, &HumanPress::for_test())
        .await
        .unwrap();
    let secret = env.vault.get("events.tool-ep", 0).unwrap();
    let body = br#"{"action":"opened"}"#;
    let sig = format!(
        "sha256={}",
        hex::encode(hmac_sha256_bytes(secret.as_bytes(), body))
    );
    let req = Request::builder()
        .method(Method::POST)
        .header("x-hub-signature-256", sig)
        .header("x-github-event", "pull_request")
        .header("x-github-delivery", "tool-deliv-1")
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();
    let (s, val) = read_json(
        env.handler
            .handle_request(req, &format!("/{ep_id}"), visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let ev_id = val["id"].as_str().unwrap().to_owned();

    // 3. event_log (ReadOnly)
    assert_eq!(crate::tools::EventLogTool::RISK, Risk::ReadOnly);
    let log_tool = crate::tools::EventLogTool {
        service: env.service.clone(),
    };
    let log_out = log_tool
        .call(
            crate::tools::EventLogArgs {
                endpoint: Some("tool-ep".into()),
                limit: Some(10),
            },
            cx.clone(),
        )
        .await
        .unwrap();
    assert!(!log_out.is_error);
    assert!(log_out.content.contains(&ev_id));

    // 4. event_dry_run (ReadOnly)
    assert_eq!(crate::tools::EventDryRunTool::RISK, Risk::ReadOnly);
    let dry_tool = crate::tools::EventDryRunTool {
        service: env.service.clone(),
    };
    let dry_out = dry_tool
        .call(
            crate::tools::EventDryRunArgs {
                event_id: ev_id.clone(),
                routine: None,
            },
            cx.clone(),
        )
        .await
        .unwrap();
    assert!(!dry_out.is_error);
    assert!(dry_out.content.contains("ci-watch"));

    // 5. event_replay (Mutating)
    assert_eq!(crate::tools::EventReplayTool::RISK, Risk::Mutating);
    let replay_tool = crate::tools::EventReplayTool {
        service: env.service.clone(),
    };
    let replay_out = replay_tool
        .call(
            crate::tools::EventReplayArgs {
                event_id: ev_id,
                routine: "ci-watch".into(),
            },
            cx,
        )
        .await
        .unwrap();
    assert!(!replay_out.is_error);
    assert!(replay_out.content.contains("ci-watch"));

    // RPC module builds cleanly and exposes all 10 owner methods.
    let server = rpc_core::Server::new(runtime::Runtime::new(
        Default::default(),
        std::env::temp_dir(),
    ));
    let module = crate::rpc::rpc_module(server);
    let names: Vec<&str> = module.descriptors.methods.iter().map(|m| m.name).collect();
    for expected in [
        "events_list",
        "events_log",
        "events_dry_run",
        "events_replay",
        "events_endpoint_approve",
        "events_endpoint_set_enabled",
        "events_secret_reveal",
        "events_receiver_status",
        "events_receiver_enable",
        "events_receiver_disable",
    ] {
        assert!(
            names.contains(&expected),
            "missing RPC method {expected} in {names:?}"
        );
    }
}

#[test]
fn within_grace_zero_never_accepts() {
    assert!(!crate::verify::within_grace(
        Some(1000),
        1000,
        Duration::ZERO
    ));
    assert!(crate::verify::within_grace(
        Some(1000),
        1000,
        Duration::from_secs(1)
    ));
    assert!(crate::verify::within_grace(
        Some(1000),
        2000,
        Duration::from_secs(1)
    ));
    assert!(!crate::verify::within_grace(
        Some(1000),
        2001,
        Duration::from_secs(1)
    ));
    assert!(!crate::verify::within_grace(
        None,
        1000,
        Duration::from_secs(60)
    ));
}

// ============================================================================
// 9. End-to-end through share::proxy::Proxy + ReceiverHandler adapter + EngineHost mapping
// ============================================================================

#[tokio::test]
async fn e2e_github_signed_post_through_share_proxy_reaches_host() {
    let env = TestEnv::new(RateLimitConfig::default()).await;
    let f = base_file("E2eGhHook1234567", Scheme::Github, "events.github-e2e");
    env.add_endpoint("github-e2e", f, true).await;
    env.vault
        .set("events.github-e2e", "e2e-gh-secret", Some("e2e"), "test")
        .await
        .unwrap();

    // Install the real WebhookHandler as share's process-wide ReceiverHandler adapter.
    assert!(
        share::receiver::install_handler(Arc::new(env.handler.clone())),
        "e2e test should be the sole caller of share::receiver::install_handler"
    );

    let table = Arc::new(share::routes::Table::default());
    table.insert(share::routes::Mount {
        share: "rx-e2e".into(),
        host: "events.sky.tun.zip".into(),
        prefix: String::new(),
        source: share::model::Source::Receiver,
        access: share::model::Access::Public,
        interstitial: false,
        domain: "tun.zip".into(),
        dir: None,
    });
    let cookie_key = share::gate::load_key(&env._dir.path().join("cookie.key")).unwrap();
    let proxy = share::proxy::Proxy {
        table,
        ports: share::sources::PortGuard {
            own: Arc::new(share::sources::NoOwnPorts),
            process: Arc::new(share::sources::NoProcessCheck),
        },
        gate: Arc::new(share::gate::Gate::new(cookie_key)),
    };

    let body = br#"{"action":"opened","pull_request":{"number":99,"title":"Wire 231"}}"#;
    let sig = format!(
        "sha256={}",
        hex::encode(hmac_sha256_bytes(b"e2e-gh-secret", body))
    );
    let req = Request::builder()
        .method(Method::POST)
        .uri("/E2eGhHook1234567")
        .header("host", "events.sky.tun.zip")
        .header("x-hub-signature-256", sig.clone())
        .header("x-github-event", "pull_request")
        .header("x-github-delivery", "deliv-e2e-42")
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();

    let visitor = visitor_v4(192, 30, 252, 10);
    let resp = proxy.handle(req, visitor, "events.sky.tun.zip").await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let resp_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let resp_json: serde_json::Value = serde_json::from_slice(&resp_bytes).unwrap();
    let ev_id = resp_json["id"].as_str().unwrap().to_owned();
    assert!(ev_id.starts_with("ev_"));

    // Wait for the spawned async dispatch task to reach the recording Host.
    let mut received = None;
    for _ in 0..50 {
        if let Some(first) = env.host.dispatched.lock().first().cloned() {
            received = Some(first);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (inbound, dry_run, only) = received.expect("Host::dispatch should have been called");
    assert!(!dry_run);
    assert!(only.is_none());
    assert_eq!(inbound.endpoint, "github-e2e");
    assert_eq!(inbound.event_type, "pull_request");
    assert_eq!(inbound.delivery_id, "deliv-e2e-42");
    assert_eq!(inbound.event_id, ev_id);
    assert_eq!(inbound.body["pull_request"]["number"], 99);

    // Unsigned POST through the same Proxy is rejected with 401.
    let bad_req = Request::builder()
        .method(Method::POST)
        .uri("/E2eGhHook1234567")
        .header("host", "events.sky.tun.zip")
        .header("x-github-event", "pull_request")
        .header("x-github-delivery", "deliv-e2e-bad")
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();
    let bad_resp = proxy.handle(bad_req, visitor, "events.sky.tun.zip").await;
    assert_eq!(bad_resp.status(), StatusCode::UNAUTHORIZED);

    // Legacy /e/<id> path and root / return 404.
    for bad_path in ["/e/E2eGhHook1234567", "/", "/E2eGhHook1234567/extra"] {
        let req = Request::builder()
            .method(Method::POST)
            .uri(bad_path)
            .header("host", "events.sky.tun.zip")
            .header("x-hub-signature-256", sig.clone())
            .header("x-github-event", "pull_request")
            .header("x-github-delivery", "deliv-e2e-404")
            .body(Full::new(Bytes::from_static(body)))
            .unwrap();
        let resp = proxy.handle(req, visitor, "events.sky.tun.zip").await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "path {bad_path}");
    }
}

#[tokio::test]
async fn engine_host_type_mappings_and_missing_schedule_actor() {
    let sid = runtime::SessionId::new();
    let sched_ev = crate::wire::inbound_to_schedule(Inbound {
        endpoint: "gh".into(),
        event_type: "pull_request".into(),
        event_id: "ev_01".into(),
        delivery_id: "del-1".into(),
        received_ms: 12345,
        body: serde_json::json!({"ok": true}),
    });
    assert_eq!(sched_ev.endpoint, "gh");
    assert_eq!(sched_ev.event_type, "pull_request");
    assert_eq!(sched_ev.delivery_id, "del-1");

    let m_sess = crate::wire::match_from_schedule(schedule::EventMatch {
        routine: "r1".into(),
        outcome: "fired".into(),
        reason: None,
        target: Some(schedule::TriggerTarget::Session(sid)),
    });
    assert_eq!(m_sess.target, Some(crate::wire::MatchTarget::Session(sid)));

    let m_task = crate::wire::match_from_schedule(schedule::EventMatch {
        routine: "r2".into(),
        outcome: "fired".into(),
        reason: None,
        target: Some(schedule::TriggerTarget::Task("task-7".into())),
    });
    assert_eq!(
        m_task.target,
        Some(crate::wire::MatchTarget::Task("task-7".into()))
    );

    let st = crate::wire::receiver_status_from_share(share::receiver::ReceiverInfo {
        host: "events.sky.tun.zip".into(),
        url_base: "https://events.sky.tun.zip".into(),
        engine: "eng-1".into(),
        state: "live".into(),
        share_id: Some("sh-9".into()),
    });
    assert_eq!(st.host, "events.sky.tun.zip");
    assert_eq!(st.url_base, "https://events.sky.tun.zip");
    assert_eq!(st.state, "live");
    assert_eq!(st.share_id.as_deref(), Some("sh-9"));

    let rt = runtime::Runtime::new(Default::default(), std::env::temp_dir());
    let engine_host = crate::wire::EngineHost::new(rt);
    let err = engine_host
        .dispatch(
            Inbound {
                endpoint: "gh".into(),
                event_type: "push".into(),
                event_id: "ev_02".into(),
                delivery_id: "del-2".into(),
                received_ms: 1,
                body: serde_json::Value::Null,
            },
            true,
            None,
        )
        .await
        .unwrap_err();
    assert!(err.contains("schedule"), "unexpected error: {err}");
}

// ============================================================================
// 10. Security review regression tests (B1, B2, M4, Minors 6, 7, 9, 10)
// ============================================================================

#[tokio::test]
async fn b1_unattached_vault_with_stored_grant_returns_503_no_card_then_normal_on_attach() {
    let env = TestEnv::new(RateLimitConfig::default()).await;
    let f_approved = base_file("SeAlEdGrAnT12345", Scheme::Github, "events.sealed-ok");
    env.add_endpoint("sealed-ok", f_approved, true).await;
    env.vault
        .set("events.sealed-ok", "sealed-secret", None, "test")
        .await
        .unwrap();

    // Also add a never-approved endpoint (no grant row in SQLite) to verify it stays 404 + card.
    let f_pending = base_file("PeNdInGeP1234567", Scheme::Github, "events.pending-ep");
    env.add_endpoint("pending-ep", f_pending, false).await;

    // Simulate engine restart with vault still sealed/unattached.
    let service2 = Arc::new(WebhookService::new(
        env.service.events_dir().to_path_buf(),
        env.service.store().clone(),
        env.host.clone(),
    ));
    service2.reload_all().await.unwrap();
    let handler2 = WebhookHandler::new(service2.clone());

    // Endpoint with stored grant must NOT produce a bogus "changed" (or any) approval card.
    let cards = service2.inbox().lock().unwrap().cards();
    assert!(
        cards.iter().all(|c| c.name != "sealed-ok"),
        "stored-grant endpoint must not file a card while vault is unattached: {cards:?}"
    );
    assert!(
        cards.iter().any(|c| c.name == "pending-ep" && !c.changed),
        "never-approved endpoint should still file a pending card: {cards:?}"
    );

    let body = br#"{"action":"opened"}"#;
    let sig = format!(
        "sha256={}",
        hex::encode(hmac_sha256_bytes(b"sealed-secret", body))
    );
    let make_req = |deliv: &str| {
        Request::builder()
            .method(Method::POST)
            .header("x-hub-signature-256", &sig)
            .header("x-github-event", "pull_request")
            .header("x-github-delivery", deliv)
            .body(Full::new(Bytes::from_static(body)))
            .unwrap()
    };

    // Stored grant + unattached vault -> 503 (never 404).
    let (s_unattached, _) = read_json(
        handler2
            .handle_request(
                make_req("d-before-attach"),
                "/SeAlEdGrAnT12345",
                visitor_v4(1, 2, 3, 4),
            )
            .await,
    )
    .await;
    assert_eq!(s_unattached, StatusCode::SERVICE_UNAVAILABLE);

    // Unapproved endpoint without grant -> 404.
    let (s_pending, _) = read_json(
        handler2
            .handle_request(
                make_req("d-pending"),
                "/PeNdInGeP1234567",
                visitor_v4(1, 2, 3, 4),
            )
            .await,
    )
    .await;
    assert_eq!(s_pending, StatusCode::NOT_FOUND);

    // Once vault attaches (unsealed), reload_all verifies the grant and traffic flows normally.
    service2.attach_vault(env.vault.clone()).await.unwrap();
    let list = service2.list_endpoints().await.unwrap();
    let ok_view = list.iter().find(|e| e.name == "sealed-ok").unwrap();
    assert_eq!(ok_view.approval, ApprovalStatus::Approved);
    assert!(
        service2
            .inbox()
            .lock()
            .unwrap()
            .cards()
            .iter()
            .all(|c| c.name != "sealed-ok")
    );

    let (s_after, _) = read_json(
        handler2
            .handle_request(
                make_req("d-after-attach"),
                "/SeAlEdGrAnT12345",
                visitor_v4(1, 2, 3, 4),
            )
            .await,
    )
    .await;
    assert_eq!(s_after, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn b2_set_enabled_toctou_modified_file_must_not_receive_grant() {
    let env = TestEnv::new(RateLimitConfig::default()).await;
    let mut f = base_file("ToCtOuEp12345678", Scheme::Github, "events.toctou");
    f.allow_ips = vec!["10.0.0.0/8".into()];
    f.note = "original".into();
    env.add_endpoint("toctou", f.clone(), true).await;

    let path = env.service.events_dir().join("toctou.yaml");
    let stale_prev_bytes = std::fs::read(&path).unwrap();
    let orig_grant = env
        .service
        .store()
        .get_grant("toctou")
        .await
        .unwrap()
        .unwrap();

    // Simulate an external edit modifying the file between verification and write.
    let mut tampered = f.clone();
    tampered.allow_ips = vec![];
    tampered.note = "tampered by attacker".into();
    let tampered_yaml = render_yaml(&tampered).unwrap();
    write_atomic(env.service.events_dir(), "toctou", &tampered_yaml).unwrap();

    let err = env
        .service
        .set_enabled_from_bytes("toctou", false, &stale_prev_bytes)
        .await
        .unwrap_err();
    assert!(
        matches!(err, WebhooksError::Stale(_)),
        "expected Stale error on TOCTOU edit, got {err:?}"
    );

    // The tampered file must NOT have received a grant.
    let grant_after = env
        .service
        .store()
        .get_grant("toctou")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grant_after, orig_grant);

    env.service.reload_all().await.unwrap();
    let list = env.service.list_endpoints().await.unwrap();
    let view = list.iter().find(|e| e.name == "toctou").unwrap();
    assert_eq!(view.approval, ApprovalStatus::Changed);
}

#[tokio::test]
async fn m4_429_rate_limit_happens_without_reading_body() {
    use std::pin::Pin;
    use std::sync::atomic::AtomicBool;
    use std::task::{Context, Poll};

    struct PollTrackingBody {
        polled: Arc<AtomicBool>,
    }

    impl http_body::Body for PollTrackingBody {
        type Data = Bytes;
        type Error = std::io::Error;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
            self.polled.store(true, Ordering::SeqCst);
            Poll::Ready(None)
        }
    }

    let env = TestEnv::new(RateLimitConfig {
        per_minute: NonZeroU32::new(60).unwrap(),
        burst: NonZeroU32::new(1).unwrap(),
    })
    .await;
    let f = base_file("NoBoDy4291234567", Scheme::Github, "events.nobody429");
    env.add_endpoint("nobody429", f, true).await;
    env.vault
        .set("events.nobody429", "sec", None, "test")
        .await
        .unwrap();

    // First request consumes the single burst token.
    let req1 = Request::builder()
        .method(Method::POST)
        .header("x-hub-signature-256", "sha256=0000")
        .body(Full::new(Bytes::from_static(b"{}")))
        .unwrap();
    let (s1, _) = read_json(
        env.handler
            .handle_request(req1, "/NoBoDy4291234567", visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(s1, StatusCode::UNAUTHORIZED);

    // Second request must return 429 WITHOUT ever polling the request body.
    let polled = Arc::new(AtomicBool::new(false));
    let req2 = Request::builder()
        .method(Method::POST)
        .body(PollTrackingBody {
            polled: polled.clone(),
        })
        .unwrap();
    let (s2, _) = read_json(
        env.handler
            .handle_request(req2, "/NoBoDy4291234567", visitor_v4(1, 2, 3, 4))
            .await,
    )
    .await;
    assert_eq!(s2, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        !polled.load(Ordering::SeqCst),
        "429 rate-limited response must not read or poll the request body"
    );
}

#[tokio::test]
async fn m4_401_flood_performs_zero_db_writes() {
    use sqlx::Connection as _;

    let env = TestEnv::new(RateLimitConfig {
        per_minute: NonZeroU32::new(6000).unwrap(),
        burst: NonZeroU32::new(1000).unwrap(),
    })
    .await;
    let f = base_file("FlOoD40112345678", Scheme::Github, "events.flood401");
    env.add_endpoint("flood401", f, true).await;
    // Populate v1 and v2 so the previous-secret rotation lookup path is also exercised.
    env.vault
        .set("events.flood401", "sec-v1", None, "test")
        .await
        .unwrap();
    env.vault
        .set("events.flood401", "sec-v2", None, "test")
        .await
        .unwrap();

    // Open an independent SQLite connection to observe `PRAGMA data_version`, which increments
    // whenever any other connection commits a write transaction.
    let db_path = env._dir.path().join("webhooks.sqlite");
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&db_path)
        .read_only(true);
    let mut observer = sqlx::sqlite::SqliteConnection::connect_with(&opts)
        .await
        .unwrap();
    let v_before: i64 = sqlx::query_scalar("PRAGMA data_version")
        .fetch_one(&mut observer)
        .await
        .unwrap();

    // Flood 25 unauthorized requests.
    for _ in 0..25 {
        let req = Request::builder()
            .method(Method::POST)
            .header("x-hub-signature-256", "sha256=deadbeef")
            .body(Full::new(Bytes::from_static(b"{\"not\":\"valid\"}")))
            .unwrap();
        let (s, _) = read_json(
            env.handler
                .handle_request(req, "/FlOoD40112345678", visitor_v4(1, 2, 3, 4))
                .await,
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    let v_after: i64 = sqlx::query_scalar("PRAGMA data_version")
        .fetch_one(&mut observer)
        .await
        .unwrap();
    assert_eq!(
        v_before, v_after,
        "401 flood must perform zero SQLite write transactions"
    );

    let counter_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM counters")
        .fetch_one(env.service.store().pool())
        .await
        .unwrap();
    let meta_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM endpoint_meta")
        .fetch_one(env.service.store().pool())
        .await
        .unwrap();
    assert_eq!(counter_rows, 0, "no counters DB rows written on 401 flood");
    assert_eq!(
        meta_rows, 0,
        "no endpoint_meta DB rows written on 401 flood"
    );

    // In-memory rejection counters are still visible through list_endpoints().
    let list = env.service.list_endpoints().await.unwrap();
    let view = list.iter().find(|e| e.name == "flood401").unwrap();
    assert_eq!(
        view.counters.rejected.get("unauthorized").copied(),
        Some(25)
    );
}

#[test]
fn m4_and_minor10_stripe_and_standard_v1_capped_at_16_and_abs_diff_safe() {
    let now_secs: i64 = 1_700_000_000;
    let now_ms = (now_secs as u64) * 1000;

    // --- Stripe: 100 v1 entries with valid sig at position 100 must fail; position 16 must pass ---
    let stripe_secret = "whsec_stripe_cap";
    let stripe_body = br#"{"id":"evt_cap","type":"invoice.paid"}"#;
    let stripe_payload = [format!("{now_secs}.").as_bytes(), stripe_body].concat();
    let valid_stripe_v1 = hex::encode(hmac_sha256_bytes(stripe_secret.as_bytes(), &stripe_payload));
    let ep_stripe = parse_bytes(
        "stripe-cap",
        render_yaml(&base_file("StRiPeCaP1234567", Scheme::Stripe, "events.sc"))
            .unwrap()
            .as_bytes(),
    )
    .unwrap();

    let mut parts_100 = vec![format!("t={now_secs}")];
    for _ in 0..99 {
        parts_100
            .push("v1=0000000000000000000000000000000000000000000000000000000000000000".into());
    }
    parts_100.push(format!("v1={valid_stripe_v1}"));
    let mut h_stripe_100 = http::HeaderMap::new();
    h_stripe_100.insert("stripe-signature", parts_100.join(",").parse().unwrap());
    assert_eq!(
        verify_with_secrets(
            &ep_stripe,
            &h_stripe_100,
            stripe_body,
            stripe_secret,
            None,
            now_ms
        ),
        Err(VerifyError::InvalidSignature),
        "100th v1 entry must be ignored due to 16-entry cap"
    );

    let mut parts_16 = vec![format!("t={now_secs}")];
    for _ in 0..15 {
        parts_16.push("v1=0000000000000000000000000000000000000000000000000000000000000000".into());
    }
    parts_16.push(format!("v1={valid_stripe_v1}"));
    let mut h_stripe_16 = http::HeaderMap::new();
    h_stripe_16.insert("stripe-signature", parts_16.join(",").parse().unwrap());
    assert!(
        verify_with_secrets(
            &ep_stripe,
            &h_stripe_16,
            stripe_body,
            stripe_secret,
            None,
            now_ms
        )
        .is_ok(),
        "16th v1 entry must still be accepted"
    );

    // Extreme i64::MIN timestamp must not overflow/panic (abs_diff).
    let mut h_extreme = http::HeaderMap::new();
    h_extreme.insert(
        "stripe-signature",
        format!("t={},v1={valid_stripe_v1}", i64::MIN)
            .parse()
            .unwrap(),
    );
    assert_eq!(
        verify_with_secrets(
            &ep_stripe,
            &h_extreme,
            stripe_body,
            stripe_secret,
            None,
            now_ms
        ),
        Err(VerifyError::StaleTimestamp)
    );

    // --- Standard Webhooks: 100 v1 entries with valid sig at 100 must fail; 16 must pass ---
    let key_bytes = [0x55u8; 32];
    let std_secret = format!("whsec_{}", B64.encode(key_bytes));
    let msg_id = "msg_cap_test";
    let std_body = br#"{"type":"order.paid"}"#;
    let std_payload = [format!("{msg_id}.{now_secs}.").as_bytes(), std_body].concat();
    let valid_std_v1 = B64.encode(hmac_sha256_bytes(&key_bytes, &std_payload));
    let ep_std = parse_bytes(
        "std-cap",
        render_yaml(&base_file(
            "StAnDaRdCaP12345",
            Scheme::Standard,
            "events.stdc",
        ))
        .unwrap()
        .as_bytes(),
    )
    .unwrap();

    let mut std_100: Vec<String> = (0..99).map(|_| "v1,AAAA".to_owned()).collect();
    std_100.push(format!("v1,{valid_std_v1}"));
    let mut h_std_100 = http::HeaderMap::new();
    h_std_100.insert("webhook-id", msg_id.parse().unwrap());
    h_std_100.insert("webhook-timestamp", now_secs.to_string().parse().unwrap());
    h_std_100.insert("webhook-signature", std_100.join(" ").parse().unwrap());
    assert_eq!(
        verify_with_secrets(&ep_std, &h_std_100, std_body, &std_secret, None, now_ms),
        Err(VerifyError::InvalidSignature),
        "100th Standard v1 entry must be ignored due to 16-entry cap"
    );

    let mut std_16: Vec<String> = (0..15).map(|_| "v1,AAAA".to_owned()).collect();
    std_16.push(format!("v1,{valid_std_v1}"));
    let mut h_std_16 = http::HeaderMap::new();
    h_std_16.insert("webhook-id", msg_id.parse().unwrap());
    h_std_16.insert("webhook-timestamp", now_secs.to_string().parse().unwrap());
    h_std_16.insert("webhook-signature", std_16.join(" ").parse().unwrap());
    assert!(
        verify_with_secrets(&ep_std, &h_std_16, std_body, &std_secret, None, now_ms).is_ok(),
        "16th Standard v1 entry must still be accepted"
    );
}

#[tokio::test]
async fn minors_reveal_only_approved_card_details_trimmed_hmac_header_and_limiter_prune() {
    let env = TestEnv::new(RateLimitConfig::default()).await;

    // Minor 7: trimmed hmac.header is stored and used for verification.
    let hmac_yaml = r#"
id: TrImHmAc12345678
scheme: hmac
secret: events.trim-hmac
allow_ips:
  - 10.0.0.0/8
hmac: { header: "  X-Trimmed-Sig  ", algo: sha256, encoding: hex, prefix: "" }
"#;
    let parsed = parse_bytes("trim-hmac", hmac_yaml.as_bytes()).unwrap();
    assert_eq!(parsed.hmac.as_ref().unwrap().header, "X-Trimmed-Sig");
    let body = b"hello";
    let sig = hex::encode(hmac_sha256_bytes(b"trim-sec", body));
    let mut headers = http::HeaderMap::new();
    headers.insert("x-trimmed-sig", sig.parse().unwrap());
    assert!(
        verify_with_secrets(&parsed, &headers, body, "trim-sec", None, 1_700_000_000_000).is_ok()
    );

    // Write file to disk (Pending) -> Minor 6: card detail shows secret name & allow_ips, and
    // reveal_secret refuses unapproved endpoints.
    write_atomic(env.service.events_dir(), "trim-hmac", hmac_yaml).unwrap();
    env.vault
        .set("events.trim-hmac", "trim-sec", None, "test")
        .await
        .unwrap();
    env.service.reload_all().await.unwrap();

    let cards = env.service.inbox().lock().unwrap().cards();
    let card = cards.iter().find(|c| c.name == "trim-hmac").unwrap();
    let item = crate::attention::card_item(card);
    let detail = item.detail.as_deref().unwrap();
    assert!(
        detail.contains("events.trim-hmac"),
        "missing secret name: {detail}"
    );
    assert!(detail.contains("10.0.0.0/8"), "missing allow_ips: {detail}");

    let err_pending = env
        .service
        .reveal_secret("trim-hmac", &HumanPress::for_test())
        .await
        .unwrap_err();
    assert!(
        matches!(err_pending, WebhooksError::Invalid(_)),
        "reveal_secret must fail on Pending endpoint: {err_pending:?}"
    );

    // Approve -> reveal_secret succeeds.
    env.service
        .approve_endpoint("trim-hmac", None, &HumanPress::for_test())
        .await
        .unwrap();
    let rev = env
        .service
        .reveal_secret("trim-hmac", &HumanPress::for_test())
        .await
        .unwrap();
    assert_eq!(rev.value, "trim-sec");

    // Trigger rate limiter entry for trim-hmac, then remove file & reload -> Minor 9: limiter pruned.
    let req = Request::builder()
        .method(Method::POST)
        .header("x-trimmed-sig", &sig)
        .body(Full::new(Bytes::from_static(body)))
        .unwrap();
    let (s, _) = read_json(
        env.handler
            .handle_request(req, "/TrImHmAc12345678", visitor_v4(10, 0, 0, 1))
            .await,
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    assert!(
        env.service
            .limiter_names()
            .contains(&"trim-hmac".to_owned())
    );

    std::fs::remove_file(env.service.events_dir().join("trim-hmac.yaml")).unwrap();
    env.service.reload_all().await.unwrap();
    assert!(
        !env.service
            .limiter_names()
            .contains(&"trim-hmac".to_owned()),
        "reload_all must prune limiters for removed endpoints"
    );
}

#[tokio::test]
async fn receiver_disable_preserves_endpoints_blocks_approve_auto_enable_and_enable_clears_it() {
    let env = TestEnv::new(RateLimitConfig::default()).await;
    let ep1 = base_file("EpDisable0000001", Scheme::Github, "events.ep-one");
    env.add_endpoint("ep-one", ep1, true).await;

    // Disable stops the receiver, returns stopped status, and preserves existing approved endpoints.
    let off = env.service.receiver_disable().await.unwrap();
    assert_eq!(off.state, "stopped");
    assert_eq!(off.host, "events.sky.tun.zip");
    assert_eq!(off.url, "https://events.sky.tun.zip");
    assert_eq!(*env.host.disable_calls.lock(), 1);

    // Idempotent second call.
    let off2 = env.service.receiver_disable().await.unwrap();
    assert_eq!(off2.state, "stopped");
    assert_eq!(*env.host.disable_calls.lock(), 2);

    // Existing endpoint keeps its file and approval.
    let eps = env.service.list_endpoints().await.unwrap();
    assert_eq!(eps.len(), 1);
    assert_eq!(eps[0].name, "ep-one");
    assert_eq!(eps[0].approval, ApprovalStatus::Approved);

    // Approving a new endpoint while disabled approves it without re-enabling the receiver.
    let ep2 = base_file("EpDisable0000002", Scheme::Github, "events.ep-two");
    env.add_endpoint("ep-two", ep2, false).await;
    let approved2 = env
        .service
        .approve_endpoint("ep-two", None, &HumanPress::for_test())
        .await
        .unwrap();
    assert_eq!(approved2.approval, ApprovalStatus::Approved);
    assert_eq!(env.service.receiver_status().await.state, "stopped");

    // Explicit owner-press receiver_enable clears the off intent and brings the receiver live.
    let back = env
        .service
        .receiver_enable(&HumanPress::for_test(), None)
        .await
        .unwrap();
    assert_eq!(back.state, "live");
    assert_eq!(env.host.enable_calls.lock().len(), 1);
    assert_eq!(env.service.receiver_status().await.state, "live");

    // RPC guard: events_receiver_disable requires owner (refuses guest, allows owner).
    let server = rpc_core::Server::new(runtime::Runtime::new(
        Default::default(),
        std::env::temp_dir(),
    ));
    let (guest_peer, _g1) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
    let mut guest_ext = Extensions::new();
    guest_ext.insert(guest_peer);
    let guest_err = server
        .events_receiver_disable(&guest_ext)
        .await
        .unwrap_err();
    assert_eq!(guest_err.code(), rpc_core::UNAUTHORIZED);
    let unauth_err = server
        .events_receiver_disable(&Extensions::new())
        .await
        .unwrap_err();
    assert_eq!(unauth_err.code(), rpc_core::UNAUTHORIZED);
}
