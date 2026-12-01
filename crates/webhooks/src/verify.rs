//! Webhook signature and timestamp verification for all six presets (design doc 231 §2).
//!
//! All signatures are verified against the raw request body bytes using constant-time comparison
//! (`hmac::Mac::verify_slice` / `subtle::ConstantTimeEq`).

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use hmac::{Hmac, KeyInit as _, Mac as _};
use http::HeaderMap;
use sha1::Sha1;
use sha2::Sha256;
use subtle::ConstantTimeEq as _;

use crate::endpoint::{Endpoint, FieldSource, HmacAlgo, HmacConfig, HmacEncoding, Scheme, sha256_hex};

type HmacSha256 = Hmac<Sha256>;
type HmacSha1 = Hmac<Sha1>;

/// Allowed clock skew for timestamped schemes (Stripe, Slack, Standard Webhooks): ±5 minutes.
pub const FRESHNESS_WINDOW_SECS: i64 = 300;

/// Maximum number of `v1` signature entries examined in Stripe / Standard Webhooks headers.
pub const MAX_V1_SIGNATURES: usize = 16;

/// Successful verification result.
#[derive(Clone, Debug, PartialEq)]
pub struct Verified {
    /// Extracted event type, or `""` when unknown.
    pub event_type: String,
    /// Extracted delivery id, or SHA-256 hex of body when absent.
    pub delivery_id: String,
    /// Parsed JSON body, or [`serde_json::Value::Null`] when the body is not JSON.
    pub body_json: serde_json::Value,
    /// Present for Slack `url_verification` challenges (caller returns 200 without dispatch).
    pub slack_challenge: Option<String>,
    /// `true` when verification succeeded using the rotated-out previous secret (`back = 1`).
    pub used_previous_secret: bool,
}

/// Reason a request failed signature or timestamp verification (maps to HTTP 401).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    /// A required header was absent or non-ASCII.
    #[error("missing required header: {0}")]
    MissingHeader(&'static str),
    /// A signature or timestamp header could not be parsed.
    #[error("malformed header: {0}")]
    MalformedHeader(String),
    /// A timestamped scheme's timestamp fell outside ±5 minutes.
    #[error("timestamp outside freshness window")]
    StaleTimestamp,
    /// Signature or bearer token did not match.
    #[error("signature verification failed")]
    InvalidSignature,
}

/// Whether `now_ms` is within `grace` of `rotated_ms`.
pub fn within_grace(rotated_ms: Option<u64>, now_ms: u64, grace: Duration) -> bool {
    if grace.is_zero() {
        return false;
    }
    let Some(rot) = rotated_ms else {
        return false;
    };
    let grace_ms = u64::try_from(grace.as_millis()).unwrap_or(u64::MAX);
    now_ms.saturating_sub(rot) <= grace_ms
}

/// Verify an inbound request against `current_secret`, falling back to `previous_secret` (`back = 1`)
/// only when signature verification fails and `now_ms` is within `endpoint.grace` of `rotated_ms`.
pub fn verify_with_secrets(
    endpoint: &Endpoint,
    headers: &HeaderMap,
    body: &[u8],
    current_secret: &str,
    previous_secret: Option<(&str, Option<u64>)>,
    now_ms: u64,
) -> Result<Verified, VerifyError> {
    match verify_single(endpoint, headers, body, current_secret, now_ms) {
        Ok(v) => Ok(v),
        Err(VerifyError::InvalidSignature) => {
            if let Some((prev, rotated_ms)) = previous_secret
                && within_grace(rotated_ms, now_ms, endpoint.grace)
                && let Ok(mut v) = verify_single(endpoint, headers, body, prev, now_ms)
            {
                v.used_previous_secret = true;
                return Ok(v);
            }
            Err(VerifyError::InvalidSignature)
        }
        Err(other) => Err(other),
    }
}

/// Verify a request using a single secret value.
///
/// Always verifies headers, freshness, and signature BEFORE parsing the JSON body so
/// unauthenticated requests cannot trigger JSON deserialization work.
pub fn verify_single(
    endpoint: &Endpoint,
    headers: &HeaderMap,
    body: &[u8],
    secret: &str,
    now_ms: u64,
) -> Result<Verified, VerifyError> {
    let now_secs = i64::try_from(now_ms / 1000).unwrap_or(i64::MAX);

    // Phase 1: verify signature / timestamp against raw bytes (no JSON parsing yet).
    let std_msg_id = match endpoint.scheme {
        Scheme::Github => {
            verify_github_sig(headers, body, secret)?;
            None
        }
        Scheme::Stripe => {
            verify_stripe_sig(headers, body, secret, now_secs)?;
            None
        }
        Scheme::Slack => {
            verify_slack_sig(headers, body, secret, now_secs)?;
            None
        }
        Scheme::Standard => Some(verify_standard_sig(headers, body, secret, now_secs)?),
        Scheme::Hmac => {
            let cfg = endpoint
                .hmac
                .as_ref()
                .ok_or_else(|| VerifyError::MalformedHeader("missing hmac config".to_owned()))?;
            verify_hmac_sig(cfg, headers, body, secret)?;
            None
        }
        Scheme::Bearer => {
            verify_bearer_sig(headers, secret)?;
            None
        }
    };

    // Phase 2: signature passed — now parse JSON and extract event metadata.
    let body_json: serde_json::Value =
        serde_json::from_slice(body).unwrap_or(serde_json::Value::Null);

    let (event_type, delivery_id, slack_challenge) = match endpoint.scheme {
        Scheme::Github => {
            let event_type = header_str(headers, "x-github-event")
                .unwrap_or_default()
                .to_owned();
            let delivery_id = header_str(headers, "x-github-delivery")
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| sha256_hex(body));
            (event_type, delivery_id, None)
        }
        Scheme::Stripe => {
            let event_type = json_path_string(&body_json, "type").unwrap_or_default();
            let delivery_id = json_path_string(&body_json, "id")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| sha256_hex(body));
            (event_type, delivery_id, None)
        }
        Scheme::Slack => {
            let top_type = json_path_string(&body_json, "type").unwrap_or_default();
            let slack_challenge = if top_type == "url_verification" {
                Some(json_path_string(&body_json, "challenge").unwrap_or_default())
            } else {
                None
            };
            let event_type = if top_type == "event_callback" {
                json_path_string(&body_json, "event.type").unwrap_or(top_type)
            } else {
                top_type
            };
            let delivery_id = json_path_string(&body_json, "event_id")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| sha256_hex(body));
            (event_type, delivery_id, slack_challenge)
        }
        Scheme::Standard => {
            let event_type = json_path_string(&body_json, "type").unwrap_or_default();
            let delivery_id = std_msg_id.unwrap_or_else(|| sha256_hex(body));
            (event_type, delivery_id, None)
        }
        Scheme::Hmac | Scheme::Bearer => {
            let event_type =
                extract_field(endpoint.type_from.as_ref(), headers, &body_json).unwrap_or_default();
            let delivery_id = extract_field(endpoint.id_from.as_ref(), headers, &body_json)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| sha256_hex(body));
            (event_type, delivery_id, None)
        }
    };

    Ok(Verified {
        event_type,
        delivery_id,
        body_json,
        slack_challenge,
        used_previous_secret: false,
    })
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn check_freshness(ts: i64, now_secs: i64) -> Result<(), VerifyError> {
    if now_secs.abs_diff(ts) > u64::try_from(FRESHNESS_WINDOW_SECS).unwrap_or(300) {
        return Err(VerifyError::StaleTimestamp);
    }
    Ok(())
}

/// Traverse a dotted path (`"a.b.0.c"`) inside a JSON value and convert scalar leaf to string.
pub fn json_path_string(val: &serde_json::Value, path: &str) -> Option<String> {
    let mut cur = val;
    for seg in path.split('.') {
        cur = match cur {
            serde_json::Value::Object(map) => map.get(seg)?,
            serde_json::Value::Array(arr) => {
                let idx: usize = seg.parse().ok()?;
                arr.get(idx)?
            }
            _ => return None,
        };
    }
    match cur {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn extract_field(
    src: Option<&FieldSource>,
    headers: &HeaderMap,
    body_json: &serde_json::Value,
) -> Option<String> {
    match src? {
        FieldSource::Header(name) => header_str(headers, name).map(ToOwned::to_owned),
        FieldSource::Json(path) => json_path_string(body_json, path),
    }
}

fn compute_hmac_sha256(key: &[u8], chunks: &[&[u8]]) -> Option<[u8; 32]> {
    let mut mac = HmacSha256::new_from_slice(key).ok()?;
    for chunk in chunks {
        mac.update(chunk);
    }
    Some(mac.finalize().into_bytes().into())
}

fn verify_hmac_sha256(key: &[u8], chunks: &[&[u8]], expected: &[u8]) -> bool {
    let Ok(mut mac) = HmacSha256::new_from_slice(key) else {
        return false;
    };
    for chunk in chunks {
        mac.update(chunk);
    }
    mac.verify_slice(expected).is_ok()
}

fn verify_hmac_sha1(key: &[u8], chunks: &[&[u8]], expected: &[u8]) -> bool {
    let Ok(mut mac) = HmacSha1::new_from_slice(key) else {
        return false;
    };
    for chunk in chunks {
        mac.update(chunk);
    }
    mac.verify_slice(expected).is_ok()
}

fn ct_match_any(expected: &[u8], candidates: &[Vec<u8>]) -> bool {
    let mut matched = subtle::Choice::from(0u8);
    for cand in candidates {
        matched |= expected.ct_eq(cand.as_slice());
    }
    bool::from(matched)
}

fn verify_github_sig(headers: &HeaderMap, body: &[u8], secret: &str) -> Result<(), VerifyError> {
    let raw_sig = header_str(headers, "x-hub-signature-256")
        .ok_or(VerifyError::MissingHeader("X-Hub-Signature-256"))?;
    let hex_part = raw_sig
        .strip_prefix("sha256=")
        .ok_or_else(|| VerifyError::MalformedHeader("expected sha256= prefix".to_owned()))?;
    let sig_bytes = hex::decode(hex_part)
        .map_err(|_| VerifyError::MalformedHeader("invalid hex signature".to_owned()))?;

    if !verify_hmac_sha256(secret.as_bytes(), &[body], &sig_bytes) {
        return Err(VerifyError::InvalidSignature);
    }
    Ok(())
}

fn verify_stripe_sig(
    headers: &HeaderMap,
    body: &[u8],
    secret: &str,
    now_secs: i64,
) -> Result<(), VerifyError> {
    let raw = header_str(headers, "stripe-signature")
        .ok_or(VerifyError::MissingHeader("Stripe-Signature"))?;

    let mut ts_raw: Option<&str> = None;
    let mut v1_seen: usize = 0;
    let mut v1_sigs: Vec<Vec<u8>> = Vec::new();
    for part in raw.split(',') {
        let Some((k, v)) = part.trim().split_once('=') else {
            continue;
        };
        match k.trim() {
            "t" => ts_raw = Some(v.trim()),
            "v1" if v1_seen < MAX_V1_SIGNATURES => {
                v1_seen += 1;
                if let Ok(decoded) = hex::decode(v.trim()) {
                    v1_sigs.push(decoded);
                }
            }
            _ => {}
        }
    }
    let ts_str = ts_raw
        .ok_or_else(|| VerifyError::MalformedHeader("missing t= in Stripe-Signature".to_owned()))?;
    let ts: i64 = ts_str
        .parse()
        .map_err(|_| VerifyError::MalformedHeader("invalid t= in Stripe-Signature".to_owned()))?;
    if v1_sigs.is_empty() {
        return Err(VerifyError::MalformedHeader(
            "missing valid v1= in Stripe-Signature".to_owned(),
        ));
    }
    check_freshness(ts, now_secs)?;

    let prefix = format!("{ts_str}.");
    let digest = compute_hmac_sha256(secret.as_bytes(), &[prefix.as_bytes(), body])
        .ok_or(VerifyError::InvalidSignature)?;
    if !ct_match_any(&digest, &v1_sigs) {
        return Err(VerifyError::InvalidSignature);
    }
    Ok(())
}

fn verify_slack_sig(
    headers: &HeaderMap,
    body: &[u8],
    secret: &str,
    now_secs: i64,
) -> Result<(), VerifyError> {
    let raw_sig = header_str(headers, "x-slack-signature")
        .ok_or(VerifyError::MissingHeader("X-Slack-Signature"))?;
    let ts_str = header_str(headers, "x-slack-request-timestamp")
        .ok_or(VerifyError::MissingHeader("X-Slack-Request-Timestamp"))?;
    let ts: i64 = ts_str.trim().parse().map_err(|_| {
        VerifyError::MalformedHeader("invalid X-Slack-Request-Timestamp".to_owned())
    })?;
    let hex_part = raw_sig
        .strip_prefix("v0=")
        .ok_or_else(|| VerifyError::MalformedHeader("expected v0= prefix".to_owned()))?;
    let sig_bytes = hex::decode(hex_part)
        .map_err(|_| VerifyError::MalformedHeader("invalid hex signature".to_owned()))?;

    check_freshness(ts, now_secs)?;

    let prefix = format!("v0:{}:", ts_str.trim());
    if !verify_hmac_sha256(secret.as_bytes(), &[prefix.as_bytes(), body], &sig_bytes) {
        return Err(VerifyError::InvalidSignature);
    }
    Ok(())
}

fn verify_standard_sig(
    headers: &HeaderMap,
    body: &[u8],
    secret: &str,
    now_secs: i64,
) -> Result<String, VerifyError> {
    let msg_id = header_str(headers, "webhook-id")
        .filter(|s| !s.trim().is_empty())
        .ok_or(VerifyError::MissingHeader("webhook-id"))?
        .trim();
    let ts_str = header_str(headers, "webhook-timestamp")
        .ok_or(VerifyError::MissingHeader("webhook-timestamp"))?
        .trim();
    let ts: i64 = ts_str
        .parse()
        .map_err(|_| VerifyError::MalformedHeader("invalid webhook-timestamp".to_owned()))?;
    let raw_sig = header_str(headers, "webhook-signature")
        .ok_or(VerifyError::MissingHeader("webhook-signature"))?;

    let mut v1_seen: usize = 0;
    let mut v1_sigs: Vec<Vec<u8>> = Vec::new();
    for token in raw_sig.split_whitespace() {
        if let Some(b64) = token.strip_prefix("v1,") {
            if v1_seen >= MAX_V1_SIGNATURES {
                break;
            }
            v1_seen += 1;
            if let Ok(decoded) = B64.decode(b64) {
                v1_sigs.push(decoded);
            }
        }
    }
    if v1_sigs.is_empty() {
        return Err(VerifyError::MalformedHeader(
            "missing valid v1,<base64> in webhook-signature".to_owned(),
        ));
    }

    check_freshness(ts, now_secs)?;

    let raw_key = secret.strip_prefix("whsec_").unwrap_or(secret);
    let key = B64
        .decode(raw_key)
        .map_err(|_| VerifyError::InvalidSignature)?;

    let prefix = format!("{msg_id}.{ts_str}.");
    let digest = compute_hmac_sha256(&key, &[prefix.as_bytes(), body])
        .ok_or(VerifyError::InvalidSignature)?;
    if !ct_match_any(&digest, &v1_sigs) {
        return Err(VerifyError::InvalidSignature);
    }
    Ok(msg_id.to_owned())
}

fn verify_hmac_sig(
    cfg: &HmacConfig,
    headers: &HeaderMap,
    body: &[u8],
    secret: &str,
) -> Result<(), VerifyError> {
    let raw_sig = header_str(headers, &cfg.header)
        .ok_or_else(|| VerifyError::MalformedHeader(format!("missing header {}", cfg.header)))?;
    let encoded = if cfg.prefix.is_empty() {
        raw_sig.trim()
    } else {
        raw_sig
            .trim()
            .strip_prefix(&cfg.prefix)
            .ok_or_else(|| VerifyError::MalformedHeader(format!("missing prefix {:?}", cfg.prefix)))?
    };
    let sig_bytes = match cfg.encoding {
        HmacEncoding::Hex => hex::decode(encoded)
            .map_err(|_| VerifyError::MalformedHeader("invalid hex signature".to_owned()))?,
        HmacEncoding::Base64 => B64
            .decode(encoded)
            .map_err(|_| VerifyError::MalformedHeader("invalid base64 signature".to_owned()))?,
    };
    let ok = match cfg.algo {
        HmacAlgo::Sha256 => verify_hmac_sha256(secret.as_bytes(), &[body], &sig_bytes),
        HmacAlgo::Sha1 => verify_hmac_sha1(secret.as_bytes(), &[body], &sig_bytes),
    };
    if !ok {
        return Err(VerifyError::InvalidSignature);
    }
    Ok(())
}

fn verify_bearer_sig(headers: &HeaderMap, secret: &str) -> Result<(), VerifyError> {
    let auth = header_str(headers, "authorization")
        .ok_or(VerifyError::MissingHeader("Authorization"))?;
    let token = auth
        .strip_prefix("Bearer ")
        .ok_or_else(|| VerifyError::MalformedHeader("expected Bearer token".to_owned()))?;

    if !bool::from(token.as_bytes().ct_eq(secret.as_bytes())) {
        return Err(VerifyError::InvalidSignature);
    }
    Ok(())
}
