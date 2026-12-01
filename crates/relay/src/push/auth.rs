//! Ed25519 caller identity, canonical request signing/verification, PEM decoding,
//! and transport URL validation for `/push/v1` (contract §3.2, §3.3).

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use aws_lc_rs::signature::{self, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use base64::Engine;
use rand::Rng as _;
use sha2::{Digest, Sha256};
use url::{Host, Url};

use crate::cookie;

/// Content-Type for `POST /push/v1`.
pub const CONTENT_TYPE_PUSH_V1: &str = "application/vnd.theuth.push.v1";
/// Header carrying the caller's 32-byte Ed25519 public key (43-char base64url, no pad).
pub const HDR_KEY: &str = "theuth-push-key";
/// Header carrying decimal Unix timestamp in seconds.
pub const HDR_TIME: &str = "theuth-push-time";
/// Header carrying hop count (`1..=3`).
pub const HDR_HOPS: &str = "theuth-push-hops";
/// Header carrying the 64-byte Ed25519 signature (86-char base64url, no pad).
pub const HDR_SIG: &str = "theuth-push-sig";

/// Maximum allowed clock skew in seconds (`|now - time| <= 300`).
pub const MAX_CLOCK_SKEW_SECS: u64 = 300;
/// Maximum allowed hop count across forwarding relays.
pub const MAX_HOPS: u8 = 3;

/// Base64url (no padding) encoding helper.
pub fn b64url_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Base64url (no padding) decoding helper requiring exact byte length.
pub fn b64url_decode_exact<const N: usize>(s: &str) -> Option<[u8; N]> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .ok()?;
    bytes.try_into().ok()
}

/// Current Unix timestamp in seconds.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Decode a PEM block (e.g. `PRIVATE KEY` or `RSA PRIVATE KEY`) into raw DER bytes.
/// Returns `(label, der_bytes)`.
pub fn decode_pem(pem: &str) -> anyhow::Result<(String, Vec<u8>)> {
    let mut label: Option<String> = None;
    let mut b64 = String::new();
    for line in pem.lines() {
        let trimmed = line.trim();
        if label.is_none() {
            if let Some(rest) = trimmed
                .strip_prefix("-----BEGIN ")
                .and_then(|s| s.strip_suffix("-----"))
            {
                label = Some(rest.to_owned());
            }
        } else if trimmed.starts_with("-----END ") {
            break;
        } else {
            b64.push_str(trimmed);
        }
    }
    let Some(label) = label else {
        bail!("missing PEM BEGIN header");
    };
    let der = base64::engine::general_purpose::STANDARD
        .decode(&b64)
        .context("invalid base64 in PEM")?;
    Ok((label, der))
}

/// Caller Ed25519 identity used to sign outbound `/push/v1` requests and detect self-loops.
pub struct CallerIdentity {
    keypair: Ed25519KeyPair,
    pub_bytes: [u8; 32],
    pub_b64: String,
    source: IdentitySource,
}

/// How the caller identity seed was obtained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentitySource {
    /// Explicit `--push-key` / `THEUTH_RELAY_PUSH_KEY`.
    Explicit,
    /// Derived from `--cookie-secret` via `HMAC-SHA256(secret, "theuth-push-key/1")`.
    CookieSecret,
    /// Ephemeral random key generated at startup.
    Ephemeral,
}

impl CallerIdentity {
    /// Derive the Ed25519 caller key following contract §3.3 priority order:
    /// 1. `--push-key` (existing file path or inline 43-char base64url 32-byte seed)
    /// 2. `--cookie-secret` (`HMAC-SHA256(secret, "theuth-push-key/1")`)
    /// 3. 32 random bytes from `rand::rng()`.
    pub fn load(
        push_key: Option<&str>,
        cookie_secret: Option<&[u8]>,
    ) -> anyhow::Result<Self> {
        let push_key = push_key.map(str::trim).filter(|s| !s.is_empty());
        let (seed, source) = if let Some(raw) = push_key {
            let text = if Path::new(raw).is_file() {
                std::fs::read_to_string(raw)
                    .with_context(|| format!("reading --push-key {raw}"))?
            } else {
                raw.to_owned()
            };
            let trimmed = text.trim();
            let Some(seed) = b64url_decode_exact::<32>(trimmed) else {
                bail!("--push-key must be 43-char base64url (no pad) of 32 bytes");
            };
            (seed, IdentitySource::Explicit)
        } else if let Some(secret) = cookie_secret.filter(|s| !s.is_empty()) {
            let seed = cookie::hmac_sha256(secret, b"theuth-push-key/1");
            (seed, IdentitySource::CookieSecret)
        } else {
            let mut seed = [0u8; 32];
            rand::rng().fill_bytes(&mut seed);
            (seed, IdentitySource::Ephemeral)
        };
        Self::from_seed(seed, source)
    }

    /// Construct from a raw 32-byte Ed25519 seed.
    pub fn from_seed(seed: [u8; 32], source: IdentitySource) -> anyhow::Result<Self> {
        let keypair = Ed25519KeyPair::from_seed_unchecked(&seed)
            .map_err(|e| anyhow::anyhow!("invalid Ed25519 seed: {e:?}"))?;
        let pub_bytes: [u8; 32] = keypair
            .public_key()
            .as_ref()
            .try_into()
            .map_err(|_| anyhow::anyhow!("unexpected Ed25519 public key length"))?;
        let pub_b64 = b64url_encode(&pub_bytes);
        Ok(Self {
            keypair,
            pub_bytes,
            pub_b64,
            source,
        })
    }

    /// Generate an ephemeral random caller identity (for tests).
    #[cfg(test)]
    pub fn random() -> Self {
        let mut seed = [0u8; 32];
        rand::rng().fill_bytes(&mut seed);
        Self::from_seed(seed, IdentitySource::Ephemeral).expect("valid random seed")
    }

    /// 32-byte public key.
    pub fn public_key_bytes(&self) -> &[u8; 32] {
        &self.pub_bytes
    }

    /// 43-character base64url (no pad) public key.
    #[cfg(test)]
    pub fn public_key_b64(&self) -> &str {
        &self.pub_b64
    }

    /// First 8 characters of the base64url public key (log-safe).
    pub fn key_prefix(&self) -> &str {
        &self.pub_b64[..self.pub_b64.len().min(8)]
    }

    /// How this identity was seeded.
    pub fn source(&self) -> IdentitySource {
        self.source
    }

    /// Sign a `/push/v1` request and return `(key_b64, time_str, hops_str, sig_b64)`.
    pub fn sign_request(
        &self,
        normalized_host: &str,
        time: u64,
        hops: u8,
        body: &[u8],
    ) -> SignedHeaders {
        let time_str = time.to_string();
        let hops_str = hops.to_string();
        let input = canonical_signing_input(normalized_host, &time_str, &hops_str, body);
        let sig = self.keypair.sign(&input);
        SignedHeaders {
            key: self.pub_b64.clone(),
            time: time_str,
            hops: hops_str,
            sig: b64url_encode(sig.as_ref()),
        }
    }
}

/// Signed request header values for `POST /push/v1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedHeaders {
    /// `theuth-push-key`
    pub key: String,
    /// `theuth-push-time`
    pub time: String,
    /// `theuth-push-hops`
    pub hops: String,
    /// `theuth-push-sig`
    pub sig: String,
}

/// Build the canonical `SIGNED` bytes per contract §3.2:
/// `"theuth-push/1\n" ‖ lowercase(host_without_default_port) ‖ "\n" ‖ time_str ‖ "\n" ‖ hops_str ‖ "\n" ‖ lowercase_hex(SHA-256(body))`
pub fn canonical_signing_input(
    normalized_host: &str,
    time_str: &str,
    hops_str: &str,
    body: &[u8],
) -> Vec<u8> {
    let body_hash = hex::encode(Sha256::digest(body));
    format!("theuth-push/1\n{normalized_host}\n{time_str}\n{hops_str}\n{body_hash}").into_bytes()
}

/// Verify an Ed25519 signature over the canonical `SIGNED` bytes.
pub fn verify_signature(
    pub_key: &[u8; 32],
    sig: &[u8; 64],
    normalized_host: &str,
    time_str: &str,
    hops_str: &str,
    body: &[u8],
) -> bool {
    let input = canonical_signing_input(normalized_host, time_str, hops_str, body);
    UnparsedPublicKey::new(&signature::ED25519, pub_key)
        .verify(&input, sig)
        .is_ok()
}

/// Normalize a `Host` / `:authority` header value per contract §3.2:
/// ASCII-lowercased, stripping `:443` for `https` and `:80` for `http`, keeping non-default ports.
pub fn normalize_host(raw: &str, is_https: bool) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    let default_suffix = if is_https { ":443" } else { ":80" };
    if let Some(stripped) = lower.strip_suffix(default_suffix) {
        stripped.to_owned()
    } else {
        lower
    }
}

/// Extract the normalized host string from a parsed [`Url`].
pub fn normalize_url_host(url: &Url) -> anyhow::Result<String> {
    let Some(host) = url.host_str() else {
        bail!("URL missing host: {url}");
    };
    let lower = host.to_ascii_lowercase();
    // `Url::port()` already returns `None` for `:443` on https and `:80` on http.
    match url.port() {
        Some(port) => Ok(format!("{lower}:{port}")),
        None => Ok(lower),
    }
}

/// Validate a `/push/v1` target URL per contract §3.2:
/// TLS (`https://`) required; `http://` permitted ONLY when host is loopback
/// (`localhost`, `127.0.0.1`, `::1`).
pub fn validate_push_url(raw: &str) -> anyhow::Result<Url> {
    let url = Url::parse(raw).with_context(|| format!("invalid push URL: {raw}"))?;
    match url.scheme() {
        "https" => {
            if url.host().is_none() {
                bail!("push URL missing host: {raw}");
            }
            Ok(url)
        }
        "http" => {
            let loopback = match url.host() {
                Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
                Some(Host::Ipv4(ip)) => ip.is_loopback(),
                Some(Host::Ipv6(ip)) => ip.is_loopback(),
                None => false,
            };
            if !loopback {
                bail!("push URL must use https:// (http:// is only permitted for loopback hosts)");
            }
            Ok(url)
        }
        other => bail!("unsupported push URL scheme {other:?}; expected https://"),
    }
}

/// Resolve the `/push/v1` endpoint URL from a base URL (appends `/push/v1` if path is empty or `/`).
pub fn resolve_push_v1_url(raw: &str) -> anyhow::Result<Url> {
    let mut url = validate_push_url(raw)?;
    if url.path().is_empty() || url.path() == "/" {
        url.set_path("/push/v1");
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_derivation_priority_and_determinism() {
        let seed = [0x42u8; 32];
        let b64 = b64url_encode(&seed);
        let id1 = CallerIdentity::load(Some(&b64), Some(b"cookie-secret")).unwrap();
        assert_eq!(id1.source(), IdentitySource::Explicit);
        assert_eq!(id1.public_key_b64().len(), 43);

        // File path form
        let tmp = std::env::temp_dir().join(format!("theuth-push-key-{}", rand::random::<u64>()));
        std::fs::write(&tmp, format!("{b64}\n")).unwrap();
        let id_file = CallerIdentity::load(Some(tmp.to_str().unwrap()), None).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(id1.public_key_bytes(), id_file.public_key_bytes());

        // Cookie secret fallback
        let id_c1 = CallerIdentity::load(None, Some(b"my-secret")).unwrap();
        let id_c2 = CallerIdentity::load(Some(""), Some(b"my-secret")).unwrap();
        assert_eq!(id_c1.source(), IdentitySource::CookieSecret);
        assert_eq!(id_c1.public_key_bytes(), id_c2.public_key_bytes());

        // Ephemeral fallback
        let id_e = CallerIdentity::load(None, None).unwrap();
        assert_eq!(id_e.source(), IdentitySource::Ephemeral);
        assert_eq!(id_e.public_key_b64().len(), 43);
    }

    #[test]
    fn sign_verify_and_host_normalization() {
        let id = CallerIdentity::random();
        let body = b"hello-push-record";
        let host = normalize_host("Relay.Theuth.IO:443", true);
        assert_eq!(host, "relay.theuth.io");
        assert_eq!(normalize_host("127.0.0.1:8787", false), "127.0.0.1:8787");
        assert_eq!(normalize_host("LocalHost:80", false), "localhost");
        assert_eq!(normalize_host("[::1]:8787", false), "[::1]:8787");

        let hdrs = id.sign_request(&host, 1_700_000_000, 1, body);
        assert_eq!(hdrs.key.len(), 43);
        assert_eq!(hdrs.sig.len(), 86);

        let pk = b64url_decode_exact::<32>(&hdrs.key).unwrap();
        let sig = b64url_decode_exact::<64>(&hdrs.sig).unwrap();
        assert!(verify_signature(
            &pk,
            &sig,
            &host,
            &hdrs.time,
            &hdrs.hops,
            body
        ));
        // Wrong host fails
        assert!(!verify_signature(
            &pk,
            &sig,
            "other.example.com",
            &hdrs.time,
            &hdrs.hops,
            body
        ));
        // Tampered body fails
        assert!(!verify_signature(
            &pk,
            &sig,
            &host,
            &hdrs.time,
            &hdrs.hops,
            b"tampered"
        ));
        // Tampered hops fails
        assert!(!verify_signature(&pk, &sig, &host, &hdrs.time, "2", body));
    }

    #[test]
    fn transport_url_validation() {
        assert!(validate_push_url("https://relay.theuth.io").is_ok());
        assert!(validate_push_url("http://localhost:8787").is_ok());
        assert!(validate_push_url("http://127.0.0.1:8787").is_ok());
        assert!(validate_push_url("http://[::1]:8787").is_ok());
        assert!(validate_push_url("http://relay.theuth.io").is_err());
        assert!(validate_push_url("http://10.0.0.1:8787").is_err());
        assert!(validate_push_url("ftp://relay.theuth.io").is_err());

        let u = resolve_push_v1_url("https://relay.theuth.io").unwrap();
        assert_eq!(u.as_str(), "https://relay.theuth.io/push/v1");
        let u2 = resolve_push_v1_url("http://127.0.0.1:9000/custom/push").unwrap();
        assert_eq!(u2.as_str(), "http://127.0.0.1:9000/custom/push");
    }
}
