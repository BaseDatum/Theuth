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

/// APNs notification category for finished assistant responses (supports "Read aloud").
pub const CATEGORY_RESPONSE_READY: &str = "theuth.response_ready";

/// APNs notification category when the agent needs user input/approval (supports "Call me").
pub const CATEGORY_NEEDS_YOU: &str = "theuth.needs_you";

/// APNs notification category when a turn failed (no custom actions).
pub const CATEGORY_TURN_FAILED: &str = "theuth.turn_failed";

/// Notification action identifier for reading the last assistant reply aloud.
pub const ACTION_READ_ALOUD: &str = "theuth.read_aloud";

/// Notification action identifier for launching a CallKit call into the waiting session.
pub const ACTION_CALL_ME: &str = "theuth.call_me";

/// Normalized action identifier for tapping the notification body itself.
pub const ACTION_DEFAULT: &str = "default";

/// Payload emitted on `push-tapped` when the user taps a push notification or one of its
/// registered action buttons (`theuth.read_aloud`, `theuth.call_me`).
///
/// All fields are optional and omitted when absent so legacy/zero-metadata taps serialize
/// as `{}` (backward-compatible with existing listeners).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTapPayload {
    /// Normalized action identifier (`"default"`, `"theuth.read_aloud"`, `"theuth.call_me"`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// APNs notification category identifier (`"theuth.response_ready"`, `"theuth.needs_you"`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Target session id from `userInfo.theuth.session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Target turn/seq id from `userInfo.theuth.turn` (stringified if numeric).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    /// Attention item id from `userInfo.theuth.attention` (for `needs_you`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<String>,
    /// Target engine id from `userInfo.theuth.engine`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// Optional notification kind hint (`task`, `review`, `approval`, `mail`, `schedule`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Optional target task id from `userInfo.theuth.task`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Optional target routine/schedule name from `userInfo.theuth.routine` or `schedule`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine: Option<String>,
    /// Optional explicit deep link / app route from `userInfo.theuth.route`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
}

/// Returns `true` if `category` is one of theuth's registered push notification categories.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn is_theuth_category(category: &str) -> bool {
    matches!(
        category,
        CATEGORY_RESPONSE_READY | CATEGORY_NEEDS_YOU | CATEGORY_TURN_FAILED
    )
}

fn non_empty_str(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn json_string_field(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Option<String> {
    match obj.get(key)? {
        serde_json::Value::String(s) => non_empty_str(Some(s.as_str())),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Build a [`PushTapPayload`] from an action identifier, notification category, and the
/// decoded `userInfo["theuth"]` JSON object (if present).
#[cfg_attr(not(any(mobile, test)), allow(dead_code))]
pub(crate) fn parse_push_tap_payload(
    action: Option<&str>,
    category: Option<&str>,
    theuth_json: Option<&serde_json::Value>,
) -> PushTapPayload {
    let obj = theuth_json.and_then(|v| v.as_object());
    PushTapPayload {
        action: non_empty_str(action),
        category: non_empty_str(category),
        session: obj.and_then(|m| json_string_field(m, "session")),
        turn: obj.and_then(|m| json_string_field(m, "turn")),
        attention: obj.and_then(|m| json_string_field(m, "attention")),
        engine: obj.and_then(|m| json_string_field(m, "engine")),
        kind: obj.and_then(|m| json_string_field(m, "kind")),
        task: obj.and_then(|m| json_string_field(m, "task")),
        routine: obj.and_then(|m| {
            json_string_field(m, "routine").or_else(|| json_string_field(m, "schedule"))
        }),
        route: obj.and_then(|m| json_string_field(m, "route")),
    }
}

/// Build a [`PushTapPayload`] from the Android `push-tapped` plugin event body: the flat JSON object
/// `io.theuth.push.PushPlugin` builds from the tap intent extras (`{ action, category, session,
/// turn, attention, engine }`, FCM data values). A missing `action` is a body tap (`"default"`);
/// a body that is not a JSON object yields a bare default tap.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn parse_android_tap_payload(raw: &str) -> PushTapPayload {
    let json = serde_json::from_str::<serde_json::Value>(raw).ok();
    let obj = json.as_ref().and_then(|v| v.as_object());
    let action = obj.and_then(|m| json_string_field(m, "action"));
    let category = obj.and_then(|m| json_string_field(m, "category"));
    parse_push_tap_payload(
        Some(action.as_deref().unwrap_or(ACTION_DEFAULT)),
        category.as_deref(),
        json.as_ref(),
    )
}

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
        assert!(
            encoded
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );

        assert_eq!(encode_apns_token(&[]), None);
        assert_eq!(encode_apns_token(&[0xaa; 31]), None);
        assert_eq!(encode_apns_token(&[0xaa; 33]), None);
    }

    #[test]
    fn push_tap_payload_serializes_empty_for_legacy_taps() {
        round_trip(&PushTapPayload::default(), json!({}));
    }

    #[test]
    fn push_tap_payload_parses_theuth_metadata_and_actions() {
        let meta = json!({
            "session": "sess-123",
            "turn": 42,
            "attention": "attn-9",
            "engine": "eng-abc"
        });
        let call_me =
            parse_push_tap_payload(Some(ACTION_CALL_ME), Some(CATEGORY_NEEDS_YOU), Some(&meta));
        round_trip(
            &call_me,
            json!({
                "action": "theuth.call_me",
                "category": "theuth.needs_you",
                "session": "sess-123",
                "turn": "42",
                "attention": "attn-9",
                "engine": "eng-abc"
            }),
        );

        let read_aloud = parse_push_tap_payload(
            Some(ACTION_READ_ALOUD),
            Some(CATEGORY_RESPONSE_READY),
            Some(&json!({"session": "sess-123", "turn": "turn-7", "engine": "eng-abc"})),
        );
        round_trip(
            &read_aloud,
            json!({
                "action": "theuth.read_aloud",
                "category": "theuth.response_ready",
                "session": "sess-123",
                "turn": "turn-7",
                "engine": "eng-abc"
            }),
        );

        assert!(is_theuth_category(CATEGORY_RESPONSE_READY));
        assert!(is_theuth_category(CATEGORY_NEEDS_YOU));
        assert!(is_theuth_category(CATEGORY_TURN_FAILED));
        assert!(!is_theuth_category("other.category"));

        let extended = parse_push_tap_payload(
            Some(ACTION_DEFAULT),
            Some(CATEGORY_NEEDS_YOU),
            Some(&json!({
                "kind": "schedule",
                "task": "T-887",
                "schedule": "nightly-digest",
                "route": "/routines/nightly-digest/overview",
                "engine": "eng-abc"
            })),
        );
        round_trip(
            &extended,
            json!({
                "action": "default",
                "category": "theuth.needs_you",
                "engine": "eng-abc",
                "kind": "schedule",
                "task": "T-887",
                "routine": "nightly-digest",
                "route": "/routines/nightly-digest/overview"
            }),
        );
    }

    #[test]
    fn android_tap_payload_matches_ios_shape() {
        // `PushPlugin.kt` event body for a "Call me" action tap (FCM data values are strings).
        let call_me = parse_android_tap_payload(
            r#"{"action":"theuth.call_me","category":"theuth.needs_you","session":"sess-123","turn":"42","attention":"attn-9","engine":"eng-abc"}"#,
        );
        assert_eq!(
            call_me,
            parse_push_tap_payload(
                Some(ACTION_CALL_ME),
                Some(CATEGORY_NEEDS_YOU),
                Some(
                    &json!({"session": "sess-123", "turn": 42, "attention": "attn-9", "engine": "eng-abc"})
                ),
            )
        );

        // A body tap without `action` (legacy system-built notification) is `default`; blanks drop.
        round_trip(
            &parse_android_tap_payload(
                r#"{"category":"theuth.needs_you","session":"  ","attention":"decision:t1:k","enc":"x"}"#,
            ),
            json!({
                "action": "default",
                "category": "theuth.needs_you",
                "attention": "decision:t1:k"
            }),
        );

        // An empty or malformed body still opens the app as a bare default tap.
        let bare = PushTapPayload {
            action: Some(ACTION_DEFAULT.into()),
            ..PushTapPayload::default()
        };
        assert_eq!(parse_android_tap_payload("{}"), bare);
        assert_eq!(parse_android_tap_payload(""), bare);
    }

    #[test]
    fn event_names_match_contract() {
        assert_eq!(EVENT_PUSH_TOKEN, "push-token");
        assert_eq!(EVENT_PUSH_TAPPED, "push-tapped");
    }
}
