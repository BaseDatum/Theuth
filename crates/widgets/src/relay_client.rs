//! Encrypted relay mailbox client for widget snapshots (T-820).
//!
//! Transport & crypto contract aligned with `widgets-ios` (`WidgetMailboxCrypto.swift`) and `widgets-relay`:
//! - Cipher: IETF `ChaCha20-Poly1305` (12-byte nonce, 16-byte Poly1305 tag).
//! - JSON envelope fields (`v: 1`, `alg: "chacha20poly1305"`, `nonce`, `ciphertext`, `aad`) match
//!   `WidgetEncryptedEnvelope` in `WidgetMailboxCrypto.swift` byte-for-byte so the iOS extension's
//!   `WidgetMailboxCrypto.openEnvelope` decrypts snapshots directly.
//! - Engine posts to `<relay_http>/widgets/v1/mailbox/<device_id>/<widget_id>`, which stores the
//!   opaque encrypted envelope and sends a WidgetKit APNs push (`apns-push-type: widgets`, topic
//!   `<app_id>.push-type.widgets`).

use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use serde::{Deserialize, Serialize};
use snow::params::DHChoice;
use snow::resolvers::{CryptoResolver as _, DefaultResolver};

use crate::model::WidgetSnapshot;

/// Envelope wire version matching `WidgetMailboxCrypto.envelopeVersion`.
pub const ENVELOPE_VERSION: u8 = 1;

/// Cipher name matching `WidgetMailboxCipher.chacha20Poly1305`.
pub const ENVELOPE_ALG: &str = "chacha20poly1305";

/// HKDF-SHA256 salt matching `WidgetMailboxCrypto.hkdfSalt`.
pub const HKDF_SALT: &[u8] = b"theuth-widget-v1";

/// HKDF-SHA256 info for the 32-byte mailbox AEAD key (`WidgetMailboxCrypto.hkdfMailboxKeyInfo`).
pub const WIDGET_KEY_DOMAIN: &[u8] = b"theuth/widget-mailbox/v1";

/// HKDF-SHA256 info for the 32-byte mailbox Bearer auth token (`WidgetMailboxCrypto.hkdfMailboxAuthInfo`).
pub const WIDGET_AUTH_DOMAIN: &[u8] = b"theuth/widget-mailbox-auth/v1";

/// Standard IETF ChaCha20-Poly1305 nonce length (12 bytes).
const NONCE_LEN: usize = 12;

/// Sealed JSON envelope matching `WidgetEncryptedEnvelope` in `WidgetMailboxCrypto.swift`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedSnapshotEnvelope {
    pub v: u8,
    pub alg: String,
    /// `base64url_nopad(nonce[12])`
    pub nonce: String,
    /// `base64url_nopad(ciphertext || poly1305_tag[16])`
    pub ciphertext: String,
    /// Associated data string (`"widget:<widget_id>:<rev>"`).
    pub aad: String,
}

/// Symmetric AEAD key + relay Bearer auth token derived identically to `WidgetMailboxCrypto.swift`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DerivedMailboxKeys {
    pub symmetric_key: [u8; 32],
    pub auth_token: String,
}

/// Compute `X25519(private_scalar, peer_public)` matching Curve25519 key agreement in CryptoKit.
pub fn x25519_shared_secret(
    private_scalar: &[u8; 32],
    peer_public: &[u8; 32],
) -> Result<[u8; 32], String> {
    let mut dh = DefaultResolver
        .resolve_dh(&DHChoice::Curve25519)
        .ok_or_else(|| "Curve25519 DH unavailable".to_owned())?;
    dh.set(private_scalar);
    let mut shared = [0u8; 32];
    dh.dh(peer_public, &mut shared)
        .map_err(|_| "X25519 key agreement failed".to_owned())?;
    if shared.iter().all(|&b| b == 0) {
        return Err("X25519 produced low-order all-zero shared secret".to_owned());
    }
    Ok(shared)
}

/// Derive both the 32-byte ChaCha20-Poly1305 key and `base64url` Bearer auth token from an
/// X25519 shared secret (or 32-byte pre-shared pairing key) via HKDF-SHA256, matching
/// `WidgetMailboxCrypto.deriveKeys` byte-for-byte.
#[must_use]
pub fn derive_mailbox_keys(shared_secret: &[u8]) -> DerivedMailboxKeys {
    let sym = link::identity::hkdf_sha256_32(HKDF_SALT, shared_secret, WIDGET_KEY_DOMAIN);
    let auth = link::identity::hkdf_sha256_32(HKDF_SALT, shared_secret, WIDGET_AUTH_DOMAIN);
    DerivedMailboxKeys {
        symmetric_key: *sym,
        auth_token: URL_SAFE_NO_PAD.encode(auth.as_slice()),
    }
}

/// Derive mailbox keys directly from `(engine_private, device_public)`.
pub fn derive_mailbox_keys_x25519(
    engine_private: &[u8; 32],
    device_public: &[u8; 32],
) -> Result<DerivedMailboxKeys, String> {
    let shared = x25519_shared_secret(engine_private, device_public)?;
    Ok(derive_mailbox_keys(&shared))
}

/// Derive the 32-byte symmetric ChaCha20-Poly1305 key from shared pairing key material.
#[must_use]
pub fn derive_widget_key(pairing_key: &[u8]) -> [u8; 32] {
    derive_mailbox_keys(pairing_key).symmetric_key
}

/// Associated data bound to the ciphertext: `"widget:<widget_id>:<rev>"`.
#[must_use]
pub fn snapshot_aad(widget_id: &str, rev: u64) -> String {
    format!("widget:{widget_id}:{rev}")
}

/// Encrypt a [`WidgetSnapshot`] with `ChaCha20-Poly1305` into a [`SealedSnapshotEnvelope`].
pub fn seal_snapshot(
    snapshot: &WidgetSnapshot,
    key: &[u8; 32],
) -> Result<SealedSnapshotEnvelope, String> {
    let plaintext =
        serde_json::to_vec(snapshot).map_err(|e| format!("serialize widget snapshot: {e}"))?;
    let aad = snapshot_aad(&snapshot.widget_id, snapshot.rev);
    let nonce: [u8; NONCE_LEN] = rand::random();
    let ct_and_tag = ChaCha20Poly1305::new(key.into())
        .encrypt(
            &nonce.into(),
            Payload {
                msg: &plaintext,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| "ChaCha20-Poly1305 encrypt failed".to_owned())?;
    Ok(SealedSnapshotEnvelope {
        v: ENVELOPE_VERSION,
        alg: ENVELOPE_ALG.to_owned(),
        nonce: URL_SAFE_NO_PAD.encode(nonce),
        ciphertext: URL_SAFE_NO_PAD.encode(ct_and_tag),
        aad,
    })
}

/// Decrypt a [`SealedSnapshotEnvelope`] back into a [`WidgetSnapshot`].
pub fn open_snapshot(
    envelope: &SealedSnapshotEnvelope,
    widget_id: &str,
    rev: u64,
    key: &[u8; 32],
) -> Result<WidgetSnapshot, String> {
    if envelope.v != ENVELOPE_VERSION {
        return Err(format!("unsupported envelope version {}", envelope.v));
    }
    let expected_aad = snapshot_aad(widget_id, rev);
    if envelope.aad != expected_aad {
        return Err("snapshot AAD mismatch".into());
    }
    let nonce_bytes = URL_SAFE_NO_PAD
        .decode(&envelope.nonce)
        .map_err(|e| format!("invalid base64url nonce: {e}"))?;
    let nonce: [u8; NONCE_LEN] = nonce_bytes
        .try_into()
        .map_err(|_| "nonce must be 12 bytes".to_owned())?;
    let ct_and_tag = URL_SAFE_NO_PAD
        .decode(&envelope.ciphertext)
        .map_err(|e| format!("invalid base64url ciphertext: {e}"))?;
    let plaintext = ChaCha20Poly1305::new(key.into())
        .decrypt(
            &nonce.into(),
            Payload {
                msg: &ct_and_tag,
                aad: expected_aad.as_bytes(),
            },
        )
        .map_err(|_| "snapshot decryption failed (bad key, AAD, or tampered payload)".to_owned())?;
    serde_json::from_slice(&plaintext)
        .map_err(|e| format!("invalid decrypted widget snapshot JSON: {e}"))
}

/// One paired iOS/iPadOS device target receiving encrypted widget snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WidgetPushTarget {
    /// Paired device identifier (first 8 chars of `base64url(static_pub)`).
    pub device_id: String,
    /// Shared/pairing key material used to derive the snapshot AEAD key.
    pub pairing_key: [u8; 32],
    /// Optional APNs widget push token (64 lowercase hex chars), when registered.
    pub push_token: Option<String>,
    /// Target iOS bundle ID (e.g. `"io.theuth.ios"`); relay appends `.push-type.widgets`.
    pub app_id: String,
    /// Whether APNs sandbox endpoint should be used.
    pub sandbox: bool,
}

/// Wire body posted to `<relay_http>/widgets/v1/mailbox/<device_id>/<widget_id>`.
///
/// Flattens [`SealedSnapshotEnvelope`] (`v`, `alg`, `nonce`, `ciphertext`, `aad`) at top level
/// so storing/serving the JSON body directly is already a valid `WidgetEncryptedEnvelope` for iOS.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetMailboxPayload {
    #[serde(flatten)]
    pub envelope: SealedSnapshotEnvelope,
    pub widget_id: String,
    pub rev: u64,
    pub device_id: String,
    pub generated_ms: u64,
    pub stale_after_ms: u64,
    /// Ask the relay to emit a WidgetKit APNs push (`apns-push-type: widgets`).
    pub trigger_push: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_token: Option<String>,
    /// Bundle ID (`io.theuth.ios`); relay derives topic `<app_id>.push-type.widgets`.
    pub app_id: String,
    #[serde(default)]
    pub sandbox: bool,
}

/// Summary returned after handing a snapshot to the relay client.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushDeliveryReport {
    pub attempted: usize,
    pub delivered: usize,
    pub skipped_no_targets: bool,
    pub warning: Option<String>,
}

/// Transport abstraction so the engine hands encrypted snapshots to `widgets-relay`
/// (and tests can inject a mock recorder).
#[async_trait]
pub trait WidgetRelayClient: Send + Sync {
    async fn push_snapshot(
        &self,
        snapshot: &WidgetSnapshot,
        targets: &[WidgetPushTarget],
    ) -> Result<PushDeliveryReport, String>;
}

/// Convert a `link.relay` WebSocket URL (`wss://relay.theuth.io`) to its HTTPS origin.
#[must_use]
pub fn relay_http_origin(relay_url: &str) -> String {
    let trimmed = relay_url.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        trimmed.to_owned()
    }
}

/// Production HTTP client that seals snapshots per paired device and POSTs them to
/// `<relay_http>/widgets/v1/mailbox/<device_id>/<widget_id>`.
pub struct HttpWidgetRelayClient {
    relay_http: String,
    http: reqwest::Client,
}

impl HttpWidgetRelayClient {
    /// Construct a client targeting `relay_url` (e.g. `wss://relay.theuth.io` or `https://...`).
    #[must_use]
    pub fn new(relay_url: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            relay_http: relay_http_origin(relay_url),
            http,
        }
    }
}

#[async_trait]
impl WidgetRelayClient for HttpWidgetRelayClient {
    async fn push_snapshot(
        &self,
        snapshot: &WidgetSnapshot,
        targets: &[WidgetPushTarget],
    ) -> Result<PushDeliveryReport, String> {
        if targets.is_empty() {
            return Ok(PushDeliveryReport {
                attempted: 0,
                delivered: 0,
                skipped_no_targets: true,
                warning: None,
            });
        }

        let mut report = PushDeliveryReport {
            attempted: targets.len(),
            delivered: 0,
            skipped_no_targets: false,
            warning: None,
        };
        let mut errors = Vec::new();

        for target in targets {
            let derived = derive_mailbox_keys(&target.pairing_key);
            let envelope = seal_snapshot(snapshot, &derived.symmetric_key)?;
            let body = WidgetMailboxPayload {
                envelope,
                widget_id: snapshot.widget_id.clone(),
                rev: snapshot.rev,
                device_id: target.device_id.clone(),
                generated_ms: snapshot.generated_ms,
                stale_after_ms: snapshot.stale_after_ms,
                trigger_push: target.push_token.is_some(),
                push_token: target.push_token.clone(),
                app_id: target.app_id.clone(),
                sandbox: target.sandbox,
            };
            let url = format!(
                "{}/widgets/v1/mailbox/{}/{}",
                self.relay_http, target.device_id, snapshot.widget_id
            );
            match self
                .http
                .post(&url)
                .bearer_auth(&derived.auth_token)
                .json(&body)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    report.delivered += 1;
                }
                Ok(resp)
                    if resp.status() == reqwest::StatusCode::NOT_FOUND
                        || resp.status() == reqwest::StatusCode::NOT_IMPLEMENTED =>
                {
                    let status = resp.status();
                    tracing::debug!(
                        widget = %snapshot.widget_id,
                        device = %target.device_id,
                        %status,
                        "widgets relay mailbox endpoint not yet available"
                    );
                    report.warning = Some(format!(
                        "relay widget mailbox unavailable ({status}); local snapshot saved"
                    ));
                }
                Ok(resp) => {
                    let status = resp.status();
                    errors.push(format!("device {}: relay HTTP {status}", target.device_id));
                }
                Err(e) => {
                    errors.push(format!("device {}: {e}", target.device_id));
                }
            }
        }

        if !errors.is_empty() && report.delivered == 0 {
            return Err(errors.join("; "));
        }
        if !errors.is_empty() {
            report.warning = Some(errors.join("; "));
        }
        Ok(report)
    }
}

/// No-op relay client used when `link.enabled` is false or in offline mode.
#[derive(Default)]
pub struct NoopRelayClient;

#[async_trait]
impl WidgetRelayClient for NoopRelayClient {
    async fn push_snapshot(
        &self,
        _snapshot: &WidgetSnapshot,
        targets: &[WidgetPushTarget],
    ) -> Result<PushDeliveryReport, String> {
        Ok(PushDeliveryReport {
            attempted: targets.len(),
            delivered: 0,
            skipped_no_targets: targets.is_empty(),
            warning: Some("link relay disabled; snapshot cached locally".into()),
        })
    }
}
