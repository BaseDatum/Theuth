//! Push notification codec, validation, rate limiting, and dispatch helpers (design doc 42 §2, §5).

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use snow::params::DHChoice;
use snow::resolvers::{CryptoResolver, DefaultResolver};
use zeroize::Zeroizing;

use crate::devices::{PushReg, WidgetPushReg};
use crate::types::{AlertNote, PushRegisterError, PushRegistration, WidgetPushRegistration};

/// Record wire version 1 (bare alert or WidgetKit reload).
pub const RECORD_VERSION: u8 = 1;
/// Record wire version 2 (alert with routing metadata + E2E encrypted content).
pub const RECORD_VERSION_V2: u8 = 2;
/// Event: a turn finished normally ("Response ready").
pub const EVENT_RESPONSE_READY: u8 = 1;
/// Event: an attention item waits on the user ("Needs you").
pub const EVENT_NEEDS_YOU: u8 = 2;
/// Event: a turn failed or timed out ("Turn failed").
pub const EVENT_TURN_FAILED: u8 = 3;
/// Event: WidgetKit content-changed push (`apns-push-type: widgets`, topic `<app>.push-type.widgets`).
pub const EVENT_WIDGET_RELOAD: u8 = 4;

/// Suffix required by APNs on `apns-topic` for `apns-push-type: widgets`.
pub const WIDGETS_TOPIC_SUFFIX: &str = ".push-type.widgets";
/// Maximum raw APNs WidgetKit push token length in bytes (variable length per Apple WidgetPushHandler).
pub const MAX_APNS_WIDGET_TOKEN_LEN: usize = 256;

/// Token family: Apple Push Notification service.
pub const FAMILY_APNS: u8 = 1;
/// Token family: Firebase Cloud Messaging (FID).
pub const FAMILY_FCM: u8 = 2;
/// Token family: UnifiedPush (reserved; rejected in v1).
pub const FAMILY_UNIFIEDPUSH: u8 = 3;

/// Flag bit 0: APNs sandbox endpoint (`api.sandbox.push.apple.com`).
pub const FLAG_APNS_SANDBOX: u8 = 0x01;

/// `PUSH_GONE` reason: token expired or app uninstalled.
pub const GONE_UNREGISTERED: u8 = 1;
/// `PUSH_GONE` reason: malformed token or sandbox flag mismatch.
pub const GONE_BAD_TOKEN: u8 = 2;
/// `PUSH_GONE` reason: token does not belong to `app` / sender.
pub const GONE_WRONG_APP: u8 = 3;

/// Maximum serialized v1 push record length: `7 + 155 + 512`.
pub const MAX_RECORD_LEN: usize = 674;
/// Maximum serialized v2 metadata JSON length (matches `crates/relay/src/record.rs`).
pub const MAX_META_LEN: usize = 2048;
/// Maximum serialized v2 push record length.
pub const MAX_RECORD_LEN_V2: usize = MAX_RECORD_LEN + 2 + MAX_META_LEN;

/// APNs notification category for `EVENT_RESPONSE_READY`.
pub const CATEGORY_RESPONSE_READY: &str = "theuth.response_ready";
/// APNs notification category for `EVENT_NEEDS_YOU`.
pub const CATEGORY_NEEDS_YOU: &str = "theuth.needs_you";
/// APNs notification category for `EVENT_TURN_FAILED`.
pub const CATEGORY_TURN_FAILED: &str = "theuth.turn_failed";

/// Target maximum length (Unicode scalar values) for rich notification body previews.
pub const ALERT_BODY_MAX_CHARS: usize = 180;
/// Maximum length for rich notification titles (after `"theuth · "`).
pub const ALERT_TITLE_NAME_MAX_CHARS: usize = 64;
/// Maximum length for rich notification subtitles (project/space name).
pub const ALERT_SUBTITLE_MAX_CHARS: usize = 64;

/// Envelope format version for E2E encrypted push alert payloads (matches iOS NSE v1).
pub const PUSH_CIPHER_VERSION: u8 = 1;
/// ChaCha20-Poly1305 nonce length in bytes.
pub const PUSH_NONCE_LEN: usize = 12;
/// HKDF-SHA256 info label for E2E push alert encryption (matches iOS NSE `defaultHkdfInfo`).
pub const PUSH_HKDF_INFO_ENC: &[u8] = b"theuth-push-v1";

type HmacSha256 = Hmac<Sha256>;

/// Maximum pushes delivered per device per rolling hour (42 §5.6).
pub const PUSH_CAP_PER_HOUR: u32 = 30;

/// First 8 bytes of `SHA-256(device_id || token)` echoed back in `PUSH_GONE` (42 §2.1).
pub fn push_tag(device_id: &str, token: &str) -> [u8; 8] {
    let mut h = Sha256::new();
    h.update(device_id.as_bytes());
    h.update(token.as_bytes());
    let digest = h.finalize();
    let mut tag = [0u8; 8];
    tag.copy_from_slice(&digest[..8]);
    tag
}

/// Domain-separated 8-byte tag for WidgetKit push tokens echoed back in `PUSH_GONE` (T-822).
/// Separated from [`push_tag`] so a dead widget push token never clears a device's alert token.
pub fn widget_push_tag(device_id: &str, token: &str) -> [u8; 8] {
    let mut h = Sha256::new();
    h.update(b"widget\0");
    h.update(device_id.as_bytes());
    h.update(token.as_bytes());
    let digest = h.finalize();
    let mut tag = [0u8; 8];
    tag.copy_from_slice(&digest[..8]);
    tag
}

/// Human-readable name for a `PUSH_GONE` reason code.
pub fn gone_reason_name(reason: u8) -> &'static str {
    match reason {
        GONE_UNREGISTERED => "unregistered",
        GONE_BAD_TOKEN => "bad_token",
        GONE_WRONG_APP => "wrong_app",
        _ => "unknown",
    }
}

/// Validate `app` identifier (`^[A-Za-z0-9._-]{1,155}$`).
pub fn valid_app(app: &str) -> bool {
    (1..=155).contains(&app.len())
        && app
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validate and normalize a [`PushRegistration`] into a [`PushReg`] (42 §5.4).
pub fn validate_registration(
    reg: PushRegistration,
    via: String,
    at_ms: u64,
) -> Result<PushReg, PushRegisterError> {
    let invalid = |msg: &str| PushRegisterError {
        code: jsonrpsee::types::error::INVALID_PARAMS_CODE,
        message: msg.to_owned(),
    };
    if !valid_app(&reg.app) {
        return Err(invalid("invalid push app identifier"));
    }
    let turns = reg.turns.unwrap_or(true);
    match reg.family {
        FAMILY_APNS => {
            if reg.keys.is_some() {
                return Err(invalid("apns registration must not include web push keys"));
            }
            if reg.token.len() != 64 || !reg.token.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(invalid("apns token must be 64 hex characters"));
            }
            Ok(PushReg {
                family: FAMILY_APNS,
                token: reg.token.to_ascii_lowercase(),
                app: reg.app,
                flags: u8::from(reg.sandbox),
                keys: None,
                via,
                at_ms,
                turns,
            })
        }
        FAMILY_FCM => {
            if reg.keys.is_some() {
                return Err(invalid("fcm registration must not include web push keys"));
            }
            if reg.sandbox {
                return Err(invalid("fcm registration does not support sandbox flag"));
            }
            if !(1..=512).contains(&reg.token.len())
                || !reg.token.bytes().all(|b| (0x21..=0x7e).contains(&b))
            {
                return Err(invalid("fcm token must be 1..=512 printable ASCII bytes"));
            }
            Ok(PushReg {
                family: FAMILY_FCM,
                token: reg.token,
                app: reg.app,
                flags: 0,
                keys: None,
                via,
                at_ms,
                turns,
            })
        }
        FAMILY_UNIFIEDPUSH => Err(invalid("unifiedpush not supported")),
        _ => Err(invalid("unsupported push family")),
    }
}

/// Encode a versioned push record identically to the relay codec (42 §2.3).
/// Returns `None` if the event, family, flags, app, or token violates wire constraints.
pub fn encode_record(event: u8, reg: &PushReg) -> Option<Vec<u8>> {
    if !(EVENT_RESPONSE_READY..=EVENT_TURN_FAILED).contains(&event) {
        return None;
    }
    if !valid_app(&reg.app) {
        return None;
    }
    let token_bytes: Vec<u8> = match reg.family {
        FAMILY_APNS => {
            if reg.flags & !FLAG_APNS_SANDBOX != 0 {
                return None;
            }
            let raw = hex::decode(&reg.token).ok()?;
            if raw.len() != 32 {
                return None;
            }
            raw
        }
        FAMILY_FCM => {
            if reg.flags != 0 {
                return None;
            }
            let raw = reg.token.as_bytes();
            if !(1..=512).contains(&raw.len()) || !raw.iter().all(|b| (0x21..=0x7e).contains(b)) {
                return None;
            }
            raw.to_vec()
        }
        _ => return None,
    };

    let app_len = u8::try_from(reg.app.len()).ok()?;
    let tok_len = u16::try_from(token_bytes.len()).ok()?;
    let total = 7 + usize::from(app_len) + usize::from(tok_len);
    debug_assert!(total <= MAX_RECORD_LEN);

    let mut out = Vec::with_capacity(total);
    out.push(RECORD_VERSION);
    out.push(event);
    out.push(reg.family);
    out.push(reg.flags);
    out.push(app_len);
    out.extend_from_slice(reg.app.as_bytes());
    out.extend_from_slice(&tok_len.to_le_bytes());
    out.extend_from_slice(&token_bytes);
    Some(out)
}

/// Encode an `OP_PUSH` frame payload: `tag[8] || record` (42 §2.1).
pub fn encode_push_payload(device_id: &str, event: u8, reg: &PushReg) -> Option<Vec<u8>> {
    let record = encode_record(event, reg)?;
    let tag = push_tag(device_id, &reg.token);
    let mut payload = Vec::with_capacity(8 + record.len());
    payload.extend_from_slice(&tag);
    payload.extend_from_slice(&record);
    Some(payload)
}

/// APNs notification category for a push event code.
pub fn category_for_event(event: u8) -> Option<&'static str> {
    match event {
        EVENT_RESPONSE_READY => Some(CATEGORY_RESPONSE_READY),
        EVENT_NEEDS_YOU => Some(CATEGORY_NEEDS_YOU),
        EVENT_TURN_FAILED => Some(CATEGORY_TURN_FAILED),
        _ => None,
    }
}

/// Fallback generic body text for a push event code.
pub fn fallback_body_for_event(event: u8) -> &'static str {
    match event {
        EVENT_RESPONSE_READY => "Response ready",
        EVENT_NEEDS_YOU => "Needs you",
        EVENT_TURN_FAILED => "Turn failed",
        _ => "Response ready",
    }
}

/// Strip markdown syntax for a compact mobile notification body preview:
/// fenced code blocks become `"[code]"`, inline formatting/links/headings/lists are simplified,
/// and whitespace is collapsed to single spaces.
pub fn strip_markdown_for_push(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_fence: Option<char> = None;

    for raw_line in input.lines() {
        let trimmed = raw_line.trim_start();
        if let Some(fence_ch) = in_fence {
            if trimmed.starts_with(fence_ch)
                && trimmed.chars().take_while(|&c| c == fence_ch).count() >= 3
            {
                in_fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            in_fence = Some('`');
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push_str("[code]");
            continue;
        }
        if trimmed.starts_with("~~~") {
            in_fence = Some('~');
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push_str("[code]");
            continue;
        }

        // Strip leading blockquotes, headings, horizontal rules, and list markers.
        let mut line = trimmed;
        while let Some(rest) = line.strip_prefix('>') {
            line = rest.trim_start();
        }
        let hashes = line.bytes().take_while(|&b| b == b'#').count();
        if hashes > 0 && hashes <= 6 && line.as_bytes().get(hashes) == Some(&b' ') {
            line = line[hashes + 1..].trim_start();
        }
        if let Some(rest) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("+ "))
        {
            line = rest.trim_start();
        } else {
            let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0
                && digits <= 4
                && matches!(line.as_bytes().get(digits), Some(b'.' | b')'))
                && line.as_bytes().get(digits + 1) == Some(&b' ')
            {
                line = line[digits + 2..].trim_start();
            }
        }
        if line.is_empty()
            || (line.len() >= 3 && line.bytes().all(|b| matches!(b, b'-' | b'*' | b'_' | b' ')))
        {
            continue;
        }

        let cleaned = strip_inline_markdown(line);
        if !cleaned.is_empty() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push_str(&cleaned);
        }
    }

    // Collapse runs of whitespace.
    let mut collapsed = String::with_capacity(out.len());
    let mut prev_space = true;
    for ch in out.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch);
            prev_space = false;
        }
    }
    collapsed.trim().to_owned()
}

fn strip_inline_markdown(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;

    while i < n {
        // Inline code: `code` -> code
        if chars[i] == '`' {
            let mut ticks = 0;
            while i + ticks < n && chars[i + ticks] == '`' {
                ticks += 1;
            }
            let mut j = i + ticks;
            let mut closed = None;
            while j + ticks <= n {
                if (0..ticks).all(|k| chars[j + k] == '`') {
                    closed = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = closed {
                let inner: String = chars[i + ticks..end].iter().collect();
                out.push_str(inner.trim());
                i = end + ticks;
                continue;
            }
            i += ticks;
            continue;
        }

        // Image ![alt](url) or link [label](url)
        let is_img = chars[i] == '!' && i + 1 < n && chars[i + 1] == '[';
        if is_img || chars[i] == '[' {
            let label_start = if is_img { i + 2 } else { i + 1 };
            let mut j = label_start;
            while j < n && chars[j] != ']' {
                j += 1;
            }
            if j + 1 < n && chars[j] == ']' && chars[j + 1] == '(' {
                let mut k = j + 2;
                let mut depth = 1usize;
                while k < n && depth > 0 {
                    if chars[k] == '(' {
                        depth += 1;
                    } else if chars[k] == ')' {
                        depth -= 1;
                    }
                    if depth > 0 {
                        k += 1;
                    }
                }
                if k < n && chars[k] == ')' {
                    let label: String = chars[label_start..j].iter().collect();
                    let label = label.trim();
                    if !label.is_empty() {
                        out.push_str(label);
                    } else if is_img {
                        out.push_str("[image]");
                    }
                    i = k + 1;
                    continue;
                }
            }
        }

        // Emphasis / strikethrough delimiters: **, __, ~~, *, _
        if (chars[i] == '*' || chars[i] == '_' || chars[i] == '~')
            && i + 1 < n
            && chars[i + 1] == chars[i]
        {
            i += 2;
            continue;
        }
        if chars[i] == '*' {
            i += 1;
            continue;
        }
        // Only strip single `_` when acting as emphasis boundary (not snake_case identifiers).
        if chars[i] == '_' {
            let prev_alnum = i > 0 && chars[i - 1].is_alphanumeric();
            let next_alnum = i + 1 < n && chars[i + 1].is_alphanumeric();
            if !(prev_alnum && next_alnum) {
                i += 1;
                continue;
            }
        }
        // Escaped markdown punctuation: \* -> *
        if chars[i] == '\\'
            && i + 1 < n
            && matches!(chars[i + 1], '*' | '_' | '`' | '[' | ']' | '~' | '#')
        {
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }

        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Truncate `s` to at most `max_chars` Unicode scalar values, preferring a word boundary
/// and appending `…` when truncated.
pub fn truncate_push_text(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if max_chars == 0 {
        return String::new();
    }
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let limit = max_chars - 1;
    let mut cut_byte = trimmed.len();
    let mut last_space_byte = None;
    let mut last_space_chars = 0usize;
    for (idx, (byte_pos, ch)) in trimmed.char_indices().enumerate() {
        if idx == limit {
            cut_byte = byte_pos;
            break;
        }
        if ch.is_whitespace() {
            last_space_byte = Some(byte_pos);
            last_space_chars = idx;
        }
    }
    let end = match last_space_byte {
        Some(sp) if last_space_chars >= limit / 2 => sp,
        _ => cut_byte,
    };
    let prefix = trimmed[..end].trim_end();
    format!("{prefix}…")
}

/// Plaintext alert display fields sealed inside `theuth.enc` for on-device decryption by the
/// Notification Service Extension. Never transmitted unencrypted to the relay or APNs/FCM.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedAlertContent {
    /// Display title (e.g. `"theuth · <session title>"` or `"theuth"`).
    pub title: String,
    /// Optional subtitle (project or space name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Compact plain-text body preview (≤ 180 chars, markdown stripped, code blocks → `"[code]"`).
    pub body: String,
}

/// Build the rich display fields for `note` (ready to be E2E encrypted for each paired device).
pub fn build_alert_content(note: &AlertNote) -> EncryptedAlertContent {
    let title = match note
        .title_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) if name.eq_ignore_ascii_case("theuth") => "theuth".to_owned(),
        Some(name) => {
            let short =
                truncate_push_text(&strip_markdown_for_push(name), ALERT_TITLE_NAME_MAX_CHARS);
            if short.is_empty() {
                "theuth".to_owned()
            } else {
                format!("theuth · {short}")
            }
        }
        None => "theuth".to_owned(),
    };
    let subtitle = note
        .subtitle
        .as_deref()
        .map(strip_markdown_for_push)
        .map(|s| truncate_push_text(&s, ALERT_SUBTITLE_MAX_CHARS))
        .filter(|s| !s.is_empty());
    let body = note
        .body
        .as_deref()
        .map(strip_markdown_for_push)
        .map(|s| truncate_push_text(&s, ALERT_BODY_MAX_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_body_for_event(note.event).to_owned());
    EncryptedAlertContent {
        title,
        subtitle,
        body,
    }
}

/// Wire metadata JSON carried on v2 push records (matches `crates/relay/src/record.rs::PushMeta`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushMeta {
    /// Target session identifier (also used as APNs `thread-id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Turn or sequence identifier when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    /// Attention item identifier for `needs_you` notifications.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<String>,
    /// Engine identity hash (`link::identity`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// E2E-encrypted [`EncryptedAlertContent`] blob (`base64url(0x01 || nonce[12] || ct || tag[16])`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enc: Option<String>,
}

impl PushMeta {
    /// Whether no fields are set.
    pub fn is_empty(&self) -> bool {
        self.session.is_none()
            && self.turn.is_none()
            && self.attention.is_none()
            && self.engine.is_none()
            && self.enc.is_none()
    }
}

/// Ephemeral X25519 + HKDF-SHA256 + ChaCha20-Poly1305 JSON envelope matching iOS
/// `NotificationServiceExtension` (`NotificationPayloadProcessor.openJSONEnvelope`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PushEncryptedEnvelope {
    v: u8,
    alg: String,
    epk: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    salt: Option<String>,
    info: String,
    nonce: String,
    ciphertext: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    aad: Option<String>,
}

/// End-to-end encryption helper for push notification content.
///
/// Seals rich alert fields using a fresh ephemeral X25519 keypair + HKDF-SHA256 (`salt = ""`,
/// `info = "theuth-push-v1"`) + ChaCha20-Poly1305 (`aad = category`) into a base64url-encoded
/// JSON v1 envelope that iOS `NotificationServiceExtension` (`NotificationPayloadProcessor`)
/// decrypts directly using the paired device X25519 private key (`device_private_b64`).
pub struct PushAlertKeys {
    /// Engine side holds `device_pub` (for sealing); device side holds `device_priv` (for opening).
    key_bytes: Zeroizing<[u8; 32]>,
}

fn push_x25519_dh(local_priv: &[u8; 32], remote_pub: &[u8; 32]) -> Option<Zeroizing<[u8; 32]>> {
    let mut dh = DefaultResolver
        .resolve_dh(&DHChoice::Curve25519)
        .expect("snow default resolver provides Curve25519");
    dh.set(local_priv);
    let mut out = Zeroizing::new([0u8; 32]);
    dh.dh(remote_pub, out.as_mut()).ok()?;
    if out.iter().all(|&b| b == 0) {
        return None;
    }
    Some(out)
}

fn push_hkdf_sha256_32(salt: &[u8], ikm: &[u8], info: &[u8]) -> Zeroizing<[u8; 32]> {
    let salt = if salt.is_empty() {
        &[0u8; 32][..]
    } else {
        salt
    };
    let mut extract = HmacSha256::new_from_slice(salt).expect("HMAC accepts any key size");
    extract.update(ikm);
    let prk = extract.finalize().into_bytes();

    let mut expand = HmacSha256::new_from_slice(&prk).expect("HMAC accepts any key size");
    expand.update(info);
    expand.update(&[1u8]);
    let okm = expand.finalize().into_bytes();

    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&okm[..32]);
    out
}

impl PushAlertKeys {
    /// Construct an engine-side sealer targeting a paired device with X25519 public key `device_pub`.
    pub fn derive_engine(_engine_priv: &[u8; 32], device_pub: &[u8; 32]) -> Option<Self> {
        if device_pub.iter().all(|&b| b == 0) {
            return None;
        }
        Some(Self {
            key_bytes: Zeroizing::new(*device_pub),
        })
    }

    /// Construct a device-side opener using the device X25519 private key `device_priv`.
    pub fn derive_device(device_priv: &[u8; 32], _engine_pub: &[u8; 32]) -> Option<Self> {
        if device_priv.iter().all(|&b| b == 0) {
            return None;
        }
        Some(Self {
            key_bytes: Zeroizing::new(*device_priv),
        })
    }

    /// Seal `content` into a base64url-encoded v1 ephemeral-X25519 JSON envelope with `aad = category`.
    pub fn seal(&self, category: &str, content: &EncryptedAlertContent) -> Option<String> {
        let nonce: [u8; PUSH_NONCE_LEN] = rand::random();
        let eph = snow::Builder::new(crate::identity::params("NK").ok()?)
            .generate_keypair()
            .ok()?;
        let eph_priv: [u8; 32] = eph.private.as_slice().try_into().ok()?;
        let eph_pub: [u8; 32] = eph.public.as_slice().try_into().ok()?;
        self.seal_with_ephemeral(category, content, &eph_priv, &eph_pub, &nonce)
    }

    /// Deterministic seal with caller-supplied ephemeral keypair and nonce (for CryptoKit test vectors).
    pub fn seal_with_ephemeral(
        &self,
        category: &str,
        content: &EncryptedAlertContent,
        eph_priv: &[u8; 32],
        eph_pub: &[u8; 32],
        nonce: &[u8; PUSH_NONCE_LEN],
    ) -> Option<String> {
        let plaintext = serde_json::to_vec(content).ok()?;
        let shared = push_x25519_dh(eph_priv, &self.key_bytes)?;
        let enc_key = push_hkdf_sha256_32(b"", shared.as_slice(), PUSH_HKDF_INFO_ENC);
        let cipher = ChaCha20Poly1305::new((&*enc_key).into());
        let ct = cipher
            .encrypt(
                nonce.into(),
                Payload {
                    msg: &plaintext,
                    aad: category.as_bytes(),
                },
            )
            .ok()?;
        let env = PushEncryptedEnvelope {
            v: PUSH_CIPHER_VERSION,
            alg: "chacha20-poly1305".to_owned(),
            epk: URL_SAFE_NO_PAD.encode(eph_pub),
            salt: None,
            info: std::str::from_utf8(PUSH_HKDF_INFO_ENC).ok()?.to_owned(),
            nonce: URL_SAFE_NO_PAD.encode(nonce),
            ciphertext: URL_SAFE_NO_PAD.encode(ct),
            aad: (!category.is_empty()).then(|| category.to_owned()),
        };
        let json = serde_json::to_vec(&env).ok()?;
        Some(URL_SAFE_NO_PAD.encode(json))
    }

    /// Decrypt and authenticate a base64url v1 JSON envelope sealed with [`Self::seal`].
    pub fn open(&self, category: &str, encoded: &str) -> Option<EncryptedAlertContent> {
        let env_bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
        let env: PushEncryptedEnvelope = serde_json::from_slice(&env_bytes).ok()?;
        if env.v != PUSH_CIPHER_VERSION {
            return None;
        }
        let epk: [u8; 32] = URL_SAFE_NO_PAD.decode(&env.epk).ok()?.try_into().ok()?;
        let nonce: [u8; PUSH_NONCE_LEN] =
            URL_SAFE_NO_PAD.decode(&env.nonce).ok()?.try_into().ok()?;
        let ct = URL_SAFE_NO_PAD.decode(&env.ciphertext).ok()?;
        let salt = match env.salt.as_deref() {
            Some(s) => URL_SAFE_NO_PAD.decode(s).ok()?,
            None => Vec::new(),
        };
        if let Some(aad_str) = env.aad.as_deref()
            && !category.is_empty()
            && aad_str != category
        {
            return None;
        }
        let shared = push_x25519_dh(&self.key_bytes, &epk)?;
        let enc_key = push_hkdf_sha256_32(&salt, shared.as_slice(), env.info.as_bytes());
        let cipher = ChaCha20Poly1305::new((&*enc_key).into());
        let aad = env.aad.as_deref().unwrap_or(category).as_bytes();
        let pt = cipher
            .decrypt((&nonce).into(), Payload { msg: &ct, aad })
            .ok()?;
        serde_json::from_slice(&pt).ok()
    }
}

/// Encode a v2 push record carrying routing metadata + E2E encrypted alert blob (`ver = 2`).
pub fn encode_record_v2(event: u8, reg: &PushReg, meta: &PushMeta) -> Option<Vec<u8>> {
    if meta.is_empty() {
        return encode_record(event, reg);
    }
    let mut base = encode_record(event, reg)?;
    let meta_bytes = serde_json::to_vec(meta).ok()?;
    if meta_bytes.is_empty() || meta_bytes.len() > MAX_META_LEN {
        return None;
    }
    let meta_len = u16::try_from(meta_bytes.len()).ok()?;
    base[0] = RECORD_VERSION_V2;
    base.extend_from_slice(&meta_len.to_le_bytes());
    base.extend_from_slice(&meta_bytes);
    if base.len() > MAX_RECORD_LEN_V2 {
        return None;
    }
    Some(base)
}

/// Encode an `OP_PUSH` v2 frame payload: `tag[8] || v2_record`.
pub fn encode_push_payload_v2(
    device_id: &str,
    event: u8,
    reg: &PushReg,
    meta: &PushMeta,
) -> Option<Vec<u8>> {
    let record = encode_record_v2(event, reg, meta)?;
    let tag = push_tag(device_id, &reg.token);
    let mut payload = Vec::with_capacity(8 + record.len());
    payload.extend_from_slice(&tag);
    payload.extend_from_slice(&record);
    Some(payload)
}

/// Build an end-to-end encrypted v2 `OP_PUSH` payload for one paired device.
///
/// Rich display text (`title`, `subtitle`, `body`) is always encrypted under the pairwise
/// X25519 key (`engine_priv`, `device_pub`) and never appears in plaintext in the record.
pub fn build_encrypted_push_payload(
    device_id: &str,
    device_pub: &[u8; 32],
    engine_priv: &[u8; 32],
    engine_id: &str,
    note: &AlertNote,
    reg: &PushReg,
) -> Option<Vec<u8>> {
    let category = category_for_event(note.event)?;
    let content = build_alert_content(note);
    let enc = PushAlertKeys::derive_engine(engine_priv, device_pub)
        .and_then(|keys| keys.seal(category, &content));
    let meta = PushMeta {
        session: note.session.clone().filter(|s| !s.is_empty()),
        turn: note.turn.clone().filter(|s| !s.is_empty()),
        attention: if note.event == EVENT_NEEDS_YOU {
            note.attention.clone().filter(|s| !s.is_empty())
        } else {
            None
        },
        engine: (!engine_id.is_empty()).then(|| engine_id.to_owned()),
        enc,
    };
    encode_push_payload_v2(device_id, note.event, reg, &meta)
}

/// Validate and normalize a [`WidgetPushRegistration`] into a [`WidgetPushReg`] (T-822).
pub fn validate_widget_registration(
    reg: WidgetPushRegistration,
    via: String,
    at_ms: u64,
) -> Result<WidgetPushReg, PushRegisterError> {
    let invalid = |msg: &str| PushRegisterError {
        code: jsonrpsee::types::error::INVALID_PARAMS_CODE,
        message: msg.to_owned(),
    };
    let raw_app = if reg.app.trim().is_empty() {
        reg.topic.as_deref().unwrap_or("")
    } else {
        reg.app.as_str()
    };
    let app = raw_app
        .strip_suffix(WIDGETS_TOPIC_SUFFIX)
        .unwrap_or(raw_app)
        .to_owned();
    if !valid_app(&app) {
        return Err(invalid("invalid widget push app identifier"));
    }
    let max_hex = MAX_APNS_WIDGET_TOKEN_LEN * 2;
    if reg.token.len() < 2
        || reg.token.len() > max_hex
        || !reg.token.len().is_multiple_of(2)
        || !reg.token.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid(
            "apns widget push token must be 2..=512 even hex characters",
        ));
    }
    Ok(WidgetPushReg {
        token: reg.token.to_ascii_lowercase(),
        app,
        flags: u8::from(reg.sandbox),
        via,
        at_ms,
    })
}

/// Encode a WidgetKit APNs push record (`ver=1`, `event=4`, `family=1`) matching `crates/relay/src/record.rs`.
pub fn encode_widget_record(reg: &WidgetPushReg) -> Option<Vec<u8>> {
    if !valid_app(&reg.app) {
        return None;
    }
    if reg.flags & !FLAG_APNS_SANDBOX != 0 {
        return None;
    }
    let token_bytes = hex::decode(&reg.token).ok()?;
    if token_bytes.is_empty() || token_bytes.len() > MAX_APNS_WIDGET_TOKEN_LEN {
        return None;
    }
    let app_len = u8::try_from(reg.app.len()).ok()?;
    let tok_len = u16::try_from(token_bytes.len()).ok()?;
    let total = 7 + usize::from(app_len) + usize::from(tok_len);
    if total > MAX_RECORD_LEN {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    out.push(RECORD_VERSION);
    out.push(EVENT_WIDGET_RELOAD);
    out.push(FAMILY_APNS);
    out.push(reg.flags);
    out.push(app_len);
    out.extend_from_slice(reg.app.as_bytes());
    out.extend_from_slice(&tok_len.to_le_bytes());
    out.extend_from_slice(&token_bytes);
    Some(out)
}

/// Encode an `OP_PUSH` frame payload for a WidgetKit reload: `widget_push_tag[8] || record`.
pub fn encode_widget_push_payload(device_id: &str, reg: &WidgetPushReg) -> Option<Vec<u8>> {
    let record = encode_widget_record(reg)?;
    let tag = widget_push_tag(device_id, &reg.token);
    let mut payload = Vec::with_capacity(8 + record.len());
    payload.extend_from_slice(&tag);
    payload.extend_from_slice(&record);
    Some(payload)
}

/// Per-device push rate limiter: 30 pushes/hour, burst 30 (42 §5.6).
#[derive(Clone, Copy, Debug)]
struct DeviceBucket {
    tokens: f64,
    last: tokio::time::Instant,
}

impl DeviceBucket {
    fn new(now: tokio::time::Instant) -> Self {
        Self {
            tokens: f64::from(PUSH_CAP_PER_HOUR),
            last: now,
        }
    }

    fn take(&mut self, now: tokio::time::Instant) -> bool {
        let cap = f64::from(PUSH_CAP_PER_HOUR);
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        let refill = elapsed * cap / 3600.0;
        self.tokens = (self.tokens + refill).min(cap);
        self.last = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

/// Per-device rate cap table held on [`crate::LinkActor`].
#[derive(Default, Debug)]
pub struct PushRateLimiter {
    buckets: HashMap<String, DeviceBucket>,
}

impl PushRateLimiter {
    /// Take one push token for `device_id` at `now`; `false` when the 30/h cap is spent.
    pub fn take(&mut self, device_id: &str, now: tokio::time::Instant) -> bool {
        self.buckets
            .entry(device_id.to_owned())
            .or_insert_with(|| DeviceBucket::new(now))
            .take(now)
    }

    /// Drop bucket state for a removed/revoked device.
    pub fn remove(&mut self, device_id: &str) {
        self.buckets.remove(device_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apns_record_matches_contract_vector() {
        let reg = PushReg {
            family: FAMILY_APNS,
            token: "aa".repeat(32),
            app: "io.theuth.ios".into(),
            flags: FLAG_APNS_SANDBOX,
            keys: None,
            via: "mesh-id".into(),
            at_ms: 1,
            turns: true,
        };
        let rec = encode_record(EVENT_RESPONSE_READY, &reg).expect("valid record");
        assert_eq!(rec.len(), 52);
        assert_eq!(&rec[0..5], &[0x01, 0x01, 0x01, 0x01, 0x0d]);
        assert_eq!(&rec[5..18], b"io.theuth.ios");
        assert_eq!(&rec[18..20], &[0x20, 0x00]);
        assert_eq!(&rec[20..52], &[0xaa; 32]);
    }

    #[test]
    fn fcm_record_encodes_ascii_fid_and_zero_flags() {
        let reg = PushReg {
            family: FAMILY_FCM,
            token: "fcm-fid-12345".into(),
            app: "io.theuth.android".into(),
            flags: 0,
            keys: None,
            via: "engine-id".into(),
            at_ms: 1,
            turns: true,
        };
        let rec = encode_record(EVENT_NEEDS_YOU, &reg).expect("valid fcm record");
        assert_eq!(&rec[0..5], &[0x01, 0x02, 0x02, 0x00, 17]);
        assert_eq!(&rec[5..22], b"io.theuth.android");
        assert_eq!(&rec[22..24], &(13u16.to_le_bytes()));
        assert_eq!(&rec[24..], b"fcm-fid-12345");
    }

    #[test]
    fn validation_enforces_contract_rules() {
        let ok_apns = validate_registration(
            PushRegistration {
                family: 1,
                token: "AA".repeat(32),
                app: "io.theuth.ios".into(),
                sandbox: true,
                keys: None,
                turns: None,
            },
            "via".into(),
            10,
        )
        .unwrap();
        assert_eq!(ok_apns.token, "aa".repeat(32), "lowercased hex");
        assert_eq!(ok_apns.flags, 1);
        assert!(ok_apns.turns, "default turns is true");

        let ok_fcm_no_turns = validate_registration(
            PushRegistration {
                family: 2,
                token: "fid-abc".into(),
                app: "io.theuth.android".into(),
                sandbox: false,
                keys: None,
                turns: Some(false),
            },
            "via".into(),
            10,
        )
        .unwrap();
        assert!(!ok_fcm_no_turns.turns);

        let up_err = validate_registration(
            PushRegistration {
                family: 3,
                token: "https://push.example/x".into(),
                app: "io.theuth.android".into(),
                sandbox: false,
                keys: None,
                turns: None,
            },
            "via".into(),
            10,
        )
        .unwrap_err();
        assert_eq!(up_err.code, jsonrpsee::types::error::INVALID_PARAMS_CODE);
        assert_eq!(up_err.message, "unifiedpush not supported");

        // FCM with sandbox=true rejected
        assert!(
            validate_registration(
                PushRegistration {
                    family: 2,
                    token: "fid-abc".into(),
                    app: "io.theuth.android".into(),
                    sandbox: true,
                    keys: None,
                    turns: None,
                },
                "via".into(),
                10,
            )
            .is_err()
        );

        // APNs with wrong token length rejected
        assert!(
            validate_registration(
                PushRegistration {
                    family: 1,
                    token: "abcd".into(),
                    app: "io.theuth.ios".into(),
                    sandbox: false,
                    keys: None,
                    turns: None,
                },
                "via".into(),
                10,
            )
            .is_err()
        );

        // Bad app identifier rejected
        assert!(
            validate_registration(
                PushRegistration {
                    family: 2,
                    token: "fid-abc".into(),
                    app: "bad app/id".into(),
                    sandbox: false,
                    keys: None,
                    turns: None,
                },
                "via".into(),
                10,
            )
            .is_err()
        );
    }

    #[test]
    fn push_registration_turns_serde_round_trip() {
        let legacy_json = serde_json::json!({
            "family": 1,
            "token": "aa".repeat(32),
            "app": "io.theuth.ios",
        });
        let reg: PushRegistration = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(reg.turns, None);
        let out = serde_json::to_value(&reg).unwrap();
        assert!(out.get("turns").is_none(), "None is omitted on serialize");

        let opt_out = PushRegistration {
            turns: Some(false),
            ..reg
        };
        let out = serde_json::to_value(&opt_out).unwrap();
        assert_eq!(out["turns"], serde_json::json!(false));
        let back: PushRegistration = serde_json::from_value(out).unwrap();
        assert_eq!(back.turns, Some(false));
    }

    #[tokio::test(start_paused = true)]
    async fn rate_limiter_allows_30_per_hour_and_refills() {
        let mut lim = PushRateLimiter::default();
        let now = tokio::time::Instant::now();
        for _ in 0..PUSH_CAP_PER_HOUR {
            assert!(lim.take("dev1", now));
        }
        assert!(!lim.take("dev1", now), "31st in burst is dropped");
        assert!(lim.take("dev2", now), "other devices have own bucket");

        // 120 s = 1 token refilled (30 / 3600 = 1 / 120)
        tokio::time::advance(std::time::Duration::from_secs(120)).await;
        assert!(lim.take("dev1", tokio::time::Instant::now()));
        assert!(!lim.take("dev1", tokio::time::Instant::now()));
    }

    #[test]
    fn strip_markdown_handles_code_blocks_links_and_formatting() {
        let md = "# Summary\n\nFixed **the bug** in `push.rs`! See [docs](https://example.com).\n\n```rust\nfn main() { println!(\"hi\"); }\n```\n\n- First _item_\n- Second ~~old~~ item";
        let plain = strip_markdown_for_push(md);
        assert_eq!(
            plain,
            "Summary Fixed the bug in push.rs! See docs. [code] First item Second old item"
        );
        // snake_case identifiers preserve underscores.
        assert_eq!(
            strip_markdown_for_push("Ran `session_speak_last` on EVENT_NEEDS_YOU"),
            "Ran session_speak_last on EVENT_NEEDS_YOU"
        );
    }

    #[test]
    fn truncate_push_text_respects_char_limit_and_word_boundary() {
        let short = "Hello world";
        assert_eq!(truncate_push_text(short, 180), short);

        let long = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega alpha beta gamma delta epsilon zeta eta theta iota kappa lambda";
        let trunc = truncate_push_text(long, ALERT_BODY_MAX_CHARS);
        assert!(trunc.chars().count() <= ALERT_BODY_MAX_CHARS);
        assert!(trunc.ends_with('…'));
        assert!(!trunc.ends_with(" …"));

        // Multi-byte UTF-8 never panics.
        let emoji = "🚀 ".repeat(100);
        let trunc_emoji = truncate_push_text(&emoji, 20);
        assert!(trunc_emoji.chars().count() <= 20);
        assert!(trunc_emoji.ends_with('…'));
    }

    #[test]
    fn build_alert_content_and_e2e_v2_payload_roundtrip() {
        let eng_kp = snow::Builder::new(crate::identity::params("NK").unwrap())
            .generate_keypair()
            .unwrap();
        let dev_kp = snow::Builder::new(crate::identity::params("NK").unwrap())
            .generate_keypair()
            .unwrap();
        let eng_priv: [u8; 32] = eng_kp.private.try_into().unwrap();
        let eng_pub: [u8; 32] = eng_kp.public.try_into().unwrap();
        let dev_priv: [u8; 32] = dev_kp.private.try_into().unwrap();
        let dev_pub: [u8; 32] = dev_kp.public.try_into().unwrap();
        let eng_id = URL_SAFE_NO_PAD.encode(eng_pub);

        let note = AlertNote {
            id: "ask:abc@100".into(),
            event: EVENT_NEEDS_YOU,
            session: Some("sess-999".into()),
            turn: Some("12".into()),
            attention: Some("ask:abc".into()),
            title_name: Some("Deploy helper".into()),
            subtitle: Some("theuth".into()),
            body: Some(
                "Approve `git push` to **main**?\n```bash\ngit push origin main\n```".into(),
            ),
            suppressed: false,
        };
        let reg = PushReg {
            family: FAMILY_APNS,
            token: "bb".repeat(32),
            app: "io.theuth.ios".into(),
            flags: FLAG_APNS_SANDBOX,
            keys: None,
            via: eng_id.clone(),
            at_ms: 1,
            turns: true,
        };

        let payload =
            build_encrypted_push_payload("dev12345", &dev_pub, &eng_priv, &eng_id, &note, &reg)
                .expect("v2 payload");
        assert_eq!(&payload[..8], &push_tag("dev12345", &reg.token));
        let rec = &payload[8..];
        assert_eq!(rec[0], RECORD_VERSION_V2);
        assert_eq!(rec[1], EVENT_NEEDS_YOU);

        // Parse meta trailer after 7 + app_len + tok_len
        let app_len = usize::from(rec[4]);
        let tok_len = usize::from(u16::from_le_bytes([rec[5 + app_len], rec[6 + app_len]]));
        let tok_end = 7 + app_len + tok_len;
        let meta_len = usize::from(u16::from_le_bytes([rec[tok_end], rec[tok_end + 1]]));
        let meta_raw = &rec[tok_end + 2..tok_end + 2 + meta_len];
        let meta_str = std::str::from_utf8(meta_raw).unwrap();
        // Plaintext reply/question never appears in the wire record!
        assert!(!meta_str.contains("git push"));
        assert!(!meta_str.contains("Deploy helper"));

        let meta: PushMeta = serde_json::from_slice(meta_raw).unwrap();
        assert_eq!(meta.session.as_deref(), Some("sess-999"));
        assert_eq!(meta.turn.as_deref(), Some("12"));
        assert_eq!(meta.attention.as_deref(), Some("ask:abc"));
        assert_eq!(meta.engine.as_deref(), Some(eng_id.as_str()));
        let enc = meta.enc.as_deref().expect("encrypted alert blob");

        // Device decrypts with its own private key and engine's public key.
        let dev_keys = PushAlertKeys::derive_device(&dev_priv, &eng_pub).unwrap();
        let decrypted = dev_keys.open(CATEGORY_NEEDS_YOU, enc).expect("decrypt");
        assert_eq!(decrypted.title, "theuth · Deploy helper");
        assert_eq!(decrypted.subtitle.as_deref(), Some("theuth"));
        assert_eq!(decrypted.body, "Approve git push to main? [code]");

        // Wrong category AAD fails authentication.
        assert!(dev_keys.open(CATEGORY_RESPONSE_READY, enc).is_none());

        // Category mapping check
        assert_eq!(
            category_for_event(EVENT_RESPONSE_READY),
            Some(CATEGORY_RESPONSE_READY)
        );
        assert_eq!(
            category_for_event(EVENT_NEEDS_YOU),
            Some(CATEGORY_NEEDS_YOU)
        );
        assert_eq!(
            category_for_event(EVENT_TURN_FAILED),
            Some(CATEGORY_TURN_FAILED)
        );
        assert_eq!(category_for_event(EVENT_WIDGET_RELOAD), None);
    }

    mod integration_tests {
        use std::collections::HashSet;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;

        use bytes::Bytes;
        use futures::{SinkExt, StreamExt};
        use kameo::actor::Spawn;
        use snow::Builder;
        use tokio::sync::mpsc;
        use tokio_tungstenite::tungstenite::Message;
        use tokio_util::sync::CancellationToken;

        use super::*;
        use crate::devices::{Row, device_id};
        use crate::identity::{Identity, PROTOCOL, params};
        use crate::mesh_uplink::MeshUplink;
        use crate::mesh_uplink::testing::{ctx as test_ctx, identity, until};
        use crate::state::{ConnHandle, Ctx, UplinkHandle};
        use crate::types::{AlertNote, Alerts, DevicesList, SetPush, SetPushEnabled, Status};
        use crate::uplink::{
            CAP_PUSH, CAP_PUSH_GONE, OP_HELLO, OP_PUSH, OP_PUSH_GONE, frame, parse,
        };

        fn spawn_actor(
            ctx: Arc<Ctx>,
            config_path: std::path::PathBuf,
            mesh_ready: bool,
        ) -> kameo::actor::ActorRef<crate::LinkActor> {
            let actor = crate::LinkActor::spawn(crate::LinkActor {
                ctx: ctx.clone(),
                config_path,
                uplink: None,
                pair_timer: None,
                follower: mesh::lease::Follower::default(),
                mesh: None,
                mesh_loading: false,
                mesh_ready,
                pushed: HashSet::new(),
                push_seeded: false,
                push_buckets: PushRateLimiter::default(),
                widget_push_budget: crate::widgets::WidgetPushBudget::default(),
            });
            ctx.set_actor(actor.clone());
            actor
        }

        fn active_row(key: [u8; 32], name: &str, push: Option<PushReg>) -> Row {
            Row {
                id: device_id(&key),
                key,
                name: name.into(),
                platform: "ios".into(),
                paired_at_ms: 1,
                last_seen_ms: 0,
                revoked_ms: None,
                push,
                widget_push: None,
                mlkem_pub: None,
                v2_confirmed_ms: None,
                mldsa_pub: None,
                v3_confirmed_ms: None,
            }
        }

        fn mock_handle(caps: u8) -> (UplinkHandle, mpsc::Receiver<Message>) {
            let (out, rx) = mpsc::channel(64);
            (
                UplinkHandle {
                    out,
                    caps,
                    relay_url: "wss://relay.test".into(),
                    warned_no_push: Arc::new(AtomicBool::new(false)),
                },
                rx,
            )
        }

        /// Spawn a test relay supporting configurable NK msg1 payload (`relay_msg1_payload`),
        /// reporting msg2 payload (`engine_caps`) and inbound frames, and allowing sending
        /// arbitrary downlink frames (such as `OP_PUSH_GONE`).
        #[allow(clippy::result_large_err)]
        async fn start_cap_relay(
            identity: Identity,
            relay_msg1_payload: Vec<u8>,
        ) -> (
            String,
            tokio::sync::oneshot::Receiver<Vec<u8>>,
            mpsc::UnboundedSender<Message>,
            mpsc::UnboundedReceiver<(u8, u32, Bytes)>,
        ) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let (caps_tx, caps_rx) = tokio::sync::oneshot::channel();
            let (down_tx, mut down_rx) = mpsc::unbounded_channel::<Message>();
            let (up_tx, up_rx) = mpsc::unbounded_channel();
            tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_hdr_async(
                    tcp,
                    |_req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                     mut res: tokio_tungstenite::tungstenite::handshake::server::Response| {
                        res.headers_mut()
                            .insert("Sec-WebSocket-Protocol", PROTOCOL.parse().unwrap());
                        Ok(res)
                    },
                )
                .await
                .unwrap();
                let mut hs = Builder::new(params("NK").unwrap())
                    .remote_public_key(&identity.public)
                    .unwrap()
                    .prologue(&identity.prologue())
                    .unwrap()
                    .build_initiator()
                    .unwrap();
                let mut buf = vec![0u8; crate::conn::MAX_MSG];
                let n = hs.write_message(&relay_msg1_payload, &mut buf).unwrap();
                ws.send(frame(OP_HELLO, 0, &buf[..n])).await.unwrap();
                let Some(Ok(Message::Binary(b))) = ws.next().await else {
                    panic!("expected HELLO msg2");
                };
                let (OP_HELLO, 0, msg2) = parse(&b).unwrap() else {
                    panic!("expected HELLO msg2");
                };
                let pn = hs.read_message(&msg2, &mut buf).unwrap();
                let _ = caps_tx.send(buf[..pn].to_vec());
                loop {
                    tokio::select! {
                        Some(out_msg) = down_rx.recv() => {
                            if ws.send(out_msg).await.is_err() {
                                break;
                            }
                        }
                        inbound = ws.next() => match inbound {
                            Some(Ok(Message::Binary(b))) => {
                                if let Some(parsed) = parse(&b) {
                                    let _ = up_tx.send(parsed);
                                }
                            }
                            Some(Ok(Message::Close(_))) | None => break,
                            _ => {}
                        }
                    }
                }
            });
            (url, caps_rx, down_tx, up_rx)
        }

        #[tokio::test]
        async fn nk_hello_caps_both_directions_and_old_relay_empty_payload_keeps_uplink_up() {
            // 1. Engine uplink with push-capable relay (msg1 payload = [CAP_PUSH]).
            let eng = identity();
            let (url, engine_caps_rx, down_tx, _up_rx) =
                start_cap_relay(eng.clone(), vec![CAP_PUSH]).await;
            let ctx = test_ctx(&url, Some(eng.clone()), None);
            let cancel = CancellationToken::new();
            tokio::spawn(crate::uplink::supervise(ctx.clone(), cancel.clone()));
            let engine_caps = tokio::time::timeout(Duration::from_secs(5), engine_caps_rx)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                engine_caps,
                vec![CAP_PUSH_GONE],
                "engine advertises CAP_PUSH_GONE"
            );
            until(|| ctx.lock().uplink.is_some()).await;
            assert_eq!(ctx.lock().uplink.as_ref().unwrap().caps, CAP_PUSH);
            drop(down_tx);
            cancel.cancel();

            // 2. Old relay sending empty msg1 payload on mesh_uplink → caps == 0, uplink stays up.
            let mesh_id = identity();
            let (url2, mesh_caps_rx, down_tx2, _up_rx2) =
                start_cap_relay(mesh_id.clone(), vec![]).await;
            let ctx2 = test_ctx(&url2, None, Some(mesh_id.clone()));
            let up = MeshUplink::start(
                ctx2.clone(),
                mesh_id.clone(),
                url2.clone(),
                CancellationToken::new(),
            );
            let mesh_caps = tokio::time::timeout(Duration::from_secs(5), mesh_caps_rx)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                mesh_caps,
                vec![CAP_PUSH_GONE],
                "mesh uplink advertises CAP_PUSH_GONE"
            );
            until(|| ctx2.lock().mesh_uplink.is_some()).await;
            assert_eq!(ctx2.lock().mesh_uplink.as_ref().unwrap().caps, 0);
            assert!(ctx2.lock().mesh.as_ref().unwrap().connected);
            // Send malformed PUSH_GONE (wrong length + non-zero conn): must NOT kill uplink.
            down_tx2.send(frame(OP_PUSH_GONE, 0, &[1, 2, 3])).unwrap();
            down_tx2.send(frame(OP_PUSH_GONE, 7, &[0; 9])).unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(
                ctx2.lock().mesh.as_ref().unwrap().connected,
                "malformed PUSH_GONE ignored"
            );
            up.stop();
        }

        #[tokio::test]
        async fn push_gone_on_uplink_clears_matching_device_token() {
            let eng = identity();
            let (url, caps_rx, down_tx, _up_rx) =
                start_cap_relay(eng.clone(), vec![CAP_PUSH]).await;
            let ctx = test_ctx(&url, Some(eng.clone()), None);
            let dev_key = [0x33u8; 32];
            let token = "aa".repeat(32);
            let row = active_row(
                dev_key,
                "Sky's iPhone",
                Some(PushReg {
                    family: FAMILY_APNS,
                    token: token.clone(),
                    app: "io.theuth.ios".into(),
                    flags: FLAG_APNS_SANDBOX,
                    keys: None,
                    via: eng.id.clone(),
                    at_ms: 1,
                    turns: true,
                }),
            );
            let dev_id = row.id.clone();
            ctx.lock().devices.insert(row);
            let dir = tempfile::tempdir().unwrap();
            let _actor = spawn_actor(ctx.clone(), dir.path().join("config.yaml"), true);

            let cancel = CancellationToken::new();
            tokio::spawn(crate::uplink::supervise(ctx.clone(), cancel.clone()));
            let _ = caps_rx.await.unwrap();
            until(|| ctx.lock().uplink.is_some()).await;

            // Send valid 9-byte PUSH_GONE (tag[8] || GONE_UNREGISTERED).
            let mut gone = Vec::with_capacity(9);
            gone.extend_from_slice(&push_tag(&dev_id, &token));
            gone.push(GONE_UNREGISTERED);
            down_tx.send(frame(OP_PUSH_GONE, 0, &gone)).unwrap();

            until(|| ctx.lock().devices.by_id(&dev_id).unwrap().push.is_none()).await;
            assert!(
                ctx.lock().connected,
                "uplink stays connected after PUSH_GONE"
            );
            cancel.cancel();
        }

        #[tokio::test]
        async fn push_prefers_mesh_uplink_and_falls_back_to_engine_uplink() {
            let eng = identity();
            let mesh_id = identity();
            let ctx = test_ctx("wss://relay.test", Some(eng.clone()), Some(mesh_id.clone()));
            let dev_key = [0x44u8; 32];
            let token = "bb".repeat(32);
            ctx.lock().devices.insert(active_row(
                dev_key,
                "Phone",
                Some(PushReg {
                    family: FAMILY_APNS,
                    token: token.clone(),
                    app: "io.theuth.ios".into(),
                    flags: 0,
                    keys: None,
                    via: eng.id.clone(),
                    at_ms: 1,
                    turns: true,
                }),
            ));
            let (eng_h, mut eng_rx) = mock_handle(CAP_PUSH);
            let (mesh_h, mut mesh_rx) = mock_handle(CAP_PUSH);
            {
                let mut st = ctx.lock();
                st.uplink = Some(eng_h);
                st.mesh_uplink = Some(mesh_h);
            }
            let dir = tempfile::tempdir().unwrap();
            let actor = spawn_actor(ctx.clone(), dir.path().join("config.yaml"), true);

            // Initial Alerts seeds without sending.
            actor
                .tell(Alerts(vec![AlertNote::bare("seed@1", EVENT_NEEDS_YOU)]))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(mesh_rx.try_recv().is_err());
            assert!(eng_rx.try_recv().is_err());

            // New alert goes over mesh_uplink when both are connected.
            actor
                .tell(Alerts(vec![
                    AlertNote::bare("seed@1", EVENT_NEEDS_YOU),
                    AlertNote::bare("new@2", EVENT_NEEDS_YOU),
                ]))
                .await
                .unwrap();
            let Message::Binary(raw) = tokio::time::timeout(Duration::from_secs(2), mesh_rx.recv())
                .await
                .unwrap()
                .unwrap()
            else {
                panic!("binary frame");
            };
            let (op, conn, payload) = parse(&raw).unwrap();
            assert_eq!((op, conn), (OP_PUSH, 0));
            assert_eq!(&payload[..8], &push_tag(&device_id(&dev_key), &token));
            assert_eq!(payload[8], RECORD_VERSION);
            assert_eq!(payload[9], EVENT_NEEDS_YOU);
            assert!(eng_rx.try_recv().is_err(), "preferred mesh_uplink");

            // Drop mesh_uplink (224 phone-only cloud node case): falls back to engine uplink.
            ctx.lock().mesh_uplink = None;
            actor
                .tell(Alerts(vec![AlertNote::bare(
                    "fallback@3",
                    EVENT_TURN_FAILED,
                )]))
                .await
                .unwrap();
            let Message::Binary(raw) = tokio::time::timeout(Duration::from_secs(2), eng_rx.recv())
                .await
                .unwrap()
                .unwrap()
            else {
                panic!("binary frame");
            };
            let (op, conn, payload) = parse(&raw).unwrap();
            assert_eq!((op, conn), (OP_PUSH, 0));
            assert_eq!(payload[9], EVENT_TURN_FAILED);
        }

        #[tokio::test]
        async fn dedupe_seeding_lease_gain_and_per_device_cap() {
            let eng = identity();
            let mesh_id = identity();
            let ctx = test_ctx("wss://relay.test", Some(eng.clone()), Some(mesh_id.clone()));
            let dev_key = [0x55u8; 32];
            ctx.lock().devices.insert(active_row(
                dev_key,
                "Phone",
                Some(PushReg {
                    family: FAMILY_FCM,
                    token: "fid-token-1".into(),
                    app: "io.theuth.android".into(),
                    flags: 0,
                    keys: None,
                    via: mesh_id.id.clone(),
                    at_ms: 1,
                    turns: true,
                }),
            ));
            let (mesh_h, mut mesh_rx) = mock_handle(CAP_PUSH);
            ctx.lock().mesh_uplink = Some(mesh_h);
            let dir = tempfile::tempdir().unwrap();
            let actor = spawn_actor(ctx.clone(), dir.path().join("config.yaml"), true);

            // Seed empty.
            actor.tell(Alerts(vec![])).await.unwrap();
            // Send 35 distinct alerts: per-device cap is 30/h.
            let notes: Vec<AlertNote> = (0..35)
                .map(|i| AlertNote::bare(format!("a:{i}@1"), EVENT_RESPONSE_READY))
                .collect();
            actor.tell(Alerts(notes.clone())).await.unwrap();
            // Flush actor mailbox via Status ask.
            let _ = actor.ask(Status).await.unwrap();
            let mut count = 0;
            while mesh_rx.try_recv().is_ok() {
                count += 1;
            }
            assert_eq!(count, PUSH_CAP_PER_HOUR as usize);

            // Same alerts again: deduped (0 sent).
            actor.tell(Alerts(notes)).await.unwrap();
            let _ = actor.ask(Status).await.unwrap();
            assert!(mesh_rx.try_recv().is_err());

            // Hub lease loss then gain: lease gain resets push_seeded so already-active alerts re-seed without pushing.
            actor
                .tell(crate::follow::SetSelf("a".into(), None))
                .await
                .unwrap();
            actor
                .tell(mesh::MeshEvent::Lease(mesh::LeaseState {
                    holder: Some(mesh::EngineId("b".into())),
                    since_ms: 0,
                    reason: "other".into(),
                }))
                .await
                .unwrap();
            actor
                .tell(mesh::MeshEvent::Lease(mesh::LeaseState {
                    holder: Some(mesh::EngineId("a".into())),
                    since_ms: 1,
                    reason: "elected".into(),
                }))
                .await
                .unwrap();
            // Restore mock mesh handle (since sync_mesh stopped real mesh uplink if any).
            let (mesh_h2, mut mesh_rx2) = mock_handle(CAP_PUSH);
            ctx.lock().mesh_uplink = Some(mesh_h2);
            actor
                .tell(Alerts(vec![AlertNote::bare(
                    "already-active@99",
                    EVENT_NEEDS_YOU,
                )]))
                .await
                .unwrap();
            let _ = actor.ask(Status).await.unwrap();
            assert!(
                mesh_rx2.try_recv().is_err(),
                "first Alerts after lease gain must seed without pushing"
            );
        }

        #[tokio::test]
        async fn set_push_and_set_push_enabled_update_state_and_never_leak_tokens() {
            let eng = identity();
            let mesh_id = identity();
            let ctx = test_ctx("wss://relay.test", Some(eng.clone()), Some(mesh_id.clone()));
            let dev_key = [0x66u8; 32];
            let dev_id = device_id(&dev_key);
            ctx.lock()
                .devices
                .insert(active_row(dev_key, "iPhone", None));
            let (tx, _rx) = mpsc::channel(1);
            ctx.lock().mesh_conns.insert(
                1,
                ConnHandle {
                    device: Some(dev_key),
                    pending_key: None,
                    inbound: tx,
                    cancel: CancellationToken::new(),
                },
            );
            let (mesh_h, _mesh_rx) = mock_handle(CAP_PUSH);
            ctx.lock().mesh_uplink = Some(mesh_h);
            let dir = tempfile::tempdir().unwrap();
            let actor = spawn_actor(ctx.clone(), dir.path().join("config.yaml"), true);

            // Register APNs token.
            let state = actor
                .ask(SetPush {
                    key: dev_key,
                    reg: Some(PushRegistration {
                        family: FAMILY_APNS,
                        token: "CC".repeat(32),
                        app: "io.theuth.ios".into(),
                        sandbox: true,
                        keys: None,
                        turns: None,
                    }),
                })
                .await
                .unwrap();
            assert!(state.enabled && state.relay_push);
            assert_eq!(
                ctx.lock()
                    .devices
                    .by_id(&dev_id)
                    .unwrap()
                    .push
                    .as_ref()
                    .unwrap()
                    .via,
                mesh_id.id
            );

            // DeviceInfo / LinkStatus expose `push: true` and NEVER contain the token string.
            let status = actor.ask(Status).await.unwrap();
            assert!(status.push);
            assert!(status.devices[0].push);
            let status_json = serde_json::to_string(&status).unwrap();
            assert!(!status_json.contains(&"cc".repeat(32)));
            let infos = actor.ask(DevicesList).await.unwrap();
            assert!(infos[0].push);
            assert!(
                !serde_json::to_string(&infos)
                    .unwrap()
                    .contains(&"cc".repeat(32))
            );

            // Toggle link.push off.
            actor.ask(SetPushEnabled { enabled: false }).await.unwrap();
            let status = actor.ask(Status).await.unwrap();
            assert!(!status.push);
            // Clear registration.
            let state = actor
                .ask(SetPush {
                    key: dev_key,
                    reg: None,
                })
                .await
                .unwrap();
            assert!(!state.enabled && state.relay_push);
            assert!(!actor.ask(DevicesList).await.unwrap()[0].push);

            // Unknown device rejected with UNAUTHORIZED.
            let err = actor
                .ask(SetPush {
                    key: [0x99u8; 32],
                    reg: None,
                })
                .await
                .unwrap_err();
            match err {
                kameo::error::SendError::HandlerError(e) => {
                    assert_eq!(e.code, rpc_core::UNAUTHORIZED);
                }
                other => panic!("expected HandlerError, got {other:?}"),
            }
        }

        #[tokio::test]
        async fn push_turns_filter_defaults_and_reregister_flips() {
            let eng = identity();
            let mesh_id = identity();
            let ctx = test_ctx("wss://relay.test", Some(eng.clone()), Some(mesh_id.clone()));

            let key_quiet = [0x71u8; 32];
            let id_quiet = device_id(&key_quiet);
            let tok_quiet = "11".repeat(32);

            let key_default = [0x72u8; 32];
            let id_default = device_id(&key_default);
            let tok_default = "22".repeat(32);

            {
                let mut st = ctx.lock();
                st.devices
                    .insert(active_row(key_quiet, "Quiet iPhone", None));
                st.devices
                    .insert(active_row(key_default, "Default iPhone", None));
            }
            let (mesh_h, mut mesh_rx) = mock_handle(CAP_PUSH);
            ctx.lock().mesh_uplink = Some(mesh_h);

            let dir = tempfile::tempdir().unwrap();
            let actor = spawn_actor(ctx.clone(), dir.path().join("config.yaml"), true);

            // Register quiet device with turns = Some(false) and default device with turns = None.
            actor
                .ask(SetPush {
                    key: key_quiet,
                    reg: Some(PushRegistration {
                        family: FAMILY_APNS,
                        token: tok_quiet.clone(),
                        app: "io.theuth.ios".into(),
                        sandbox: false,
                        keys: None,
                        turns: Some(false),
                    }),
                })
                .await
                .unwrap();
            actor
                .ask(SetPush {
                    key: key_default,
                    reg: Some(PushRegistration {
                        family: FAMILY_APNS,
                        token: tok_default.clone(),
                        app: "io.theuth.ios".into(),
                        sandbox: false,
                        keys: None,
                        turns: None,
                    }),
                })
                .await
                .unwrap();

            assert!(
                !ctx.lock()
                    .devices
                    .by_id(&id_quiet)
                    .unwrap()
                    .push
                    .as_ref()
                    .unwrap()
                    .turns
            );
            assert!(
                ctx.lock()
                    .devices
                    .by_id(&id_default)
                    .unwrap()
                    .push
                    .as_ref()
                    .unwrap()
                    .turns
            );

            let tag_quiet = push_tag(&id_quiet, &tok_quiet);
            let tag_default = push_tag(&id_default, &tok_default);

            let drain_events = |rx: &mut mpsc::Receiver<Message>| -> Vec<([u8; 8], u8)> {
                let mut out = Vec::new();
                while let Ok(Message::Binary(raw)) = rx.try_recv() {
                    let (op, conn, payload) = parse(&raw).unwrap();
                    assert_eq!((op, conn), (OP_PUSH, 0));
                    let mut tag = [0u8; 8];
                    tag.copy_from_slice(&payload[..8]);
                    out.push((tag, payload[9]));
                }
                out
            };

            // Seed empty, then emit NeedsYou + ResponseReady + TurnFailed.
            actor.tell(Alerts(vec![])).await.unwrap();
            actor
                .tell(Alerts(vec![
                    AlertNote::bare("ny@1", EVENT_NEEDS_YOU),
                    AlertNote::bare("rr@1", EVENT_RESPONSE_READY),
                    AlertNote::bare("tf@1", EVENT_TURN_FAILED),
                ]))
                .await
                .unwrap();
            let _ = actor.ask(Status).await.unwrap();

            let sent = drain_events(&mut mesh_rx);
            let quiet_events: Vec<u8> = sent
                .iter()
                .filter(|(t, _)| *t == tag_quiet)
                .map(|(_, e)| *e)
                .collect();
            let default_events: Vec<u8> = sent
                .iter()
                .filter(|(t, _)| *t == tag_default)
                .map(|(_, e)| *e)
                .collect();
            assert_eq!(
                quiet_events,
                vec![EVENT_NEEDS_YOU],
                "turns=false skips Finished-class pushes"
            );
            assert_eq!(
                default_events,
                vec![EVENT_NEEDS_YOU, EVENT_RESPONSE_READY, EVENT_TURN_FAILED],
                "turns=None (default) delivers both NeedsYou and Finished-class pushes"
            );

            // Re-registering the same tokens flips turns on both devices.
            actor
                .ask(SetPush {
                    key: key_quiet,
                    reg: Some(PushRegistration {
                        family: FAMILY_APNS,
                        token: tok_quiet.clone(),
                        app: "io.theuth.ios".into(),
                        sandbox: false,
                        keys: None,
                        turns: Some(true),
                    }),
                })
                .await
                .unwrap();
            actor
                .ask(SetPush {
                    key: key_default,
                    reg: Some(PushRegistration {
                        family: FAMILY_APNS,
                        token: tok_default.clone(),
                        app: "io.theuth.ios".into(),
                        sandbox: false,
                        keys: None,
                        turns: Some(false),
                    }),
                })
                .await
                .unwrap();

            assert!(
                ctx.lock()
                    .devices
                    .by_id(&id_quiet)
                    .unwrap()
                    .push
                    .as_ref()
                    .unwrap()
                    .turns
            );
            assert!(
                !ctx.lock()
                    .devices
                    .by_id(&id_default)
                    .unwrap()
                    .push
                    .as_ref()
                    .unwrap()
                    .turns
            );

            actor
                .tell(Alerts(vec![
                    AlertNote::bare("ny@2", EVENT_NEEDS_YOU),
                    AlertNote::bare("rr@2", EVENT_RESPONSE_READY),
                    AlertNote::bare("tf@2", EVENT_TURN_FAILED),
                ]))
                .await
                .unwrap();
            let _ = actor.ask(Status).await.unwrap();

            let sent2 = drain_events(&mut mesh_rx);
            let quiet_events2: Vec<u8> = sent2
                .iter()
                .filter(|(t, _)| *t == tag_quiet)
                .map(|(_, e)| *e)
                .collect();
            let default_events2: Vec<u8> = sent2
                .iter()
                .filter(|(t, _)| *t == tag_default)
                .map(|(_, e)| *e)
                .collect();
            assert_eq!(
                quiet_events2,
                vec![EVENT_NEEDS_YOU, EVENT_RESPONSE_READY, EVENT_TURN_FAILED],
                "flipped to turns=true now gets Finished-class pushes"
            );
            assert_eq!(
                default_events2,
                vec![EVENT_NEEDS_YOU],
                "flipped to turns=false now skips Finished-class pushes"
            );
        }

        #[tokio::test]
        async fn set_push_succeeds_without_relay_or_cap_push_and_drops_silently() {
            let eng = identity();
            let mesh_id = identity();
            let ctx = test_ctx("wss://relay.test", Some(eng.clone()), Some(mesh_id.clone()));
            let dev_key = [0x88u8; 32];
            let dev_id = device_id(&dev_key);
            ctx.lock()
                .devices
                .insert(active_row(dev_key, "Phone", None));

            let dir = tempfile::tempdir().unwrap();
            let actor = spawn_actor(ctx.clone(), dir.path().join("config.yaml"), true);

            // 1. No relay uplink connected at all: registration still succeeds and stores the row.
            let state = actor
                .ask(SetPush {
                    key: dev_key,
                    reg: Some(PushRegistration {
                        family: FAMILY_FCM,
                        token: "fid-offline".into(),
                        app: "io.theuth.android".into(),
                        sandbox: false,
                        keys: None,
                        turns: Some(false),
                    }),
                })
                .await
                .unwrap();
            assert!(state.enabled);
            assert!(!state.relay_push);
            let stored = ctx
                .lock()
                .devices
                .by_id(&dev_id)
                .unwrap()
                .push
                .clone()
                .unwrap();
            assert_eq!(stored.token, "fid-offline");
            assert!(!stored.turns);

            // Alerts with no uplink drop silently.
            actor.tell(Alerts(vec![])).await.unwrap();
            actor
                .tell(Alerts(vec![AlertNote::bare(
                    "no-uplink@1",
                    EVENT_NEEDS_YOU,
                )]))
                .await
                .unwrap();
            let _ = actor.ask(Status).await.unwrap();

            // 2. Relay connected without CAP_PUSH (caps == 0): re-register succeeds and stores,
            //    and Alerts drops silently without sending any frame.
            let (no_push_h, mut no_push_rx) = mock_handle(0);
            let warned_flag = no_push_h.warned_no_push.clone();
            ctx.lock().mesh_uplink = Some(no_push_h);

            let state2 = actor
                .ask(SetPush {
                    key: dev_key,
                    reg: Some(PushRegistration {
                        family: FAMILY_FCM,
                        token: "fid-no-cap".into(),
                        app: "io.theuth.android".into(),
                        sandbox: false,
                        keys: None,
                        turns: Some(true),
                    }),
                })
                .await
                .unwrap();
            assert!(state2.enabled);
            assert!(!state2.relay_push);
            let stored2 = ctx
                .lock()
                .devices
                .by_id(&dev_id)
                .unwrap()
                .push
                .clone()
                .unwrap();
            assert_eq!(stored2.token, "fid-no-cap");
            assert!(stored2.turns);

            actor
                .tell(Alerts(vec![AlertNote::bare("no-cap@2", EVENT_NEEDS_YOU)]))
                .await
                .unwrap();
            let _ = actor.ask(Status).await.unwrap();
            assert!(
                no_push_rx.try_recv().is_err(),
                "must not send OP_PUSH when relay lacks CAP_PUSH"
            );
            assert!(warned_flag.load(std::sync::atomic::Ordering::Relaxed));
        }

        #[tokio::test]
        async fn rich_alert_emits_e2e_encrypted_v2_push_frame() {
            let eng = identity();
            let mesh_id = identity();
            let ctx = test_ctx("wss://relay.test", Some(eng.clone()), Some(mesh_id.clone()));
            let (mesh_h, mut mesh_rx) = mock_handle(CAP_PUSH);
            ctx.lock().mesh_uplink = Some(mesh_h);

            let dev_kp = Builder::new(params("NK").unwrap())
                .generate_keypair()
                .unwrap();
            let dev_priv: [u8; 32] = dev_kp.private.try_into().unwrap();
            let dev_pub: [u8; 32] = dev_kp.public.try_into().unwrap();
            let token = "cc".repeat(32);
            ctx.lock().devices.insert(active_row(
                dev_pub,
                "Phone",
                Some(PushReg {
                    family: FAMILY_APNS,
                    token: token.clone(),
                    app: "io.theuth.ios".into(),
                    flags: FLAG_APNS_SANDBOX,
                    keys: None,
                    via: mesh_id.id.clone(),
                    at_ms: 1,
                    turns: true,
                }),
            ));

            let dir = tempfile::tempdir().unwrap();
            let actor = spawn_actor(ctx.clone(), dir.path().join("config.yaml"), true);
            actor.tell(Alerts(vec![])).await.unwrap();
            actor
                .tell(Alerts(vec![AlertNote {
                    id: "finished:s1:9@100".into(),
                    event: EVENT_RESPONSE_READY,
                    session: Some("s1".into()),
                    turn: Some("9".into()),
                    attention: None,
                    title_name: Some("Nightly build".into()),
                    subtitle: Some("theuth".into()),
                    body: Some("Done!\n```sh\ncargo test\n```".into()),
                    suppressed: false,
                }]))
                .await
                .unwrap();

            let Message::Binary(raw) = tokio::time::timeout(Duration::from_secs(2), mesh_rx.recv())
                .await
                .unwrap()
                .unwrap()
            else {
                panic!("binary frame");
            };
            let (op, conn, payload) = parse(&raw).unwrap();
            assert_eq!((op, conn), (OP_PUSH, 0));
            let rec = &payload[8..];
            assert_eq!(rec[0], RECORD_VERSION_V2);
            assert_eq!(rec[1], EVENT_RESPONSE_READY);
            let app_len = usize::from(rec[4]);
            let tok_len = usize::from(u16::from_le_bytes([rec[5 + app_len], rec[6 + app_len]]));
            let tok_end = 7 + app_len + tok_len;
            let meta_len = usize::from(u16::from_le_bytes([rec[tok_end], rec[tok_end + 1]]));
            let meta_raw = &rec[tok_end + 2..tok_end + 2 + meta_len];
            let meta: PushMeta = serde_json::from_slice(meta_raw).unwrap();
            assert_eq!(meta.session.as_deref(), Some("s1"));
            assert_eq!(meta.turn.as_deref(), Some("9"));
            assert_eq!(meta.attention, None);
            assert_eq!(meta.engine.as_deref(), Some(mesh_id.id.as_str()));

            let keys = PushAlertKeys::derive_device(&dev_priv, &mesh_id.public).unwrap();
            let dec = keys
                .open(CATEGORY_RESPONSE_READY, meta.enc.as_deref().unwrap())
                .unwrap();
            assert_eq!(dec.title, "theuth · Nightly build");
            assert_eq!(dec.subtitle.as_deref(), Some("theuth"));
            assert_eq!(dec.body, "Done! [code]");
        }

        #[tokio::test]
        async fn suppressed_response_ready_sends_nothing_across_multiple_devices_and_never_replays_after_call()
         {
            let eng = identity();
            let mesh_id = identity();
            let ctx = test_ctx("wss://relay.test", Some(eng), Some(mesh_id.clone()));
            let (mesh_h, mut mesh_rx) = mock_handle(CAP_PUSH);
            ctx.lock().mesh_uplink = Some(mesh_h);

            // Pair three distinct devices (e.g. iPhone in call, iPad, second phone).
            for (i, name) in ["iPhone", "iPad", "WorkPhone"].into_iter().enumerate() {
                let kp = Builder::new(params("NK").unwrap())
                    .generate_keypair()
                    .unwrap();
                let pub_key: [u8; 32] = kp.public.try_into().unwrap();
                let token = format!("{:02x}", i + 1).repeat(32);
                ctx.lock().devices.insert(active_row(
                    pub_key,
                    name,
                    Some(PushReg {
                        family: FAMILY_APNS,
                        token,
                        app: "io.theuth.ios".into(),
                        flags: FLAG_APNS_SANDBOX,
                        keys: None,
                        via: mesh_id.id.clone(),
                        at_ms: 1,
                        turns: true,
                    }),
                ));
            }

            let dir = tempfile::tempdir().unwrap();
            let actor = spawn_actor(ctx.clone(), dir.path().join("config.yaml"), true);
            actor.tell(Alerts(vec![])).await.unwrap();

            // 1. Reply finishes while one device is in an active Talk call on session s1:
            //    NO device (neither the caller nor the other two paired devices) may receive OP_PUSH.
            let suppressed_note = AlertNote {
                id: "finished:s1:1@100".into(),
                event: EVENT_RESPONSE_READY,
                session: Some("s1".into()),
                turn: Some("1".into()),
                body: Some("Spoken during the call.".into()),
                suppressed: true,
                ..AlertNote::default()
            };
            actor
                .tell(Alerts(vec![suppressed_note.clone()]))
                .await
                .unwrap();
            tokio::task::yield_now().await;
            assert!(
                mesh_rx.try_recv().is_err(),
                "suppressed response_ready must not push to any paired device"
            );

            // 2. Call ends while `finished:s1:1@100` is still in roster, and a DIFFERENT session `s2` finishes:
            //    `s1`'s already-spoken turn must NOT retroactively push, while `s2` pushes to all 3 devices.
            let stale_s1 = AlertNote {
                suppressed: false,
                ..suppressed_note
            };
            let other_s2 = AlertNote {
                id: "finished:s2:1@200".into(),
                event: EVENT_RESPONSE_READY,
                session: Some("s2".into()),
                turn: Some("1".into()),
                body: Some("Different session reply.".into()),
                suppressed: false,
                ..AlertNote::default()
            };
            actor.tell(Alerts(vec![stale_s1, other_s2])).await.unwrap();

            let mut pushed_sessions = Vec::new();
            for _ in 0..3 {
                let Message::Binary(raw) =
                    tokio::time::timeout(Duration::from_secs(2), mesh_rx.recv())
                        .await
                        .expect("expected push for s2 on each paired device")
                        .unwrap()
                else {
                    panic!("binary frame");
                };
                let (op, conn, payload) = parse(&raw).unwrap();
                assert_eq!((op, conn), (OP_PUSH, 0));
                let rec = &payload[8..];
                let app_len = usize::from(rec[4]);
                let tok_len = usize::from(u16::from_le_bytes([rec[5 + app_len], rec[6 + app_len]]));
                let tok_end = 7 + app_len + tok_len;
                let meta_len = usize::from(u16::from_le_bytes([rec[tok_end], rec[tok_end + 1]]));
                let meta: PushMeta =
                    serde_json::from_slice(&rec[tok_end + 2..tok_end + 2 + meta_len]).unwrap();
                pushed_sessions.push(meta.session);
            }
            assert_eq!(
                pushed_sessions,
                vec![Some("s2".into()), Some("s2".into()), Some("s2".into())]
            );
            assert!(
                mesh_rx.try_recv().is_err(),
                "stale suppressed turn from s1 must not replay after call ends"
            );

            // 3. A NEW turn finishes on s1 after the call ended: now it pushes to all 3 devices.
            let post_call_s1 = AlertNote {
                id: "finished:s1:2@300".into(),
                event: EVENT_RESPONSE_READY,
                session: Some("s1".into()),
                turn: Some("2".into()),
                body: Some("Reply after hangup.".into()),
                suppressed: false,
                ..AlertNote::default()
            };
            actor.tell(Alerts(vec![post_call_s1])).await.unwrap();
            for _ in 0..3 {
                let Message::Binary(raw) =
                    tokio::time::timeout(Duration::from_secs(2), mesh_rx.recv())
                        .await
                        .expect("expected post-call push on each paired device")
                        .unwrap()
                else {
                    panic!("binary frame");
                };
                let (op, conn, _) = parse(&raw).unwrap();
                assert_eq!((op, conn), (OP_PUSH, 0));
            }
        }
    }
}
