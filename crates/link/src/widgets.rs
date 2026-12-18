//! Engine-side encrypted widget snapshot mailbox client and Apple WidgetKit push budget (T-822).
//!
//! ## Engine lane entrypoint
//! Call [`put_snapshot`] whenever a `WidgetSnapshot` JSON (or `"specs"` index JSON) is freshly rendered:
//! ```rust,ignore
//! let report = link::widgets::put_snapshot(&widget_id, snapshot_json_bytes).await?;
//! ```
//! It encrypts `bytes` end-to-end per paired device using the existing X25519 pairing keys,
//! uploads the ciphertext to `<relay>/widgets/v1/mailbox/{device_id}/{widget_id}` (always keeping
//! the latest snapshot), and sends a budget-aware `apns-push-type: widgets` push over the relay
//! uplink (coalescing rapid bursts and dropping pushes once Apple's budget is exceeded).
//!
//! ## Wire & crypto contract (shared with `crates/relay/src/widgets.rs`, `WidgetMailboxClient.swift`, and `WidgetMailboxCrypto.swift`)
//! 1. Shared secret: `dh = X25519(engine_priv, device_pub) == X25519(device_priv, engine_pub)`
//!    (all-zero `dh` rejected).
//! 2. HKDF-SHA256 with `salt = "theuth-widget-v1"` and `ikm = dh`:
//!    - `enc_key    = HKDF(salt, dh, "theuth/widget-mailbox/v1")`      (32 B; engine & device only)
//!    - `auth_token = HKDF(salt, dh, "theuth/widget-mailbox-auth/v1")` (32 B; `Authorization: Bearer <b64url>`)
//! 3. Relay routing headers & path:
//!    - Path: `/widgets/v1/mailbox/{device_id}/{widget_id}` (`device_id = b64url(device_pub)[..8]`)
//!    - Headers: `Authorization: Bearer <b64url(auth_token)>`, `X-Theuth-Engine: <b64url(engine_pub)>`
//! 4. AEAD encryption (RFC 8439 ChaCha20-Poly1305, 1-to-1 with Swift `CryptoKit.ChaChaPoly`):
//!    - `aad  = widget_id.as_bytes()` (`"specs"` for the synced `[WidgetSpec]` index)
//!    - `blob = 0x01 || nonce[12] || ciphertext || tag[16]`

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::Duration;

use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use kameo::actor::ActorRef;
use snow::params::DHChoice;
use snow::resolvers::{CryptoResolver, DefaultResolver};
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::LinkActor;
use crate::claim::https_origin;
use crate::devices::device_id as derive_device_id;
use crate::identity::{b64, hkdf_sha256_32, public_of};
use crate::types::LINK_ACTOR;

/// Ciphertext wire format version byte.
pub const SNAPSHOT_CIPHER_VERSION: u8 = 0x01;
/// IETF ChaCha20-Poly1305 nonce length (matches Swift `CryptoKit.ChaChaPoly.Nonce`).
pub const NONCE_LEN: usize = 12;
/// Poly1305 authentication tag length.
pub const TAG_LEN: usize = 16;
/// Framing overhead (`version[1] + nonce[12] + tag[16]`).
pub const CIPHER_OVERHEAD: usize = 1 + NONCE_LEN + TAG_LEN;
/// Maximum ciphertext length accepted by the relay (64 KiB).
pub const MAX_SNAPSHOT_BYTES: usize = 65_536;
/// Maximum plaintext snapshot size (`MAX_SNAPSHOT_BYTES - CIPHER_OVERHEAD`).
pub const MAX_PLAINTEXT_BYTES: usize = MAX_SNAPSHOT_BYTES - CIPHER_OVERHEAD;
/// Maximum `widget_id` length in bytes.
pub const MAX_WIDGET_ID_LEN: usize = 64;

/// HKDF-SHA256 salt shared with `WidgetMailboxCrypto.swift`.
pub const HKDF_SALT: &[u8] = b"theuth-widget-v1";
/// HKDF info for the 32-byte ChaCha20-Poly1305 snapshot encryption key.
pub const HKDF_INFO_ENC: &[u8] = b"theuth/widget-mailbox/v1";
/// HKDF info for the 32-byte mailbox bearer auth token.
pub const HKDF_INFO_AUTH: &[u8] = b"theuth/widget-mailbox-auth/v1";
/// Request header carrying the 43-char base64url engine public key (`Engine.id`).
pub const HDR_ENGINE: &str = "x-theuth-engine";
/// HTTP response header carrying relay write timestamp (Unix ms).
pub const HDR_UPDATED_MS: &str = "x-theuth-updated-ms";

/// Default per-device WidgetKit push coalescing window (seconds).
pub const DEFAULT_COALESCE_SECS: u64 = 60;
/// Default per-device WidgetKit push hourly burst ceiling.
pub const DEFAULT_MAX_PER_HOUR: usize = 6;
/// Default per-device WidgetKit push rolling 24h budget (middle of Apple's ~40–70/day budget).
pub const DEFAULT_MAX_PER_DAY: usize = 48;

const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(24 * 3600);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// Errors returned by widget snapshot encryption, mailbox HTTP calls, or `put_snapshot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WidgetMailboxError {
    /// `widget_id` is empty, `.`/`..`, > 64 chars, or contains invalid characters.
    InvalidWidgetId(String),
    /// Snapshot plaintext exceeds [`MAX_PLAINTEXT_BYTES`].
    SnapshotTooLarge {
        /// Plaintext byte length supplied.
        len: usize,
        /// Maximum allowed plaintext byte length.
        max: usize,
    },
    /// X25519 key agreement produced a low-order (all-zero) shared secret.
    InvalidPairingKey,
    /// AEAD encryption or decryption failed (corrupt, wrong key, or wrong AAD).
    CryptoFailed(&'static str),
    /// The `link` actor is not running in this process.
    LinkUnavailable,
    /// Relay HTTP transport or non-2xx error.
    RelayHttp(String),
}

impl fmt::Display for WidgetMailboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWidgetId(id) => write!(f, "invalid widget_id {id:?}"),
            Self::SnapshotTooLarge { len, max } => {
                write!(
                    f,
                    "widget snapshot ({len} bytes) exceeds maximum ({max} bytes)"
                )
            }
            Self::InvalidPairingKey => f.write_str("invalid X25519 pairing key"),
            Self::CryptoFailed(msg) => write!(f, "widget snapshot crypto failed: {msg}"),
            Self::LinkUnavailable => f.write_str("link actor is not running"),
            Self::RelayHttp(msg) => write!(f, "relay widget mailbox error: {msg}"),
        }
    }
}

impl std::error::Error for WidgetMailboxError {}

/// Outcome of [`put_snapshot`] across all eligible paired devices.
#[derive(Clone, Debug, Default, PartialEq, Eq, kameo::Reply)]
pub struct PutSnapshotReport {
    /// Paired devices whose encrypted relay mailbox received the latest snapshot.
    pub uploaded: usize,
    /// WidgetKit APNs pushes (`apns-push-type: widgets`) dispatched immediately.
    pub pushed: usize,
    /// WidgetKit pushes coalesced into the trailing window (latest snapshot already uploaded).
    pub coalesced: usize,
    /// WidgetKit pushes dropped because Apple's rolling budget was exceeded (latest snapshot kept in mailbox).
    pub budget_dropped: usize,
    /// Paired devices whose mailbox upload failed (e.g. relay unreachable).
    pub upload_failed: usize,
}

/// Actor message on [`LinkActor`]: encrypt and upload `bytes` to each paired device's relay
/// mailbox, then dispatch a budget-aware WidgetKit push.
#[derive(Clone, Debug)]
pub struct PutWidgetSnapshot {
    /// Widget identifier (e.g. `w_<ulid>` or `"specs"`), `[A-Za-z0-9._-]{1,64}`.
    pub widget_id: String,
    /// Plaintext `WidgetSnapshot` JSON bytes.
    pub bytes: Vec<u8>,
}

/// Actor message on [`LinkActor`]: delete `widget_id`'s encrypted snapshot from every paired
/// device's relay mailbox.
#[derive(Clone, Debug)]
pub struct DeleteWidgetSnapshot {
    /// Widget identifier to delete.
    pub widget_id: String,
}

/// Internal actor message fired when a device's trailing coalesce window expires.
#[derive(Clone, Debug)]
pub(crate) struct FlushWidgetPush {
    pub device_id: String,
}

/// Validate `widget_id`: `1..=64` ASCII chars in `[A-Za-z0-9._-]`, not `.` or `..`.
pub fn is_valid_widget_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_WIDGET_ID_LEN
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn x25519_dh(
    local_priv: &[u8; 32],
    remote_pub: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, WidgetMailboxError> {
    let mut dh = DefaultResolver
        .resolve_dh(&DHChoice::Curve25519)
        .expect("snow default resolver provides Curve25519");
    dh.set(local_priv);
    let mut out = Zeroizing::new([0u8; 32]);
    dh.dh(remote_pub, out.as_mut())
        .map_err(|_| WidgetMailboxError::InvalidPairingKey)?;
    if out.iter().all(|&b| b == 0) {
        return Err(WidgetMailboxError::InvalidPairingKey);
    }
    Ok(out)
}

/// Per-(engine, device) derived mailbox routing IDs, bearer auth token, and AEAD encryption key.
#[derive(Clone)]
pub struct MailboxKeys {
    /// 43-char `base64url_nopad(engine_pub)` sent in `X-Theuth-Engine`.
    pub engine_id: String,
    /// 8-char `base64url_nopad(device_pub)[..8]` used as `{device_id}` path segment.
    pub device_id: String,
    /// 32-byte mailbox bearer auth token (`Authorization: Bearer <b64url(auth_token)>`).
    pub auth_token: Zeroizing<[u8; 32]>,
    /// 32-byte ChaCha20-Poly1305 encryption key (never sent to the relay).
    pub enc_key: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for MailboxKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailboxKeys")
            .field("engine_id", &self.engine_id)
            .field("device_id", &self.device_id)
            .field("auth_token", &"<redacted>")
            .field("enc_key", &"<redacted>")
            .finish()
    }
}

impl MailboxKeys {
    fn from_dh(dh: &[u8; 32], engine_pub: &[u8; 32], device_pub: &[u8; 32]) -> Self {
        let enc_key = hkdf_sha256_32(HKDF_SALT, dh, HKDF_INFO_ENC);
        let auth_token = hkdf_sha256_32(HKDF_SALT, dh, HKDF_INFO_AUTH);
        Self {
            engine_id: b64(engine_pub),
            device_id: derive_device_id(device_pub),
            auth_token,
            enc_key,
        }
    }

    /// Derive mailbox keys on the engine from `(engine_priv, device_pub)`.
    pub fn derive_engine(
        engine_priv: &[u8; 32],
        device_pub: &[u8; 32],
    ) -> Result<Self, WidgetMailboxError> {
        let engine_pub = public_of(engine_priv);
        let dh = x25519_dh(engine_priv, device_pub)?;
        Ok(Self::from_dh(&dh, &engine_pub, device_pub))
    }

    /// Derive identical mailbox keys on the paired device from `(device_priv, engine_pub)`.
    pub fn derive_device(
        device_priv: &[u8; 32],
        engine_pub: &[u8; 32],
    ) -> Result<Self, WidgetMailboxError> {
        let device_pub = public_of(device_priv);
        let dh = x25519_dh(device_priv, engine_pub)?;
        Ok(Self::from_dh(&dh, engine_pub, &device_pub))
    }

    /// Base64url (no pad) bearer token sent in `Authorization: Bearer ...`.
    pub fn auth_token_b64(&self) -> String {
        b64(self.auth_token.as_slice())
    }

    /// Encrypt `plaintext` for `widget_id` into `0x01 || nonce[12] || ciphertext || tag[16]`
    /// with `aad = widget_id.as_bytes()` (matches `WidgetMailboxCrypto.sealBinary`).
    pub fn seal(&self, widget_id: &str, plaintext: &[u8]) -> Result<Vec<u8>, WidgetMailboxError> {
        if !is_valid_widget_id(widget_id) {
            return Err(WidgetMailboxError::InvalidWidgetId(widget_id.to_owned()));
        }
        if plaintext.len() > MAX_PLAINTEXT_BYTES {
            return Err(WidgetMailboxError::SnapshotTooLarge {
                len: plaintext.len(),
                max: MAX_PLAINTEXT_BYTES,
            });
        }
        let nonce: [u8; NONCE_LEN] = rand::random();
        self.seal_with_nonce(widget_id, plaintext, &nonce)
    }

    /// Deterministic seal with caller-supplied nonce (for cross-language CryptoKit test vectors).
    pub fn seal_with_nonce(
        &self,
        widget_id: &str,
        plaintext: &[u8],
        nonce: &[u8; NONCE_LEN],
    ) -> Result<Vec<u8>, WidgetMailboxError> {
        if !is_valid_widget_id(widget_id) {
            return Err(WidgetMailboxError::InvalidWidgetId(widget_id.to_owned()));
        }
        if plaintext.len() > MAX_PLAINTEXT_BYTES {
            return Err(WidgetMailboxError::SnapshotTooLarge {
                len: plaintext.len(),
                max: MAX_PLAINTEXT_BYTES,
            });
        }
        let cipher = ChaCha20Poly1305::new((&*self.enc_key).into());
        let ct = cipher
            .encrypt(
                nonce.into(),
                Payload {
                    msg: plaintext,
                    aad: widget_id.as_bytes(),
                },
            )
            .map_err(|_| WidgetMailboxError::CryptoFailed("aead encrypt"))?;
        let mut out = Vec::with_capacity(1 + NONCE_LEN + ct.len());
        out.push(SNAPSHOT_CIPHER_VERSION);
        out.extend_from_slice(nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Decrypt and authenticate a mailbox ciphertext blob for `widget_id`.
    pub fn open(&self, widget_id: &str, blob: &[u8]) -> Result<Vec<u8>, WidgetMailboxError> {
        if !is_valid_widget_id(widget_id) {
            return Err(WidgetMailboxError::InvalidWidgetId(widget_id.to_owned()));
        }
        if blob.len() < CIPHER_OVERHEAD {
            return Err(WidgetMailboxError::CryptoFailed("ciphertext too short"));
        }
        if blob[0] != SNAPSHOT_CIPHER_VERSION {
            return Err(WidgetMailboxError::CryptoFailed(
                "unsupported cipher version",
            ));
        }
        let nonce: [u8; NONCE_LEN] = blob[1..1 + NONCE_LEN].try_into().expect("checked length");
        let ct = &blob[1 + NONCE_LEN..];
        let cipher = ChaCha20Poly1305::new((&*self.enc_key).into());
        cipher
            .decrypt(
                (&nonce).into(),
                Payload {
                    msg: ct,
                    aad: widget_id.as_bytes(),
                },
            )
            .map_err(|_| WidgetMailboxError::CryptoFailed("authentication failed"))
    }
}

/// Result of fetching a single encrypted widget snapshot from the relay mailbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchSnapshot {
    /// Snapshot existed and decrypted cleanly.
    Snapshot {
        /// Decrypted plaintext `WidgetSnapshot` bytes.
        plaintext: Vec<u8>,
        /// Strong ETag returned by the relay.
        etag: String,
        /// Unix ms timestamp when stored on the relay.
        updated_ms: u64,
    },
    /// `If-None-Match` matched the latest snapshot on the relay (`304 Not Modified`).
    NotModified,
    /// Mailbox or widget snapshot does not exist or expired (`404 Not Found`).
    NotFound,
}

/// Direct HTTP client for the relay's `/widgets/v1/mailbox` encrypted snapshot mailbox.
#[derive(Clone)]
pub struct WidgetMailboxClient {
    origin: String,
    http: reqwest::Client,
}

impl WidgetMailboxClient {
    /// Build a client targeting `relay_url` (`wss://relay.theuth.io`, `https://...`, or `ws://127.0.0.1:8787`).
    pub fn new(relay_url: &str) -> Result<Self, WidgetMailboxError> {
        let origin = https_origin(relay_url);
        let http = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| WidgetMailboxError::RelayHttp(format!("http client: {e}")))?;
        Ok(Self { origin, http })
    }

    /// Encrypt `plaintext` with `keys` and upload to `PUT /widgets/v1/mailbox/{device_id}/{widget_id}`.
    /// Returns the relay's `ETag` header value.
    pub async fn put_encrypted(
        &self,
        keys: &MailboxKeys,
        widget_id: &str,
        plaintext: &[u8],
    ) -> Result<String, WidgetMailboxError> {
        let ciphertext = keys.seal(widget_id, plaintext)?;
        let url = format!(
            "{}/widgets/v1/mailbox/{}/{}",
            self.origin, keys.device_id, widget_id
        );
        let res = self
            .http
            .put(&url)
            .header("authorization", format!("Bearer {}", keys.auth_token_b64()))
            .header(HDR_ENGINE, &keys.engine_id)
            .header("content-type", "application/octet-stream")
            .body(ciphertext)
            .send()
            .await
            .map_err(|e| WidgetMailboxError::RelayHttp(e.without_url().to_string()))?;
        let status = res.status();
        if !status.is_success() {
            return Err(WidgetMailboxError::RelayHttp(format!(
                "PUT /widgets/v1/mailbox/{}/{widget_id} returned HTTP {}",
                keys.device_id,
                status.as_u16()
            )));
        }
        let etag = res
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim_matches('"')
            .to_owned();
        Ok(etag)
    }

    /// Delete `widget_id` from `{device_id}`'s mailbox (`DELETE /widgets/v1/mailbox/{device_id}/{widget_id}`).
    pub async fn delete(
        &self,
        keys: &MailboxKeys,
        widget_id: &str,
    ) -> Result<(), WidgetMailboxError> {
        if !is_valid_widget_id(widget_id) {
            return Err(WidgetMailboxError::InvalidWidgetId(widget_id.to_owned()));
        }
        let url = format!(
            "{}/widgets/v1/mailbox/{}/{}",
            self.origin, keys.device_id, widget_id
        );
        let res = self
            .http
            .delete(&url)
            .header("authorization", format!("Bearer {}", keys.auth_token_b64()))
            .header(HDR_ENGINE, &keys.engine_id)
            .send()
            .await
            .map_err(|e| WidgetMailboxError::RelayHttp(e.without_url().to_string()))?;
        let status = res.status();
        if !status.is_success() {
            return Err(WidgetMailboxError::RelayHttp(format!(
                "DELETE /widgets/v1/mailbox/{}/{widget_id} returned HTTP {}",
                keys.device_id,
                status.as_u16()
            )));
        }
        Ok(())
    }

    /// Fetch and decrypt `GET /widgets/v1/mailbox/{device_id}/{widget_id}` using `keys`.
    pub async fn get_and_decrypt(
        &self,
        keys: &MailboxKeys,
        widget_id: &str,
        if_none_match: Option<&str>,
    ) -> Result<FetchSnapshot, WidgetMailboxError> {
        if !is_valid_widget_id(widget_id) {
            return Err(WidgetMailboxError::InvalidWidgetId(widget_id.to_owned()));
        }
        let url = format!(
            "{}/widgets/v1/mailbox/{}/{}",
            self.origin, keys.device_id, widget_id
        );
        let mut req = self
            .http
            .get(&url)
            .header("authorization", format!("Bearer {}", keys.auth_token_b64()))
            .header(HDR_ENGINE, &keys.engine_id);
        if let Some(inm) = if_none_match {
            req = req.header("if-none-match", inm);
        }
        let res = req
            .send()
            .await
            .map_err(|e| WidgetMailboxError::RelayHttp(e.without_url().to_string()))?;
        match res.status().as_u16() {
            404 => Ok(FetchSnapshot::NotFound),
            304 => Ok(FetchSnapshot::NotModified),
            200 => {
                let etag = res
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .trim_matches('"')
                    .to_owned();
                let updated_ms = res
                    .headers()
                    .get(HDR_UPDATED_MS)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let blob = res
                    .bytes()
                    .await
                    .map_err(|e| WidgetMailboxError::RelayHttp(e.to_string()))?;
                let plaintext = keys.open(widget_id, &blob)?;
                Ok(FetchSnapshot::Snapshot {
                    plaintext,
                    etag,
                    updated_ms,
                })
            }
            code => Err(WidgetMailboxError::RelayHttp(format!(
                "GET /widgets/v1/mailbox/{}/{widget_id} returned HTTP {code}",
                keys.device_id
            ))),
        }
    }
}

/// Decision made by [`WidgetPushBudget`] after a snapshot has been uploaded to the relay mailbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushDecision {
    /// Send a WidgetKit push frame now.
    SendNow,
    /// A push was recently sent; arm ONE trailing flush timer for `delay` to coalesce updates.
    CoalesceAfter(Duration),
    /// A trailing flush timer is already armed for this device; latest snapshot is already in mailbox.
    Coalesced,
    /// Apple's rolling hourly or daily WidgetKit budget is exhausted; drop the push (snapshot stays in mailbox).
    BudgetExceeded,
}

#[derive(Debug, Default)]
struct DeviceWidgetBudget {
    sent: VecDeque<Instant>,
    last_sent: Option<Instant>,
    pending_coalesce: bool,
}

/// Per-device Apple WidgetKit push budget and trailing-edge coalescer held on [`LinkActor`].
#[derive(Debug)]
pub struct WidgetPushBudget {
    coalesce_window: Duration,
    max_per_hour: usize,
    max_per_day: usize,
    devices: HashMap<String, DeviceWidgetBudget>,
}

impl Default for WidgetPushBudget {
    fn default() -> Self {
        Self::new(
            Duration::from_secs(DEFAULT_COALESCE_SECS),
            DEFAULT_MAX_PER_HOUR,
            DEFAULT_MAX_PER_DAY,
        )
    }
}

impl WidgetPushBudget {
    /// Construct a WidgetKit push budget with explicit coalesce window, hourly cap, and daily cap.
    pub fn new(coalesce_window: Duration, max_per_hour: usize, max_per_day: usize) -> Self {
        Self {
            coalesce_window,
            max_per_hour,
            max_per_day,
            devices: HashMap::new(),
        }
    }

    fn prune(st: &mut DeviceWidgetBudget, now: Instant) {
        while let Some(&oldest) = st.sent.front() {
            if now.saturating_duration_since(oldest) >= DAY {
                st.sent.pop_front();
            } else {
                break;
            }
        }
    }

    fn budget_available(
        st: &DeviceWidgetBudget,
        max_per_hour: usize,
        max_per_day: usize,
        now: Instant,
    ) -> bool {
        if st.sent.len() >= max_per_day {
            return false;
        }
        let in_last_hour = st
            .sent
            .iter()
            .rev()
            .take_while(|&&at| now.saturating_duration_since(at) < HOUR)
            .count();
        in_last_hour < max_per_hour
    }

    /// Decide whether to push immediately, coalesce, or drop for `device_id` at `now`.
    pub fn decide(&mut self, device_id: &str, now: Instant) -> PushDecision {
        let max_per_hour = self.max_per_hour;
        let max_per_day = self.max_per_day;
        let coalesce_window = self.coalesce_window;
        let st = self.devices.entry(device_id.to_owned()).or_default();
        Self::prune(st, now);

        if !Self::budget_available(st, max_per_hour, max_per_day, now) {
            return PushDecision::BudgetExceeded;
        }

        if let Some(last) = st.last_sent
            && !coalesce_window.is_zero()
        {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < coalesce_window {
                if st.pending_coalesce {
                    return PushDecision::Coalesced;
                }
                st.pending_coalesce = true;
                return PushDecision::CoalesceAfter(coalesce_window - elapsed);
            }
        }

        st.sent.push_back(now);
        st.last_sent = Some(now);
        st.pending_coalesce = false;
        PushDecision::SendNow
    }

    /// Flush a previously coalesced trailing push for `device_id` at `now`.
    /// Returns `true` if a push should be sent now, `false` if budget is now exhausted or nothing was pending.
    pub fn flush(&mut self, device_id: &str, now: Instant) -> bool {
        let max_per_hour = self.max_per_hour;
        let max_per_day = self.max_per_day;
        let Some(st) = self.devices.get_mut(device_id) else {
            return false;
        };
        if !st.pending_coalesce {
            return false;
        }
        st.pending_coalesce = false;
        Self::prune(st, now);
        if !Self::budget_available(st, max_per_hour, max_per_day, now) {
            return false;
        }
        st.sent.push_back(now);
        st.last_sent = Some(now);
        true
    }

    /// Clear budget state for a revoked or deleted device.
    pub fn remove(&mut self, device_id: &str) {
        self.devices.remove(device_id);
    }
}

/// Primary engine client API (T-822): encrypt `bytes` (a `WidgetSnapshot` JSON or `"specs"` index
/// JSON) per paired device, store the latest encrypted snapshot in each device's relay mailbox,
/// and send a budget-aware WidgetKit push (`apns-push-type: widgets`, topic `<bundle id>.push-type.widgets`).
///
/// Looks up the running [`LINK_ACTOR`] in the global actor registry.
pub async fn put_snapshot(
    widget_id: impl Into<String>,
    bytes: impl Into<Vec<u8>>,
) -> Result<PutSnapshotReport, WidgetMailboxError> {
    let actor = ActorRef::<LinkActor>::lookup(LINK_ACTOR)
        .ok()
        .flatten()
        .ok_or(WidgetMailboxError::LinkUnavailable)?;
    put_snapshot_via(&actor, widget_id, bytes).await
}

/// Same as [`put_snapshot`], targeting an explicit [`ActorRef<LinkActor>`].
pub async fn put_snapshot_via(
    actor: &ActorRef<LinkActor>,
    widget_id: impl Into<String>,
    bytes: impl Into<Vec<u8>>,
) -> Result<PutSnapshotReport, WidgetMailboxError> {
    actor
        .ask(PutWidgetSnapshot {
            widget_id: widget_id.into(),
            bytes: bytes.into(),
        })
        .await
        .map_err(|e| match e {
            kameo::error::SendError::HandlerError(err) => err,
            other => WidgetMailboxError::RelayHttp(other.to_string()),
        })
}

/// Delete `widget_id`'s encrypted snapshot from every paired device's relay mailbox.
pub async fn delete_snapshot(widget_id: impl Into<String>) -> Result<usize, WidgetMailboxError> {
    let actor = ActorRef::<LinkActor>::lookup(LINK_ACTOR)
        .ok()
        .flatten()
        .ok_or(WidgetMailboxError::LinkUnavailable)?;
    delete_snapshot_via(&actor, widget_id).await
}

/// Same as [`delete_snapshot`], targeting an explicit [`ActorRef<LinkActor>`].
pub async fn delete_snapshot_via(
    actor: &ActorRef<LinkActor>,
    widget_id: impl Into<String>,
) -> Result<usize, WidgetMailboxError> {
    actor
        .ask(DeleteWidgetSnapshot {
            widget_id: widget_id.into(),
        })
        .await
        .map_err(|e| match e {
            kameo::error::SendError::HandlerError(err) => err,
            other => WidgetMailboxError::RelayHttp(other.to_string()),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;

    #[test]
    fn matches_apple_swift_cryptokit_test_vector() {
        // Pinned byte-for-byte against Apple CryptoKit (`WidgetMailboxCrypto.swift`):
        // engine_priv = [0x11; 32], device_priv = [0x22; 32], nonce = [0x33; 12]
        let eng = Identity::from_private([0x11; 32]);
        let dev = Identity::from_private([0x22; 32]);
        let eng_keys = MailboxKeys::derive_engine(&eng.private, &dev.public).unwrap();
        let dev_keys = MailboxKeys::derive_device(&dev.private, &eng.public).unwrap();

        assert_eq!(
            eng_keys.engine_id,
            "e06Qm75__kTEZaIgA31gjuNYl9Me-XLwf3SJLLD3PxM"
        );
        assert_eq!(
            b64(&dev.public),
            "D6poTtKIZ7l_Smot7l34zpdOdrcBjj8iocTPJnhXDyA"
        );
        assert_eq!(eng_keys.device_id, "D6poTtKI");
        assert_eq!(
            b64(eng_keys.enc_key.as_slice()),
            "XZ6rR9PdyHPlOJTpWDlNHX1eQzPArRI0Aacs4a2e1PI"
        );
        assert_eq!(
            eng_keys.auth_token_b64(),
            "mLn97cVGX9l5MCcL6whuo-5VwTbjUt-OaWyaW0zXwXQ"
        );
        assert_eq!(eng_keys.engine_id, dev_keys.engine_id);
        assert_eq!(eng_keys.device_id, dev_keys.device_id);
        assert_eq!(eng_keys.enc_key.as_slice(), dev_keys.enc_key.as_slice());
        assert_eq!(
            eng_keys.auth_token.as_slice(),
            dev_keys.auth_token.as_slice()
        );

        let widget_id = "w_01JTESTVECTOR";
        let plaintext = br#"{"widget_id":"w_01JTESTVECTOR","rev":1}"#;
        let blob = eng_keys
            .seal_with_nonce(widget_id, plaintext, &[0x33; NONCE_LEN])
            .unwrap();
        assert_eq!(
            hex::encode(&blob),
            "0133333333333333333333333338b73a29f9e10a2833fd39fce5850594c0bc665e0430996d044943bf815972fd57565e6de79cf8b992bed67bcf5a2db4e30e6145ad06dd"
        );
        assert_eq!(dev_keys.open(widget_id, &blob).unwrap(), plaintext);
    }

    #[test]
    fn key_derivation_is_symmetric_and_aead_binds_widget_id() {
        let engine = Identity::from_private([0x11; 32]);
        let device = Identity::from_private([0x22; 32]);
        let other = Identity::from_private([0x33; 32]);

        let eng_keys = MailboxKeys::derive_engine(&engine.private, &device.public).unwrap();
        let dev_keys = MailboxKeys::derive_device(&device.private, &engine.public).unwrap();
        let other_keys = MailboxKeys::derive_engine(&engine.private, &other.public).unwrap();

        assert_ne!(eng_keys.device_id, other_keys.device_id);
        assert_ne!(eng_keys.enc_key.as_slice(), other_keys.enc_key.as_slice());
        assert_ne!(
            eng_keys.auth_token.as_slice(),
            other_keys.auth_token.as_slice()
        );

        let plaintext = br#"{"widget_id":"w_01JTEST","rev":3,"data":{"passRate":98}}"#;
        let blob = eng_keys.seal("w_01JTEST", plaintext).unwrap();
        assert_eq!(blob[0], SNAPSHOT_CIPHER_VERSION);
        assert_eq!(blob.len(), plaintext.len() + CIPHER_OVERHEAD);
        assert!(!blob.windows(8).any(|w| w == b"passRate"));

        assert_eq!(dev_keys.open("w_01JTEST", &blob).unwrap(), plaintext);
        assert!(dev_keys.open("w_01OTHER", &blob).is_err());
        assert!(other_keys.open("w_01JTEST", &blob).is_err());

        let mut tampered = blob.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(dev_keys.open("w_01JTEST", &tampered).is_err());
    }

    #[test]
    fn rejects_invalid_widget_id_and_oversize_snapshot() {
        let engine = Identity::from_private([0x11; 32]);
        let device = Identity::from_private([0x22; 32]);
        let keys = MailboxKeys::derive_engine(&engine.private, &device.public).unwrap();

        for bad in ["", ".", "..", "../evil", "a/b"] {
            assert!(matches!(
                keys.seal(bad, b"{}"),
                Err(WidgetMailboxError::InvalidWidgetId(_))
            ));
        }
        assert!(matches!(
            keys.seal("w_ok", &vec![b'a'; MAX_PLAINTEXT_BYTES + 1]),
            Err(WidgetMailboxError::SnapshotTooLarge { .. })
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn widget_push_budget_coalesces_bursts_and_drops_when_exceeded() {
        let mut budget = WidgetPushBudget::new(Duration::from_secs(60), 2, 3);
        let t0 = Instant::now();

        assert_eq!(budget.decide("dev1", t0), PushDecision::SendNow);
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(
            budget.decide("dev1", Instant::now()),
            PushDecision::CoalesceAfter(Duration::from_secs(50))
        );
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(
            budget.decide("dev1", Instant::now()),
            PushDecision::Coalesced
        );

        tokio::time::advance(Duration::from_secs(40)).await;
        assert!(budget.flush("dev1", Instant::now()));

        tokio::time::advance(Duration::from_secs(120)).await;
        assert_eq!(
            budget.decide("dev1", Instant::now()),
            PushDecision::BudgetExceeded
        );
        assert_eq!(budget.decide("dev2", Instant::now()), PushDecision::SendNow);

        tokio::time::advance(Duration::from_secs(3600)).await;
        assert_eq!(budget.decide("dev1", Instant::now()), PushDecision::SendNow);

        tokio::time::advance(Duration::from_secs(3600)).await;
        assert_eq!(
            budget.decide("dev1", Instant::now()),
            PushDecision::BudgetExceeded
        );

        tokio::time::advance(Duration::from_secs(24 * 3600)).await;
        assert_eq!(budget.decide("dev1", Instant::now()), PushDecision::SendNow);
    }

    #[tokio::test]
    async fn end_to_end_put_snapshot_encrypts_fetches_coalesces_respects_budget_and_push_gone() {
        use std::collections::{HashMap as StdMap, HashSet};
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Mutex as StdMutex};

        use kameo::actor::Spawn;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::sync::mpsc;
        use tokio_tungstenite::tungstenite::Message;

        use crate::devices::{PushReg, Row, device_id};
        use crate::mesh_uplink::testing::ctx as test_ctx;
        use crate::push::{
            EVENT_WIDGET_RELOAD, FAMILY_APNS, FLAG_APNS_SANDBOX, PushRateLimiter, widget_push_tag,
        };
        use crate::state::UplinkHandle;
        use crate::types::{PushGone, SetWidgetPush, WidgetPushRegistration};
        use crate::uplink::{CAP_PUSH, OP_PUSH, parse};

        type MockKey = (String, String, String, String);
        type MockVal = (String, Vec<u8>);

        #[derive(Default)]
        struct MockMailbox {
            /// `(engine_id, device_id, auth_hdr, widget_id) -> (etag, raw_ciphertext)`
            entries: StdMap<MockKey, MockVal>,
            put_count: usize,
            delete_count: usize,
        }

        let store = Arc::new(StdMutex::new(MockMailbox::default()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let store_srv = store.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let store = store_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 131_072];
                    let mut total = 0usize;
                    let header_end;
                    loop {
                        let Ok(n) = sock.read(&mut buf[total..]).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        total += n;
                        if let Some(pos) = buf[..total].windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let hdr_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = hdr_str.lines();
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");
                    let mut content_len = 0usize;
                    let mut engine_hdr = String::new();
                    let mut auth_hdr = String::new();
                    let mut inm_hdr = String::new();
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            } else if k.eq_ignore_ascii_case(HDR_ENGINE) {
                                engine_hdr = v.trim().to_owned();
                            } else if k.eq_ignore_ascii_case("authorization") {
                                auth_hdr = v.trim().to_owned();
                            } else if k.eq_ignore_ascii_case("if-none-match") {
                                inm_hdr = v.trim().trim_matches('"').to_owned();
                            }
                        }
                    }
                    while total < header_end + content_len {
                        let Ok(n) = sock.read(&mut buf[total..]).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        total += n;
                    }
                    let body = buf[header_end..header_end + content_len].to_vec();
                    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
                    if segs.len() == 5
                        && segs[0] == "widgets"
                        && segs[1] == "v1"
                        && segs[2] == "mailbox"
                    {
                        let dev = segs[3].to_owned();
                        let wid = segs[4].to_owned();
                        let key = (engine_hdr, dev, auth_hdr, wid);
                        match method {
                            "PUT" => {
                                let etag = {
                                    let mut g = store.lock().unwrap();
                                    g.put_count += 1;
                                    let etag = format!("etag{}", g.put_count);
                                    g.entries.insert(key, (etag.clone(), body));
                                    etag
                                };
                                let resp = format!(
                                    "HTTP/1.1 204 No Content\r\nETag: \"{etag}\"\r\nContent-Length: 0\r\n\r\n"
                                );
                                let _ = sock.write_all(resp.as_bytes()).await;
                                return;
                            }
                            "GET" => {
                                let found = store.lock().unwrap().entries.get(&key).cloned();
                                if let Some((etag, ct)) = found {
                                    if !inm_hdr.is_empty() && inm_hdr == etag {
                                        let resp = format!(
                                            "HTTP/1.1 304 Not Modified\r\nETag: \"{etag}\"\r\nContent-Length: 0\r\n\r\n"
                                        );
                                        let _ = sock.write_all(resp.as_bytes()).await;
                                        return;
                                    }
                                    let head = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nETag: \"{etag}\"\r\n{HDR_UPDATED_MS}: 1765925000000\r\nContent-Length: {}\r\n\r\n",
                                        ct.len()
                                    );
                                    let _ = sock.write_all(head.as_bytes()).await;
                                    let _ = sock.write_all(&ct).await;
                                    return;
                                }
                            }
                            "DELETE" => {
                                {
                                    let mut g = store.lock().unwrap();
                                    g.delete_count += 1;
                                    g.entries.remove(&key);
                                }
                                let _ = sock
                                    .write_all(
                                        b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n",
                                    )
                                    .await;
                                return;
                            }
                            _ => {}
                        }
                    }
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                        .await;
                });
            }
        });

        let eng = Identity::from_private([0x11; 32]);
        let dev = Identity::from_private([0x22; 32]);
        let dev_id = device_id(&dev.public);
        let relay_ws = format!("ws://{addr}");
        let ctx = test_ctx(&relay_ws, Some(eng.clone()), None);
        ctx.lock().devices.insert(Row {
            id: dev_id.clone(),
            key: dev.public,
            name: "Sky iPhone".into(),
            platform: "ios".into(),
            paired_at_ms: 1,
            last_seen_ms: 0,
            revoked_ms: None,
            push: Some(PushReg {
                family: FAMILY_APNS,
                token: "cc".repeat(32),
                app: "io.theuth.ios".into(),
                flags: FLAG_APNS_SANDBOX,
                keys: None,
                via: eng.id.clone(),
                at_ms: 1,
                turns: true,
            }),
            widget_push: None,
            mlkem_pub: None,
            v2_confirmed_ms: None,
            mldsa_pub: None,
            v3_confirmed_ms: None,
        });
        let (out_tx, mut out_rx) = mpsc::channel(32);
        ctx.lock().uplink = Some(UplinkHandle {
            out: out_tx,
            caps: CAP_PUSH,
            relay_url: relay_ws.clone(),
            warned_no_push: Arc::new(AtomicBool::new(false)),
        });

        let dir = tempfile::tempdir().unwrap();
        let actor = crate::LinkActor::spawn(crate::LinkActor {
            ctx: ctx.clone(),
            config_path: dir.path().join("config.yaml"),
            uplink: None,
            pair_timer: None,
            follower: mesh::lease::Follower::default(),
            mesh: None,
            mesh_loading: false,
            mesh_ready: true,
            pushed: HashSet::new(),
            push_seeded: false,
            push_buckets: PushRateLimiter::default(),
            widget_push_budget: WidgetPushBudget::new(Duration::from_millis(80), 2, 2),
        });
        ctx.set_actor(actor.clone());

        // 1. Register dev-build (sandbox: true) widget push token using the iOS bridge shape.
        let wtok = "ab".repeat(48);
        let state = actor
            .ask(SetWidgetPush {
                key: dev.public,
                reg: Some(WidgetPushRegistration {
                    token: wtok.to_uppercase(),
                    app: String::new(),
                    topic: Some("io.theuth.ios.push-type.widgets".into()),
                    sandbox: true,
                    widget_ids: vec!["w_ci".into()],
                }),
            })
            .await
            .unwrap();
        assert!(state.enabled);
        assert!(state.relay_push);
        let stored_wp = ctx
            .lock()
            .devices
            .by_id(&dev_id)
            .unwrap()
            .widget_push
            .clone()
            .unwrap();
        assert_eq!(
            stored_wp.app, "io.theuth.ios",
            "suffix normalized to base bundle id"
        );
        assert_eq!(stored_wp.token, wtok);
        assert!(stored_wp.sandbox());

        // 2. First put_snapshot uploads encrypted snapshot AND immediately sends OP_PUSH (event=4, sandbox=1).
        let snap1 = br#"{"widget_id":"w_ci","rev":1,"data":{"pass":90}}"#;
        let rep1 = put_snapshot_via(&actor, "w_ci", snap1.to_vec())
            .await
            .unwrap();
        assert_eq!(
            rep1,
            PutSnapshotReport {
                uploaded: 1,
                pushed: 1,
                coalesced: 0,
                budget_dropped: 0,
                upload_failed: 0,
            }
        );

        let Message::Binary(frame1) = tokio::time::timeout(Duration::from_secs(1), out_rx.recv())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("expected binary OP_PUSH");
        };
        let (op, conn, payload) = parse(&frame1).unwrap();
        assert_eq!((op, conn), (OP_PUSH, 0));
        assert_eq!(&payload[..8], &widget_push_tag(&dev_id, &wtok));
        assert_eq!(payload[8], 1);
        assert_eq!(payload[9], EVENT_WIDGET_RELOAD);
        assert_eq!(payload[10], FAMILY_APNS);
        assert_eq!(payload[11], FLAG_APNS_SANDBOX);

        // 3. Rapid burst within 80ms coalesce window: both upload latest snapshot, both coalesce into ONE trailing push.
        let snap2 = br#"{"widget_id":"w_ci","rev":2,"data":{"pass":95}}"#;
        let snap3 = br#"{"widget_id":"w_ci","rev":3,"data":{"pass":99}}"#;
        let rep2 = put_snapshot_via(&actor, "w_ci", snap2.to_vec())
            .await
            .unwrap();
        let rep3 = put_snapshot_via(&actor, "w_ci", snap3.to_vec())
            .await
            .unwrap();
        assert_eq!((rep2.uploaded, rep2.coalesced, rep2.pushed), (1, 1, 0));
        assert_eq!((rep3.uploaded, rep3.coalesced, rep3.pushed), (1, 1, 0));
        assert!(out_rx.try_recv().is_err(), "no immediate duplicate push");

        let Message::Binary(frame2) = tokio::time::timeout(Duration::from_secs(1), out_rx.recv())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("expected trailing coalesced OP_PUSH");
        };
        assert_eq!(parse(&frame2).unwrap().2[9], EVENT_WIDGET_RELOAD);

        // 4. Budget exhausted (2/2): 4th put_snapshot STILL uploads latest snapshot, drops push!
        let snap4 = br#"{"widget_id":"w_ci","rev":4,"data":{"pass":100}}"#;
        let rep4 = put_snapshot_via(&actor, "w_ci", snap4.to_vec())
            .await
            .unwrap();
        assert_eq!(
            rep4,
            PutSnapshotReport {
                uploaded: 1,
                pushed: 0,
                coalesced: 0,
                budget_dropped: 1,
                upload_failed: 0,
            }
        );
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            out_rx.try_recv().is_err(),
            "budget-exceeded push must be dropped"
        );

        // 5. Device fetches via WidgetMailboxClient::get_and_decrypt (200, 304, 404) and sees snap4.
        let dev_keys = MailboxKeys::derive_device(&dev.private, &eng.public).unwrap();
        let client = WidgetMailboxClient::new(&relay_ws).unwrap();
        let FetchSnapshot::Snapshot {
            plaintext,
            etag,
            updated_ms,
        } = client
            .get_and_decrypt(&dev_keys, "w_ci", None)
            .await
            .unwrap()
        else {
            panic!("expected decrypted snapshot");
        };
        assert_eq!(plaintext, snap4);
        assert_eq!(etag, "etag4");
        assert_eq!(updated_ms, 1_765_925_000_000);
        assert_eq!(
            client
                .get_and_decrypt(&dev_keys, "w_ci", Some(&etag))
                .await
                .unwrap(),
            FetchSnapshot::NotModified
        );
        assert_eq!(
            client
                .get_and_decrypt(&dev_keys, "w_missing", None)
                .await
                .unwrap(),
            FetchSnapshot::NotFound
        );

        // 6. PUSH_GONE with widget_push_tag clears ONLY widget_push (alert push stays intact!).
        actor
            .tell(PushGone {
                tag: widget_push_tag(&dev_id, &wtok),
                reason: crate::push::GONE_UNREGISTERED,
            })
            .await
            .unwrap();
        let _ = actor.ask(crate::Status).await.unwrap();
        let row_after = ctx.lock().devices.by_id(&dev_id).unwrap().clone();
        assert!(row_after.widget_push.is_none(), "dead widget token cleared");
        assert!(row_after.push.is_some(), "alert push token preserved");

        // 7. delete_snapshot removes entry from relay mailbox.
        assert_eq!(delete_snapshot_via(&actor, "w_ci").await.unwrap(), 1);
        assert!(store.lock().unwrap().entries.is_empty());
        assert_eq!(store.lock().unwrap().delete_count, 1);
        assert_eq!(
            client
                .get_and_decrypt(&dev_keys, "w_ci", None)
                .await
                .unwrap(),
            FetchSnapshot::NotFound
        );
    }
}
