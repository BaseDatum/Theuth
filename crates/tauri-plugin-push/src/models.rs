//! Wire types and constants for `tauri-plugin-push` (design 42 §6.2–§6.3).
//!
//! Shared across desktop, iOS, and Android implementations and tested against the exact JSON
//! contract expected by `crates/desktop/ui/src/lib/push.ts`.

use serde::{Deserialize, Serialize};

/// APNs push family identifier (`42-push-contract.md` §2.3 / §6.2).
pub const FAMILY_APNS: u8 = 1;

/// FCM (Firebase Installation ID) push family identifier (`42-push-contract.md` §2.3 / §6.2).
pub const FAMILY_FCM: u8 = 2;

/// Tauri event emitted whenever APNs or FCM delivers a fresh or rotated token/FID.
pub const EVENT_PUSH_TOKEN: &str = "push-token";

/// Tauri event emitted when the user opens or foregrounds the app by tapping a push notification.
pub const EVENT_PUSH_TAPPED: &str = "push-tapped";

/// Platform push registration token returned by `plugin:push|register` and emitted on `push-token`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTokenPayload {
    /// Push transport family: `1` for APNs, `2` for FCM.
    pub family: u8,
    /// Platform token: 64 lowercase hex characters for APNs, ASCII Firebase Installation ID for FCM.
    pub token: String,
    /// Application identifier: iOS bundle identifier or Android package name.
    pub app: String,
    /// Whether the token targets the APNs sandbox environment (`false` on Android/FCM).
    pub sandbox: bool,
}

/// Notification permission state reported by `plugin:push|status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PushPermission {
    /// The OS granted notification permission.
    Granted,
    /// The user denied notification permission.
    Denied,
    /// Permission has not been decided yet.
    Prompt,
    /// Permission state is unavailable (e.g. desktop stub or unsupported build).
    Unknown,
}

/// Push capability, permission, and registration state returned by `plugin:push|status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushStatusPayload {
    /// Whether remote push registration is supported in this build/runtime.
    pub supported: bool,
    /// Current OS notification permission state.
    pub permission: PushPermission,
    /// Whether a token is currently registered and cached.
    pub registered: bool,
    /// Currently cached token payload, if registered.
    pub token: Option<PushTokenPayload>,
}

/// Encode raw APNs device token bytes (`NSData`) to the contract's 64 lowercase hex characters.
///
/// Returns `None` if `bytes` is not exactly 32 bytes (contract §2.3 / §5.4).
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn encode_apns_token(bytes: &[u8]) -> Option<String> {
    if bytes.len() != 32 {
        tracing::warn!(
            len = bytes.len(),
            "push: ignoring APNs device token with unexpected byte length"
        );
        return None;
    }
    Some(hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn round_trip<T>(value: &T, golden: Value)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        assert_eq!(serde_json::to_value(value).unwrap(), golden);
        let back: T = serde_json::from_value(golden).unwrap();
        assert_eq!(&back, value);
    }

    #[test]
    fn token_payload_json_contract() {
        let apns = PushTokenPayload {
            family: FAMILY_APNS,
            token: "aa".repeat(32),
            app: "io.theuth.ios".into(),
            sandbox: true,
        };
        round_trip(
            &apns,
            json!({
                "family": 1,
                "token": "aa".repeat(32),
                "app": "io.theuth.ios",
                "sandbox": true,
            }),
        );

        let fcm = PushTokenPayload {
            family: FAMILY_FCM,
            token: "dExampleFidToken123456".into(),
            app: "io.theuth.android".into(),
            sandbox: false,
        };
        round_trip(
            &fcm,
            json!({
                "family": 2,
                "token": "dExampleFidToken123456",
                "app": "io.theuth.android",
                "sandbox": false,
            }),
        );
    }

    #[test]
    fn status_payload_json_contract() {
        round_trip(
            &PushStatusPayload {
                supported: false,
                permission: PushPermission::Unknown,
                registered: false,
                token: None,
            },
            json!({
                "supported": false,
                "permission": "unknown",
                "registered": false,
                "token": null,
            }),
        );

        let tok = PushTokenPayload {
            family: FAMILY_APNS,
            token: "01".repeat(32),
            app: "io.theuth.ios".into(),
            sandbox: false,
        };
        round_trip(
            &PushStatusPayload {
                supported: true,
                permission: PushPermission::Granted,
                registered: true,
                token: Some(tok),
            },
            json!({
                "supported": true,
                "permission": "granted",
                "registered": true,
                "token": {
                    "family": 1,
                    "token": "01".repeat(32),
                    "app": "io.theuth.ios",
                    "sandbox": false,
                },
            }),
        );

        for (perm, expected) in [
            (PushPermission::Granted, "granted"),
            (PushPermission::Denied, "denied"),
            (PushPermission::Prompt, "prompt"),
            (PushPermission::Unknown, "unknown"),
        ] {
            assert_eq!(serde_json::to_value(perm).unwrap(), json!(expected));
            assert_eq!(
                serde_json::from_value::<PushPermission>(json!(expected)).unwrap(),
                perm
            );
        }
    }

    #[test]
    fn apns_token_hex_encoding() {
        let mut raw = [0u8; 32];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = i as u8;
        }
        let encoded = encode_apns_token(&raw).expect("32-byte token encodes");
        assert_eq!(encoded.len(), 64);
        assert_eq!(
            encoded,
            "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
        );
        assert!(encoded.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));

        assert_eq!(encode_apns_token(&[]), None);
        assert_eq!(encode_apns_token(&[0xaa; 31]), None);
        assert_eq!(encode_apns_token(&[0xaa; 33]), None);
    }

    #[test]
    fn event_names_match_contract() {
        assert_eq!(EVENT_PUSH_TOKEN, "push-token");
        assert_eq!(EVENT_PUSH_TAPPED, "push-tapped");
    }
}
