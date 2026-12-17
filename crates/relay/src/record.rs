//! Versioned binary push record codec shared by `0x05 PUSH` frames and `POST /push/v1`
//! (design doc 42 §4.3, contract §2.3).
//!
//! Layout (all integers little-endian):
//! ```text
//! offset 0:           ver: u8      (must be 1)
//! offset 1:           event: u8    (1 = Response ready, 2 = Needs you, 3 = Turn failed, 4 = Widget reload)
//! offset 2:           family: u8   (1 = APNs, 2 = FCM; 3 = UnifiedPush reserved/invalid on wire)
//! offset 3:           flags: u8    (bit 0 = APNs sandbox; must be 0 for FCM; bits 1..=7 must be 0)
//! offset 4:           app_len: u8  (1..=155)
//! offset 5:           app: [u8; app_len]  ([A-Za-z0-9._-]+)
//! offset 5 + app_len: tok_len: u16 LE     (APNs alert: exact 32; APNs widget: 1..=256; FCM: 1..=512 printable ASCII 0x21..=0x7e)
//! offset 7 + app_len: token: [u8; tok_len]
//! ```

use std::fmt;

use sha2::{Digest, Sha256};

/// Record wire format version.
pub const VERSION: u8 = 1;
/// Maximum valid encoded record length: `7 + 155 + 512`.
pub const MAX_RECORD_LEN: usize = 674;
/// Maximum `app` identifier length in bytes.
pub const MAX_APP_LEN: usize = 155;
/// Exact APNs raw device token length in bytes for alert pushes.
pub const APNS_TOKEN_LEN: usize = 32;
/// Maximum raw APNs WidgetKit push token length in bytes (variable length per Apple WidgetPushHandler).
pub const MAX_APNS_WIDGET_TOKEN_LEN: usize = 256;
/// Maximum FCM Firebase Installation ID length in bytes.
pub const MAX_FCM_TOKEN_LEN: usize = 512;

/// Event 1: Response ready.
pub const EVENT_RESPONSE_READY: u8 = 1;
/// Event 2: Needs you.
pub const EVENT_NEEDS_YOU: u8 = 2;
/// Event 3: Turn failed.
pub const EVENT_TURN_FAILED: u8 = 3;
/// Event 4: WidgetKit content-changed reload (`apns-push-type: widgets`, topic `<bundle>.push-type.widgets`).
pub const EVENT_WIDGET_RELOAD: u8 = 4;

/// Suffix required by APNs on `apns-topic` for `apns-push-type: widgets`.
pub const WIDGETS_TOPIC_SUFFIX: &str = ".push-type.widgets";

/// Family 1: Apple Push Notification service.
pub const FAMILY_APNS: u8 = 1;
/// Family 2: Firebase Cloud Messaging (HTTP v1, `fid` target).
pub const FAMILY_FCM: u8 = 2;

/// `flags` bit 0: send to APNs sandbox (`api.sandbox.push.apple.com`).
pub const FLAG_APNS_SANDBOX: u8 = 0x01;

/// Fixed notification title for every push event.
pub const NOTIFICATION_TITLE: &str = "theuth";

/// A validated push notification record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Event code (`1`, `2`, `3`, or `4` for WidgetKit reload).
    pub event: u8,
    /// Provider family (`1` = APNs, `2` = FCM).
    pub family: u8,
    /// Flags byte (bit 0 = APNs sandbox; always `0` for FCM).
    pub flags: u8,
    /// Bundle ID (APNs `apns-topic`) or Android package (`restricted_package_name`).
    pub app: String,
    /// Raw 32-byte APNs device token (or 1..=256-byte WidgetKit token) or printable ASCII FCM FID.
    pub token: Vec<u8>,
}

/// Errors produced when decoding or validating a push record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// First byte (`ver`) was not `1`.
    UnsupportedVersion(u8),
    /// Any other structural or semantic validation failure.
    Malformed(&'static str),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(v) => write!(f, "unsupported push record version {v}"),
            Self::Malformed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Check whether `app` matches `[A-Za-z0-9._-]{1,155}`.
pub fn is_valid_app(app: &[u8]) -> bool {
    !app.is_empty()
        && app.len() <= MAX_APP_LEN
        && app
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Decode and strictly validate a binary push record.
pub fn decode(bytes: &[u8]) -> Result<Record, DecodeError> {
    if bytes.is_empty() {
        return Err(DecodeError::Malformed("empty record"));
    }
    if bytes[0] != VERSION {
        return Err(DecodeError::UnsupportedVersion(bytes[0]));
    }
    if bytes.len() > MAX_RECORD_LEN {
        return Err(DecodeError::Malformed("record exceeds 674 bytes"));
    }
    if bytes.len() < 7 {
        return Err(DecodeError::Malformed("truncated record header"));
    }

    let event = bytes[1];
    if !matches!(
        event,
        EVENT_RESPONSE_READY | EVENT_NEEDS_YOU | EVENT_TURN_FAILED | EVENT_WIDGET_RELOAD
    ) {
        return Err(DecodeError::Malformed("invalid event"));
    }

    let family = bytes[2];
    let flags = bytes[3];
    match family {
        FAMILY_APNS => {
            if flags & !FLAG_APNS_SANDBOX != 0 {
                return Err(DecodeError::Malformed("unknown flag bits set"));
            }
        }
        FAMILY_FCM => {
            if event == EVENT_WIDGET_RELOAD {
                return Err(DecodeError::Malformed("widget reload is apns-only"));
            }
            if flags != 0 {
                return Err(DecodeError::Malformed("flags must be 0 for fcm"));
            }
        }
        _ => return Err(DecodeError::Malformed("invalid family")),
    }

    let app_len = usize::from(bytes[4]);
    if app_len == 0 || app_len > MAX_APP_LEN {
        return Err(DecodeError::Malformed("invalid app_len"));
    }
    if bytes.len() < 7 + app_len {
        return Err(DecodeError::Malformed("truncated app or token length"));
    }

    let app_bytes = &bytes[5..5 + app_len];
    if !is_valid_app(app_bytes) {
        return Err(DecodeError::Malformed("invalid app characters"));
    }
    let app = std::str::from_utf8(app_bytes)
        .map_err(|_| DecodeError::Malformed("non-utf8 app"))?
        .to_owned();

    let tok_len = usize::from(u16::from_le_bytes([bytes[5 + app_len], bytes[6 + app_len]]));
    if bytes.len() != 7 + app_len + tok_len {
        return Err(DecodeError::Malformed("record length mismatch"));
    }

    let token_bytes = &bytes[7 + app_len..];
    match family {
        FAMILY_APNS if event == EVENT_WIDGET_RELOAD => {
            if tok_len == 0 || tok_len > MAX_APNS_WIDGET_TOKEN_LEN {
                return Err(DecodeError::Malformed(
                    "apns widget token must be 1..=256 bytes",
                ));
            }
        }
        FAMILY_APNS => {
            if tok_len != APNS_TOKEN_LEN {
                return Err(DecodeError::Malformed("apns token must be 32 bytes"));
            }
        }
        FAMILY_FCM => {
            if tok_len == 0 || tok_len > MAX_FCM_TOKEN_LEN {
                return Err(DecodeError::Malformed("invalid fcm token length"));
            }
            if !token_bytes.iter().all(|b| (0x21..=0x7e).contains(b)) {
                return Err(DecodeError::Malformed("fcm token must be printable ascii"));
            }
        }
        _ => unreachable!("checked above"),
    }

    Ok(Record {
        event,
        family,
        flags,
        app,
        token: token_bytes.to_vec(),
    })
}

impl Record {
    /// Validate and encode this record to its canonical binary wire format.
    pub fn encode(&self) -> Result<Vec<u8>, DecodeError> {
        if !matches!(
            self.event,
            EVENT_RESPONSE_READY | EVENT_NEEDS_YOU | EVENT_TURN_FAILED | EVENT_WIDGET_RELOAD
        ) {
            return Err(DecodeError::Malformed("invalid event"));
        }
        match self.family {
            FAMILY_APNS => {
                if self.flags & !FLAG_APNS_SANDBOX != 0 {
                    return Err(DecodeError::Malformed("unknown flag bits set"));
                }
                if self.event == EVENT_WIDGET_RELOAD {
                    if self.token.is_empty() || self.token.len() > MAX_APNS_WIDGET_TOKEN_LEN {
                        return Err(DecodeError::Malformed(
                            "apns widget token must be 1..=256 bytes",
                        ));
                    }
                } else if self.token.len() != APNS_TOKEN_LEN {
                    return Err(DecodeError::Malformed("apns token must be 32 bytes"));
                }
            }
            FAMILY_FCM => {
                if self.event == EVENT_WIDGET_RELOAD {
                    return Err(DecodeError::Malformed("widget reload is apns-only"));
                }
                if self.flags != 0 {
                    return Err(DecodeError::Malformed("flags must be 0 for fcm"));
                }
                if self.token.is_empty() || self.token.len() > MAX_FCM_TOKEN_LEN {
                    return Err(DecodeError::Malformed("invalid fcm token length"));
                }
                if !self.token.iter().all(|b| (0x21..=0x7e).contains(b)) {
                    return Err(DecodeError::Malformed("fcm token must be printable ascii"));
                }
            }
            _ => return Err(DecodeError::Malformed("invalid family")),
        }
        if !is_valid_app(self.app.as_bytes()) {
            return Err(DecodeError::Malformed("invalid app"));
        }

        let mut out = Vec::with_capacity(7 + self.app.len() + self.token.len());
        out.push(VERSION);
        out.push(self.event);
        out.push(self.family);
        out.push(self.flags);
        out.push(self.app.len() as u8);
        out.extend_from_slice(self.app.as_bytes());
        out.extend_from_slice(&(self.token.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.token);
        Ok(out)
    }

    /// Whether this record targets the APNs sandbox environment.
    pub fn sandbox(&self) -> bool {
        self.family == FAMILY_APNS && (self.flags & FLAG_APNS_SANDBOX != 0)
    }

    /// Whether this record is an APNs WidgetKit push (`apns-push-type: widgets`).
    pub fn is_widget(&self) -> bool {
        self.family == FAMILY_APNS && self.event == EVENT_WIDGET_RELOAD
    }

    /// Base bundle ID used for route lookup (strips `.push-type.widgets` for widget records).
    pub fn route_app(&self) -> &str {
        if self.is_widget() {
            self.app
                .strip_suffix(WIDGETS_TOPIC_SUFFIX)
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.app)
        } else {
            &self.app
        }
    }

    /// Wire `apns-topic` header value (`<bundle id>.push-type.widgets` for widget pushes).
    pub fn apns_topic(&self) -> String {
        if self.is_widget() {
            if self.app.ends_with(WIDGETS_TOPIC_SUFFIX) {
                self.app.clone()
            } else {
                format!("{}{}", self.app, WIDGETS_TOPIC_SUFFIX)
            }
        } else {
            self.app.clone()
        }
    }

    /// Wire `apns-push-type` header value (`"widgets"` or `"alert"`).
    pub fn apns_push_type(&self) -> &'static str {
        if self.is_widget() { "widgets" } else { "alert" }
    }

    /// Fixed notification body text for this event (contract §2.3).
    pub fn body_text(&self) -> &'static str {
        match self.event {
            EVENT_RESPONSE_READY => "Response ready",
            EVENT_NEEDS_YOU => "Needs you",
            EVENT_TURN_FAILED => "Turn failed",
            _ => "Response ready",
        }
    }

    /// Collapse ID / Android tag (`e1`, `e2`, `e3`, or `w` for widget reloads).
    pub fn collapse_id(&self) -> &'static str {
        match self.event {
            EVENT_RESPONSE_READY => "e1",
            EVENT_NEEDS_YOU => "e2",
            EVENT_TURN_FAILED => "e3",
            EVENT_WIDGET_RELOAD => "w",
            _ => "e1",
        }
    }

    /// Android notification channel id (`turns` or `needs_you`).
    pub fn fcm_channel(&self) -> &'static str {
        match self.event {
            EVENT_NEEDS_YOU => "needs_you",
            _ => "turns",
        }
    }

    /// Lowercase hex encoding of the raw APNs device token.
    pub fn apns_token_hex(&self) -> String {
        hex::encode(&self.token)
    }

    /// Printable ASCII FCM Firebase Installation ID.
    pub fn fcm_fid(&self) -> &str {
        std::str::from_utf8(&self.token).unwrap_or("")
    }

    /// SHA-256 digest of the token bytes (used for per-token rate-limit buckets).
    pub fn token_hash(&self) -> [u8; 32] {
        Sha256::digest(&self.token).into()
    }

    /// Log-safe 4-hex-char prefix of `SHA-256(token)`.
    pub fn token_log_prefix(&self) -> String {
        let h = self.token_hash();
        hex::encode(&h[..2])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contract §2.3 exact wire test vector.
    #[test]
    fn contract_test_vector_apns() {
        let rec = Record {
            event: EVENT_RESPONSE_READY,
            family: FAMILY_APNS,
            flags: FLAG_APNS_SANDBOX,
            app: "io.theuth.ios".into(),
            token: vec![0xaa; 32],
        };
        let encoded = rec.encode().unwrap();
        assert_eq!(encoded.len(), 52);

        let mut expected = vec![0x01, 0x01, 0x01, 0x01, 0x0d];
        expected.extend_from_slice(b"io.theuth.ios");
        expected.extend_from_slice(&[0x20, 0x00]);
        expected.extend_from_slice(&[0xaa; 32]);
        assert_eq!(encoded, expected);

        let decoded = decode(&expected).unwrap();
        assert_eq!(decoded, rec);
        assert!(decoded.sandbox());
        assert_eq!(decoded.body_text(), "Response ready");
        assert_eq!(decoded.collapse_id(), "e1");
        assert_eq!(decoded.apns_token_hex(), "aa".repeat(32));
    }

    #[test]
    fn fcm_roundtrip_and_max_size() {
        let rec = Record {
            event: EVENT_NEEDS_YOU,
            family: FAMILY_FCM,
            flags: 0,
            app: "a".repeat(MAX_APP_LEN),
            token: vec![b'~'; MAX_FCM_TOKEN_LEN],
        };
        let bytes = rec.encode().unwrap();
        assert_eq!(bytes.len(), MAX_RECORD_LEN);
        let dec = decode(&bytes).unwrap();
        assert_eq!(dec, rec);
        assert!(!dec.sandbox());
        assert_eq!(dec.body_text(), "Needs you");
        assert_eq!(dec.collapse_id(), "e2");
        assert_eq!(dec.fcm_channel(), "needs_you");

        let rec3 = Record {
            event: EVENT_TURN_FAILED,
            family: FAMILY_FCM,
            flags: 0,
            app: "io.theuth.android".into(),
            token: b"fcm-fid-123".to_vec(),
        };
        let dec3 = decode(&rec3.encode().unwrap()).unwrap();
        assert_eq!(dec3.body_text(), "Turn failed");
        assert_eq!(dec3.collapse_id(), "e3");
        assert_eq!(dec3.fcm_channel(), "turns");
        assert_eq!(dec3.fcm_fid(), "fcm-fid-123");
    }

    #[test]
    fn reject_table() {
        let valid_apns = Record {
            event: 1,
            family: 1,
            flags: 0,
            app: "io.theuth.ios".into(),
            token: vec![0x11; 32],
        }
        .encode()
        .unwrap();

        // Empty
        assert_eq!(decode(&[]), Err(DecodeError::Malformed("empty record")));

        // Wrong versions
        for ver in [0u8, 2, 255] {
            let mut b = valid_apns.clone();
            b[0] = ver;
            assert_eq!(decode(&b), Err(DecodeError::UnsupportedVersion(ver)));
        }

        // Truncated header
        assert!(matches!(
            decode(&[1, 1, 1, 0, 1, b'a']),
            Err(DecodeError::Malformed(_))
        ));

        // Invalid events
        for ev in [0u8, 5, 255] {
            let mut b = valid_apns.clone();
            b[1] = ev;
            assert!(matches!(decode(&b), Err(DecodeError::Malformed(_))), "ev={ev}");
        }

        // Widget reload rejected for FCM
        let fcm_widget = vec![1, EVENT_WIDGET_RELOAD, FAMILY_FCM, 0, 1, b'a', 1, 0, b'x'];
        assert!(matches!(decode(&fcm_widget), Err(DecodeError::Malformed(_))));

        // Widget reload APNs token length bounds (0 and 257 rejected)
        for tlen in [0u16, 257] {
            let mut b = vec![1, EVENT_WIDGET_RELOAD, FAMILY_APNS, 0, 1, b'a'];
            b.extend_from_slice(&tlen.to_le_bytes());
            b.extend_from_slice(&vec![0xaa; tlen as usize]);
            assert!(
                matches!(decode(&b), Err(DecodeError::Malformed(_))),
                "widget tlen={tlen}"
            );
        }

        // Invalid families (including 3 = reserved UnifiedPush)
        for fam in [0u8, 3, 4, 255] {
            let mut b = valid_apns.clone();
            b[2] = fam;
            assert!(matches!(decode(&b), Err(DecodeError::Malformed(_))), "fam={fam}");
        }

        // APNs unknown flag bits
        for fl in [0x02u8, 0x03, 0x80, 0xff] {
            let mut b = valid_apns.clone();
            b[3] = fl;
            assert!(matches!(decode(&b), Err(DecodeError::Malformed(_))), "fl={fl:#x}");
        }

        // FCM with sandbox flag set -> rejected
        let mut fcm_sandbox = vec![1, 1, 2, 1, 1, b'a', 1, 0, b'x'];
        assert!(matches!(decode(&fcm_sandbox), Err(DecodeError::Malformed(_))));
        fcm_sandbox[3] = 0;
        assert!(decode(&fcm_sandbox).is_ok());

        // app_len == 0 or > 155
        let zero_app = vec![1, 1, 2, 0, 0, 1, 0, b'x'];
        assert!(matches!(decode(&zero_app), Err(DecodeError::Malformed(_))));
        let mut long_app = vec![1, 1, 2, 0, 156];
        long_app.extend_from_slice(&[b'a'; 156]);
        long_app.extend_from_slice(&1u16.to_le_bytes());
        long_app.push(b'x');
        assert!(matches!(decode(&long_app), Err(DecodeError::Malformed(_))));

        // Invalid app characters (space, slash, NUL, non-ASCII)
        for bad in [b' ', b'/', b'\0', b'@', 0x80] {
            let b = vec![1, 1, 2, 0, 1, bad, 1, 0, b'x'];
            assert!(matches!(decode(&b), Err(DecodeError::Malformed(_))), "bad={bad:#x}");
        }

        // APNs token length != 32 (31 and 33)
        for tlen in [0u16, 31, 33] {
            let mut b = vec![1, 1, 1, 0, 1, b'a'];
            b.extend_from_slice(&tlen.to_le_bytes());
            b.extend_from_slice(&vec![0xaa; tlen as usize]);
            assert!(matches!(decode(&b), Err(DecodeError::Malformed(_))), "apns tlen={tlen}");
        }

        // FCM token length 0 or 513
        for tlen in [0u16, 513] {
            let mut b = vec![1, 1, 2, 0, 1, b'a'];
            b.extend_from_slice(&tlen.to_le_bytes());
            b.extend_from_slice(&vec![b'x'; tlen as usize]);
            assert!(matches!(decode(&b), Err(DecodeError::Malformed(_))), "fcm tlen={tlen}");
        }

        // FCM non-printable ASCII (space 0x20, DEL 0x7f, newline, 0x80)
        for bad in [0x00u8, 0x0a, 0x20, 0x7f, 0x80] {
            let b = vec![1, 1, 2, 0, 1, b'a', 1, 0, bad];
            assert!(matches!(decode(&b), Err(DecodeError::Malformed(_))), "fcm bad={bad:#x}");
        }

        // Trailing byte
        let mut trailing = valid_apns.clone();
        trailing.push(0);
        assert!(matches!(decode(&trailing), Err(DecodeError::Malformed(_))));

        // Truncated token
        let truncated = &valid_apns[..valid_apns.len() - 1];
        assert!(matches!(decode(truncated), Err(DecodeError::Malformed(_))));

        // Exceeds 674 bytes
        let over = vec![1; MAX_RECORD_LEN + 1];
        assert!(matches!(decode(&over), Err(DecodeError::Malformed(_))));
    }

    #[test]
    fn widget_reload_roundtrip_variable_token_and_topic() {
        let rec = Record {
            event: EVENT_WIDGET_RELOAD,
            family: FAMILY_APNS,
            flags: FLAG_APNS_SANDBOX,
            app: "io.theuth.ios".into(),
            token: vec![0x77; 80], // variable-length WidgetKit token (>32 bytes)
        };
        let raw = rec.encode().unwrap();
        let dec = decode(&raw).unwrap();
        assert_eq!(dec, rec);
        assert!(dec.is_widget());
        assert!(dec.sandbox());
        assert_eq!(dec.apns_push_type(), "widgets");
        assert_eq!(dec.apns_topic(), "io.theuth.ios.push-type.widgets");
        assert_eq!(dec.route_app(), "io.theuth.ios");
        assert_eq!(dec.collapse_id(), "w");

        // Explicit suffixed topic does not double-append and still resolves base route_app.
        let rec_suffixed = Record {
            event: EVENT_WIDGET_RELOAD,
            family: FAMILY_APNS,
            flags: 0,
            app: "io.theuth.ios.push-type.widgets".into(),
            token: vec![0x88; 32],
        };
        let dec2 = decode(&rec_suffixed.encode().unwrap()).unwrap();
        assert!(!dec2.sandbox());
        assert_eq!(dec2.apns_topic(), "io.theuth.ios.push-type.widgets");
        assert_eq!(dec2.route_app(), "io.theuth.ios");
    }
}
