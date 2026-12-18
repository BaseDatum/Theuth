//! Comprehensive tests for `widgets`:
//! - Closed `Node` set validation & rejection of unknown/malformed nodes and unsafe URLs
//! - `{{path}}` / `{{path|default}}` binding resolution across all node types (including Gauge, Sparkline, List, Button, Date)
//! - Deck-bound data slicing & static data snapshots
//! - Snapshot-rebuild throttling (`refresh.min_interval_secs` + content-hash dedup; push budget delegated to `link::widgets`)
//! - Shared cross-language X25519 + HKDF-SHA256 + ChaCha20-Poly1305 & `device_id` derivation test vector
//! - SQLite store + `replica::attach` mesh sync round-trip + `widget_push_tokens` drop migration
//! - End-to-end agent tools (`widget_create`, `widget_update`, `widget_list`, `widget_delete`, `widget_preview`)
//! - End-to-end wiremock relay mailbox PUT (`widget_id` + `"specs"`) & DELETE with device-side decryption
//! - Full-stack in-process E2E against real `crates/relay` router + mock APNs + real `LinkActor` + real `DeckSupervisor` + `widget_action` round trip

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use kameo::actor::Spawn;
use runtime::{Runtime, SessionId};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Mutex as AsyncMutex;
use tools::{ListTools, ToolCall};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::actor::{
    CreateWidgetMsg, DeckFrameUpdatedMsg, DeleteWidgetMsg, GetWidgetMsg, InvokeDeckActionMsg,
    WidgetsActor,
};
use crate::model::{
    ButtonIntent, DateStyle, ItemsOrBind, ListItem, Node, NumberOrBind, TextStyle, Tone,
    ValuesOrBind, WidgetDataSource, WidgetFamily, WidgetRefresh, WidgetSnapshot, WidgetSpec,
    WidgetTap, generate_widget_id,
};
use crate::render::{Client, WidgetRenderAnswer, WidgetRenderRequested, set_test_feed_override};
use crate::snapshot::{
    DAY_MS, PushGateDecision, PushRateState, build_snapshot, evaluate_push_gate,
    interpolate_template, resolve_data, resolve_node, snapshot_content_hash,
};
use crate::store::WidgetStore;
use crate::validate::{parse_and_validate_layout, validate_spec};

/// Serializes tests that register global `tools` actors in the kameo registry.
static TOOLS_REGISTRY_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

fn sample_paired_device_row(dev: &link::identity::Identity) -> link::devices::Row {
    link::devices::Row {
        id: link::devices::device_id(&dev.public),
        key: dev.public,
        name: "Test iPhone".into(),
        platform: "ios".into(),
        paired_at_ms: 1,
        last_seen_ms: 0,
        revoked_ms: None,
        push: None,
        widget_push: None,
        mlkem_pub: None,
        v2_confirmed_ms: None,
        mldsa_pub: None,
        v3_confirmed_ms: None,
    }
}

fn sample_meeting_layout_json() -> Value {
    json!({
        "type": "Stack",
        "dir": "v",
        "gap": 6,
        "align": "leading",
        "children": [
            {
                "type": "Stack",
                "dir": "h",
                "gap": 6,
                "children": [
                    { "type": "Symbol", "name": "calendar", "tone": "accent" },
                    { "type": "Text", "text": "{{meeting.title|No upcoming meetings}}", "style": "headline", "lines": 1 }
                ]
            },
            { "type": "Date", "date": "{{meeting.starts_at}}", "style": "relative" },
            { "type": "Text", "text": "{{meeting.notes}}", "style": "caption", "tone": "muted", "lines": 2 },
            { "type": "Spacer" },
            {
                "type": "Button",
                "label": "Join",
                "symbol": "video.fill",
                "intent": { "kind": "open_url", "url": "{{meeting.join_url}}" }
            }
        ]
    })
}

fn sample_ci_layout_json() -> Value {
    json!({
        "type": "Stack",
        "dir": "h",
        "gap": 10,
        "children": [
            { "type": "Gauge", "value": "{{passRate}}", "min": 0.0, "max": 1.0, "label": "CI" },
            {
                "type": "Stack",
                "dir": "v",
                "gap": 4,
                "children": [
                    { "type": "Metric", "label": "Pass rate", "value": "{{passPct}}%", "delta": "{{delta}}", "trend": "up" },
                    { "type": "Sparkline", "values": "{{trend}}" },
                    { "type": "Divider" },
                    { "type": "List", "items": "{{failing}}", "max": 2 },
                    {
                        "type": "Button",
                        "label": "Re-run",
                        "symbol": "arrow.clockwise",
                        "intent": { "kind": "deck_action", "deck": "theuth-ci", "action": "rerun", "args": { "branch": "{{branch}}" } }
                    }
                ]
            }
        ]
    })
}

// ---------------------------------------------------------------------------
// 1. Validation tests
// ---------------------------------------------------------------------------

#[test]
fn validation_accepts_all_eleven_closed_node_types() {
    let layout = json!({
        "type": "Stack",
        "dir": "v",
        "gap": 4,
        "align": "leading",
        "children": [
            { "type": "Text", "text": "Hello", "style": "title", "tone": "accent", "lines": 2 },
            { "type": "Metric", "label": "Build", "value": "98%", "delta": "+2%", "trend": "up" },
            { "type": "Gauge", "value": 0.92, "min": 0.0, "max": 1.0, "label": "Pass" },
            { "type": "Sparkline", "values": [1.0, 2.5, 4.0, 3.2] },
            { "type": "List", "items": [{ "title": "Item 1", "detail": "2m", "tone": "success" }], "max": 3 },
            { "type": "Symbol", "name": "checkmark.circle.fill", "tone": "success" },
            { "type": "Spacer" },
            { "type": "Divider" },
            { "type": "Button", "label": "Open", "symbol": "arrow.up.right", "intent": { "kind": "open_url", "url": "theuth://decks/ci" } },
            { "type": "Date", "date": "2026-12-17T15:00:00Z", "style": "relative" }
        ]
    });
    let parsed = parse_and_validate_layout(&layout).expect("valid layout");
    let spec = WidgetSpec {
        id: generate_widget_id(1_765_927_600_000),
        name: "Full test".into(),
        rev: 1,
        families: vec![
            WidgetFamily::Small,
            WidgetFamily::Medium,
            WidgetFamily::Large,
            WidgetFamily::ExtraLarge,
            WidgetFamily::AccessoryCircular,
            WidgetFamily::AccessoryRectangular,
            WidgetFamily::AccessoryInline,
        ],
        layout: parsed,
        data: Some(WidgetDataSource::Deck {
            deck: "theuth-ci".into(),
            key: Some("summary".into()),
        }),
        refresh: WidgetRefresh {
            min_interval_secs: 900,
        },
        tap: Some(WidgetTap {
            open: Some("theuth://decks/theuth-ci".into()),
        }),
        created_by: "sess_1".into(),
        updated_ms: 1_765_927_600_000,
    };
    validate_spec(&spec).expect("valid full spec");
    assert!(spec.id.starts_with("w_"));
    assert_eq!(spec.id.len(), 28);
}

#[test]
fn validation_rejects_unknown_node_types_and_extra_fields() {
    let err = parse_and_validate_layout(&json!({
        "type": "WebView",
        "html": "<script>alert(1)</script>"
    }))
    .unwrap_err();
    assert!(
        err.to_string().contains("unknown node type `WebView`"),
        "got: {err}"
    );

    let err2 = parse_and_validate_layout(&json!({
        "type": "Text",
        "text": "Hi",
        "style": "body",
        "javascript": "evil()"
    }))
    .unwrap_err();
    assert!(
        err2.to_string().contains("unexpected field `javascript`"),
        "got: {err2}"
    );
}

#[test]
fn validation_rejects_unsafe_urls_bad_dates_and_bad_bounds() {
    // javascript: URL
    let err = parse_and_validate_layout(&json!({
        "type": "Button",
        "label": "Run",
        "intent": { "kind": "open_url", "url": "javascript:alert(1)" }
    }))
    .unwrap_err();
    assert!(
        err.to_string().contains("forbidden URL scheme"),
        "got: {err}"
    );

    // Non-RFC3339 date without template
    let err = parse_and_validate_layout(&json!({
        "type": "Date",
        "date": "tomorrow at noon",
        "style": "relative"
    }))
    .unwrap_err();
    assert!(err.to_string().contains("RFC3339"), "got: {err}");

    // Gauge max <= min
    let err = parse_and_validate_layout(&json!({
        "type": "Gauge",
        "value": 5.0,
        "min": 10.0,
        "max": 5.0
    }))
    .unwrap_err();
    assert!(err.to_string().contains("greater than min"), "got: {err}");

    // Duplicate families & low refresh interval
    let spec = WidgetSpec {
        id: "w_01J00000000000000000000001".into(),
        name: "Bad".into(),
        rev: 1,
        families: vec![WidgetFamily::Small, WidgetFamily::Small],
        layout: Node::Spacer {},
        data: None,
        refresh: WidgetRefresh {
            min_interval_secs: 900,
        },
        tap: None,
        created_by: String::new(),
        updated_ms: 0,
    };
    assert!(
        validate_spec(&spec)
            .unwrap_err()
            .to_string()
            .contains("duplicate family")
    );

    let mut low_interval = spec.clone();
    low_interval.families = vec![WidgetFamily::Small];
    low_interval.refresh.min_interval_secs = 5;
    assert!(
        validate_spec(&low_interval)
            .unwrap_err()
            .to_string()
            .contains("min_interval_secs")
    );
}

#[test]
fn validation_enforces_tree_depth_cap() {
    let mut node = json!({ "type": "Spacer" });
    for _ in 0..16 {
        node = json!({ "type": "Stack", "dir": "v", "children": [node] });
    }
    let err = parse_and_validate_layout(&node).unwrap_err();
    assert!(
        err.to_string().contains("maximum nesting depth"),
        "got: {err}"
    );
}

// ---------------------------------------------------------------------------
// 2. Binding resolution & snapshot builder tests
// ---------------------------------------------------------------------------

#[test]
fn binding_resolution_interpolates_templates_and_typed_nodes() {
    let data = json!({
        "passRate": 0.92,
        "passPct": 92,
        "delta": "+4%",
        "branch": "main",
        "trend": [0.81, 0.85, 0.89, 0.92],
        "failing": [
            { "title": "rpc::link", "detail": "14m", "tone": "danger" },
            { "title": "tui::wide", "detail": "1h", "tone": "warning" },
            { "title": "third_truncated", "detail": "2h" }
        ]
    });

    assert_eq!(
        interpolate_template("Pass {{passPct}}% ({{missing|ok}})", &data),
        "Pass 92% (ok)"
    );
    assert_eq!(
        interpolate_template("First: {{failing.0.title}}", &data),
        "First: rpc::link"
    );

    let layout = parse_and_validate_layout(&sample_ci_layout_json()).unwrap();
    let resolved = resolve_node(&layout, &data);

    let Node::Stack { children, .. } = resolved else {
        panic!("expected root stack");
    };
    assert_eq!(
        children[0],
        Node::Gauge {
            value: NumberOrBind::Number(0.92),
            min: Some(0.0),
            max: Some(1.0),
            label: Some("CI".into()),
        }
    );
    let Node::Stack {
        children: right, ..
    } = &children[1]
    else {
        panic!("expected nested stack");
    };
    assert_eq!(
        right[0],
        Node::Metric {
            label: "Pass rate".into(),
            value: "92%".into(),
            delta: Some("+4%".into()),
            trend: Some(crate::model::Trend::Up),
        }
    );
    assert_eq!(
        right[1],
        Node::Sparkline {
            values: ValuesOrBind::Values(vec![0.81, 0.85, 0.89, 0.92]),
        }
    );
    assert_eq!(
        right[3],
        Node::List {
            items: ItemsOrBind::Items(vec![
                ListItem {
                    title: "rpc::link".into(),
                    detail: Some("14m".into()),
                    tone: Some(Tone::Danger),
                },
                ListItem {
                    title: "tui::wide".into(),
                    detail: Some("1h".into()),
                    tone: Some(Tone::Warning),
                },
            ]),
            max: Some(2),
        }
    );
    assert_eq!(
        right[4],
        Node::Button {
            label: "Re-run".into(),
            symbol: Some("arrow.clockwise".into()),
            intent: ButtonIntent::DeckAction {
                deck: "theuth-ci".into(),
                action: "rerun".into(),
                args: Some(json!({ "branch": "main" })),
            },
        }
    );
}

#[test]
fn snapshot_builder_slices_deck_key_and_sanitizes_resolved_urls() {
    let layout = parse_and_validate_layout(&sample_meeting_layout_json()).unwrap();
    let spec = WidgetSpec {
        id: "w_01J00000000000000000000002".into(),
        name: "Next meeting".into(),
        rev: 3,
        families: vec![WidgetFamily::Medium],
        layout,
        data: Some(WidgetDataSource::Deck {
            deck: "calendar-deck".into(),
            key: Some("today".into()),
        }),
        refresh: WidgetRefresh {
            min_interval_secs: 900,
        },
        tap: Some(WidgetTap {
            open: Some("theuth://decks/calendar-deck".into()),
        }),
        created_by: "s1".into(),
        updated_ms: 1_000,
    };

    let deck_frame = json!({
        "today": {
            "meeting": {
                "title": "Design review",
                "starts_at": "2026-12-17T16:00:00Z",
                "notes": "Review iOS widget renderer PR",
                "join_url": "https://meet.example.com/abc"
            }
        }
    });

    let now = 1_765_927_600_000u64;
    let snap = build_snapshot(&spec, Some(&deck_frame), now);
    assert_eq!(snap.widget_id, spec.id);
    assert_eq!(snap.rev, 3);
    assert_eq!(snap.generated_ms, now);
    assert_eq!(snap.stale_after_ms, now + 1_800_000);
    assert_eq!(snap.data["meeting"]["title"], "Design review");

    // Verify Date & Button resolved cleanly.
    let Node::Stack { children, .. } = &snap.layout else {
        panic!("expected stack");
    };
    assert_eq!(
        children[1],
        Node::Date {
            date: "2026-12-17T16:00:00Z".into(),
            style: DateStyle::Relative,
        }
    );
    assert_eq!(
        children[4],
        Node::Button {
            label: "Join".into(),
            symbol: Some("video.fill".into()),
            intent: ButtonIntent::OpenUrl {
                url: "https://meet.example.com/abc".into(),
            },
        }
    );

    // If a deck frame injects a javascript: URL via template, resolver strips it.
    let hostile_frame = json!({
        "today": {
            "meeting": {
                "title": "Evil",
                "starts_at": "2026-12-17T16:00:00Z",
                "notes": "",
                "join_url": "javascript:alert(1)"
            }
        }
    });
    let safe_snap = build_snapshot(&spec, Some(&hostile_frame), now);
    let Node::Stack { children, .. } = &safe_snap.layout else {
        panic!("expected stack");
    };
    assert_eq!(
        children[4],
        Node::Button {
            label: "Join".into(),
            symbol: Some("video.fill".into()),
            intent: ButtonIntent::OpenUrl { url: String::new() },
        }
    );

    // Static data source resolves directly.
    let static_data = resolve_data(
        Some(&WidgetDataSource::Static {
            value: json!({ "k": 1 }),
        }),
        None,
    );
    assert_eq!(static_data, json!({ "k": 1 }));
}

// ---------------------------------------------------------------------------
// 3. Snapshot-rebuild throttle tests (min_interval_secs + content-hash dedup)
// ---------------------------------------------------------------------------

#[test]
fn rebuild_throttle_enforces_min_interval_and_dedup_without_daily_gate() {
    let mut state = PushRateState::default();
    let day0 = 20_000 * DAY_MS + 1_000;

    // First rebuild allowed.
    assert_eq!(
        evaluate_push_gate(&state, None, 900, "h1", day0, false),
        PushGateDecision::Allow
    );
    state.record_push(day0, "h1".into());

    // Identical content hash skipped as Unchanged.
    assert_eq!(
        evaluate_push_gate(&state, Some(day0), 900, "h1", day0 + 1_000_000, false),
        PushGateDecision::Unchanged
    );

    // Different content hash within min_interval_secs (900s) is throttled.
    assert_eq!(
        evaluate_push_gate(&state, Some(day0), 900, "h2", day0 + 300_000, false),
        PushGateDecision::MinInterval {
            retry_after_ms: 600_000
        }
    );

    // After 900s elapsed, allowed.
    assert_eq!(
        evaluate_push_gate(&state, Some(day0), 900, "h2", day0 + 900_000, false),
        PushGateDecision::Allow
    );

    // Recording > 60 pushes in a UTC day does NOT gate snapshot rebuilds (link + relay budget pushes).
    for i in 1..65u32 {
        let t = day0 + u64::from(i) * 900_000;
        state.record_push(t, format!("hash_{i}"));
    }
    assert_eq!(state.pushes_for_day(day0), 65);
    assert_eq!(
        evaluate_push_gate(
            &state,
            state.last_push_ms,
            900,
            "hash_new",
            day0 + 66 * 900_000,
            false
        ),
        PushGateDecision::Allow
    );

    // Next UTC day resets telemetry counter cleanly.
    let day1 = day0 + DAY_MS;
    assert_eq!(state.pushes_for_day(day1), 0);
}

// ---------------------------------------------------------------------------
// 4. Shared cross-language key derivation, device_id, and wiremock mailbox E2E
// ---------------------------------------------------------------------------

#[test]
fn device_id_and_mailbox_keys_match_both_sides_from_fixed_keypair() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use link::identity::Identity;
    use link::widgets::{MailboxKeys, NONCE_LEN};

    let eng = Identity::from_private([0x11; 32]);
    let dev = Identity::from_private([0x22; 32]);

    let eng_keys = MailboxKeys::derive_engine(&eng.private, &dev.public).unwrap();
    let dev_keys = MailboxKeys::derive_device(&dev.private, &eng.public).unwrap();

    // Exact match with link::devices::device_id, TS keys.ts::deviceId, and Swift WidgetMailboxCrypto.deviceId
    let link_dev_id = link::devices::device_id(&dev.public);
    let b64_dev_pub = URL_SAFE_NO_PAD.encode(dev.public);
    assert_eq!(b64_dev_pub, "D6poTtKIZ7l_Smot7l34zpdOdrcBjj8iocTPJnhXDyA");
    assert_eq!(link_dev_id, "D6poTtKI");
    assert_eq!(eng_keys.device_id, link_dev_id);
    assert_eq!(dev_keys.device_id, link_dev_id);
    assert_eq!(
        eng_keys.engine_id,
        "e06Qm75__kTEZaIgA31gjuNYl9Me-XLwf3SJLLD3PxM"
    );
    assert_eq!(dev_keys.engine_id, eng_keys.engine_id);
    assert_eq!(
        URL_SAFE_NO_PAD.encode(eng_keys.enc_key.as_slice()),
        "XZ6rR9PdyHPlOJTpWDlNHX1eQzPArRI0Aacs4a2e1PI"
    );
    assert_eq!(
        eng_keys.auth_token_b64(),
        "mLn97cVGX9l5MCcL6whuo-5VwTbjUt-OaWyaW0zXwXQ"
    );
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

#[tokio::test]
async fn end_to_end_widget_create_frame_and_specs_put_to_mock_mailbox() {
    use link::identity::Identity;
    use link::widgets::{MailboxKeys, WidgetPushBudget};

    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(204).insert_header("etag", "\"e1\""))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let eng = Identity::from_private([0x11; 32]);
    let dev = Identity::from_private([0x22; 32]);
    let dev_keys = MailboxKeys::derive_device(&dev.private, &eng.public).unwrap();
    let expected_auth = format!("Bearer {}", dev_keys.auth_token_b64());

    let dir = TempDir::new().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    crate::declare_wire(&rt).await.unwrap();
    let link_actor = link::LinkActor::spawn_for_widget_test(
        rt.clone(),
        server.uri(),
        eng.clone(),
        vec![sample_paired_device_row(&dev)],
        WidgetPushBudget::default(),
    );

    let store = WidgetStore::open(dir.path()).await.unwrap();
    let actor = WidgetsActor::spawn(WidgetsActor::new(store, rt, None, Some(link_actor)));

    // 1. Create a widget bound to a test deck -> PUT widget snapshot AND PUT "specs" index.
    let created = actor
        .ask(CreateWidgetMsg {
            name: "CI Health".into(),
            families: vec![WidgetFamily::Small, WidgetFamily::Medium],
            layout: sample_ci_layout_json(),
            data: Some(WidgetDataSource::Deck {
                deck: "theuth-ci".into(),
                key: Some("summary".into()),
            }),
            refresh: Some(WidgetRefresh {
                min_interval_secs: 300,
            }),
            tap: Some(WidgetTap {
                open: Some("theuth://decks/theuth-ci".into()),
            }),
            created_by: "sess-e2e".into(),
        })
        .send()
        .await
        .unwrap();
    let widget_id = created.spec.id.clone();

    // 2. Emit a deck frame -> PUT updated encrypted snapshot for widget_id.
    let future_ts = 30_000 * DAY_MS + 3_600_000;
    let frame = json!({
        "summary": {
            "passRate": 0.96,
            "passPct": 96,
            "delta": "+4%",
            "branch": "main",
            "trend": [0.88, 0.92, 0.96],
            "failing": []
        }
    });
    let rep = actor
        .ask(DeckFrameUpdatedMsg {
            deck_id: "theuth-ci".into(),
            frame,
            now_ms_override: Some(future_ts),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(rep.allowed, 1);

    let reqs = server.received_requests().await.unwrap();
    let expected_widget_path = format!("/widgets/v1/mailbox/{}/{widget_id}", dev_keys.device_id);
    let expected_specs_path = format!("/widgets/v1/mailbox/{}/specs", dev_keys.device_id);

    let widget_puts: Vec<_> = reqs
        .iter()
        .filter(|r| r.method == "PUT" && r.url.path() == expected_widget_path)
        .collect();
    let specs_puts: Vec<_> = reqs
        .iter()
        .filter(|r| r.method == "PUT" && r.url.path() == expected_specs_path)
        .collect();
    assert!(
        widget_puts.len() >= 2,
        "expected initial + frame PUT for widget_id, got {}",
        widget_puts.len()
    );
    assert_eq!(
        specs_puts.len(),
        1,
        "expected PUT for specs index on create"
    );

    // Verify headers and decrypt latest widget snapshot blob with device-side MailboxKeys.
    let latest_widget_req = widget_puts.last().unwrap();
    assert_eq!(
        latest_widget_req
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        expected_auth
    );
    assert_eq!(
        latest_widget_req
            .headers
            .get("x-theuth-engine")
            .unwrap()
            .to_str()
            .unwrap(),
        dev_keys.engine_id
    );
    assert_eq!(latest_widget_req.body[0], 0x01);
    let decrypted_snap_bytes = dev_keys.open(&widget_id, &latest_widget_req.body).unwrap();
    let snap: WidgetSnapshot = serde_json::from_slice(&decrypted_snap_bytes).unwrap();
    assert_eq!(snap.widget_id, widget_id);
    assert_eq!(snap.data["passPct"], 96);

    // Decrypt "specs" index blob with device-side MailboxKeys and AAD = "specs".
    let decrypted_specs_bytes = dev_keys.open("specs", &specs_puts[0].body).unwrap();
    let specs: Vec<WidgetSpec> = serde_json::from_slice(&decrypted_specs_bytes).unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].id, widget_id);
    assert_eq!(specs[0].name, "CI Health");

    // 3. Delete widget -> DELETE widget_id AND PUT updated empty "specs" index.
    let deleted = actor
        .ask(DeleteWidgetMsg {
            id: widget_id.clone(),
        })
        .send()
        .await
        .unwrap();
    assert!(deleted);

    let all_reqs = server.received_requests().await.unwrap();
    let delete_reqs: Vec<_> = all_reqs
        .iter()
        .filter(|r| r.method == "DELETE" && r.url.path() == expected_widget_path)
        .collect();
    assert_eq!(delete_reqs.len(), 1, "expected DELETE for widget_id");

    let specs_after_delete = all_reqs
        .iter()
        .rfind(|r| r.method == "PUT" && r.url.path() == expected_specs_path)
        .unwrap();
    let specs_empty: Vec<WidgetSpec> =
        serde_json::from_slice(&dev_keys.open("specs", &specs_after_delete.body).unwrap()).unwrap();
    assert!(specs_empty.is_empty());
}

// ---------------------------------------------------------------------------
// 5. SQLite store + mesh replica sync round-trip
// ---------------------------------------------------------------------------

#[tokio::test]
async fn store_replicates_widget_specs_via_replica_attach() {
    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();

    let store_a = WidgetStore::open(dir_a.path()).await.unwrap();
    let store_b = WidgetStore::open(dir_b.path()).await.unwrap();

    let eng_a = replica::Engine::open(&dir_a.path().join("replica.sqlite"))
        .await
        .unwrap();
    let eng_b = replica::Engine::open(&dir_b.path().join("replica.sqlite"))
        .await
        .unwrap();

    let ha = eng_a
        .attach(store_a.pool(), crate::store::REPLICATED_TABLES)
        .await
        .unwrap();
    let _hb = eng_b
        .attach(store_b.pool(), crate::store::REPLICATED_TABLES)
        .await
        .unwrap();

    let spec = WidgetSpec {
        id: "w_01J00000000000000000000010".into(),
        name: "Synced widget".into(),
        rev: 1,
        families: vec![WidgetFamily::Small],
        layout: Node::Text {
            text: "Hello mesh".into(),
            style: TextStyle::Headline,
            tone: None,
            lines: None,
        },
        data: None,
        refresh: WidgetRefresh::default(),
        tap: None,
        created_by: "sess_a".into(),
        updated_ms: 1_765_927_600_000,
    };
    store_a.put_spec(&spec).await.unwrap();

    let mut changes = Vec::new();
    while let Some(batch) = ha.flush().await.unwrap() {
        changes.push(batch);
    }
    assert!(!changes.is_empty(), "replica captured widget insert");
    for batch in changes {
        eng_b.apply(&batch).await.unwrap();
    }

    let got = store_b
        .get_spec(&spec.id)
        .await
        .unwrap()
        .expect("replicated to b");
    assert_eq!(got, spec);
}

// ---------------------------------------------------------------------------
// 6. Actor deck-frame push trigger + throttle + agent tools + preview (offline LinkUnavailable fallback)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agent_tools_crud_deck_frame_pushes_and_preview() {
    let _guard = TOOLS_REGISTRY_LOCK.lock().await;
    let dir = TempDir::new().unwrap();
    let cfg = figment::Figment::new().merge(figment::providers::Serialized::defaults(json!({
        "tools": {
            "policy": {
                "read_only": "allow",
                "mutating": "allow",
                "destructive": "allow"
            }
        }
    })));
    let rt = Runtime::new(cfg, dir.path().to_path_buf());
    crate::declare_wire(&rt).await.unwrap();
    tools::declare_wire(&rt).await.unwrap();

    let store = WidgetStore::open(dir.path()).await.unwrap();
    // link = None exercises LinkUnavailable fallback: local snapshots continue working cleanly.
    let actor = WidgetsActor::spawn(WidgetsActor::new(store, rt.clone(), None, None));
    let registry = tools::registry::start(&rt).await.unwrap();
    crate::tools::register(&registry, actor.clone()).await;

    // Verify all 5 tools are registered.
    let listed = registry.ask(ListTools(None)).await.unwrap();
    let names: Vec<String> = listed.into_iter().map(|t| t.name).collect();
    for expected in [
        "widget_create",
        "widget_update",
        "widget_list",
        "widget_delete",
        "widget_preview",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "missing registered tool {expected}"
        );
    }

    let session = SessionId::new();
    let invoke = |call_id: &str, name: &str, args: Value| {
        tools::Invoke(ToolCall {
            id: call_id.into(),
            name: name.into(),
            args,
            session,
            quiet: true,
        })
    };

    // 1. widget_create (validates closed Node set, stores local snapshot cleanly without link)
    let created = registry
        .ask(invoke(
            "c1",
            "widget_create",
            json!({
                "name": "CI Health",
                "families": ["small", "medium"],
                "layout": sample_ci_layout_json(),
                "data": { "deck": "theuth-ci", "key": "summary" },
                "refresh": { "min_interval_secs": 300 },
                "tap": { "open": "theuth://decks/theuth-ci" }
            }),
        ))
        .await
        .unwrap();
    assert!(!created.is_error, "create failed: {}", created.content);
    let widget_id = created.structured.as_ref().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(widget_id.starts_with("w_"));
    let summary0 = actor
        .ask(GetWidgetMsg {
            id: widget_id.clone(),
        })
        .send()
        .await
        .unwrap()
        .unwrap();
    assert!(
        summary0.last_error.is_none(),
        "LinkUnavailable must not surface as widget error"
    );
    assert!(summary0.latest_snapshot.is_some());

    // 2. widget_create rejects unknown node types cleanly
    let bad_create = registry
        .ask(invoke(
            "c2",
            "widget_create",
            json!({
                "name": "Evil",
                "families": ["small"],
                "layout": { "type": "Script", "code": "alert(1)" }
            }),
        ))
        .await
        .unwrap();
    assert!(bad_create.is_error);
    assert!(bad_create.content.contains("unknown node type `Script`"));

    // 3. Deck frame updates on a fixed deterministic UTC day:
    let day_base = 30_000 * DAY_MS + 3_600_000; // 01:00 UTC on a future day
    let frame1 = json!({
        "summary": {
            "passRate": 0.95,
            "passPct": 95,
            "delta": "+3%",
            "branch": "main",
            "trend": [0.9, 0.95],
            "failing": []
        }
    });
    let r1 = actor
        .ask(DeckFrameUpdatedMsg {
            deck_id: "theuth-ci".into(),
            frame: frame1.clone(),
            now_ms_override: Some(day_base),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r1.allowed, 1);
    let summary1 = actor
        .ask(GetWidgetMsg {
            id: widget_id.clone(),
        })
        .send()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summary1.latest_snapshot.unwrap().data["passPct"], 95);

    // Different frame within min_interval_secs (60s < 300s) -> throttled
    let r_interval = actor
        .ask(DeckFrameUpdatedMsg {
            deck_id: "theuth-ci".into(),
            frame: json!({ "summary": { "passRate": 0.8, "passPct": 80 } }),
            now_ms_override: Some(day_base + 60_000),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r_interval.rate_limited_interval, 1);

    // Identical frame after min_interval_secs -> unchanged
    let r_same = actor
        .ask(DeckFrameUpdatedMsg {
            deck_id: "theuth-ci".into(),
            frame: frame1,
            now_ms_override: Some(day_base + 400_000),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r_same.unchanged, 1);

    // Changed frame after min_interval_secs -> allowed
    let r2 = actor
        .ask(DeckFrameUpdatedMsg {
            deck_id: "theuth-ci".into(),
            frame: json!({ "summary": { "passRate": 0.7, "passPct": 70 } }),
            now_ms_override: Some(day_base + 400_000),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r2.allowed, 1);

    // 4. widget_update bumps rev to 2
    let updated = registry
        .ask(invoke(
            "c3",
            "widget_update",
            json!({
                "id": widget_id,
                "name": "CI Health v2"
            }),
        ))
        .await
        .unwrap();
    assert!(!updated.is_error, "update failed: {}", updated.content);
    assert_eq!(updated.structured.as_ref().unwrap()["rev"], 2);

    // 5. widget_list returns the widget
    let list_out = registry
        .ask(invoke("c4", "widget_list", json!({})))
        .await
        .unwrap();
    assert!(!list_out.is_error);
    assert!(list_out.content.contains("CI Health v2"));

    // 6. widget_preview with connected renderer saves PNG & attaches to ToolOutput.files
    set_test_feed_override(Some(true));
    // Minimal 1x1 transparent PNG
    let tiny_png: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(tiny_png);

    #[derive(kameo::Actor)]
    struct MockRenderer {
        png_b64: String,
    }
    impl kameo::message::Message<WidgetRenderRequested> for MockRenderer {
        type Reply = ();
        async fn handle(
            &mut self,
            req: WidgetRenderRequested,
            _: &mut kameo::message::Context<Self, Self::Reply>,
        ) {
            let _ = crate::render::answer(
                req.id,
                WidgetRenderAnswer::Started {
                    client: Client::Desktop,
                },
            );
            let _ = crate::render::answer(
                req.id,
                WidgetRenderAnswer::Done {
                    width: 364,
                    height: 170,
                    png_base64: Some(self.png_b64.clone()),
                    errors: vec![],
                    client: Client::Desktop,
                },
            );
        }
    }
    let mock_renderer = MockRenderer::spawn(MockRenderer { png_b64 });
    rt.subscribe::<MockRenderer, WidgetRenderRequested>(&mock_renderer)
        .await;

    let preview_out = registry
        .ask(invoke(
            "c5",
            "widget_preview",
            json!({ "id": widget_id, "family": "medium", "appearance": "dark" }),
        ))
        .await
        .unwrap();
    set_test_feed_override(None);
    assert!(
        !preview_out.is_error,
        "preview failed: {}",
        preview_out.content
    );
    assert_eq!(preview_out.files.len(), 1, "expected PNG file attached");
    assert!(preview_out.files[0].exists());

    // 7. deck_action rejects undeclared actions before touching Decks
    let bad_action = actor
        .ask(InvokeDeckActionMsg {
            widget_id: widget_id.clone(),
            deck_id: "theuth-ci".into(),
            action: "delete_everything".into(),
            args: None,
            caller_id: "owner:test".into(),
            allow_mutating: true,
        })
        .send()
        .await
        .unwrap_err();
    assert!(
        bad_action
            .to_string()
            .contains("does not declare deck_action")
    );

    // 8. widget_delete removes it
    let del_out = registry
        .ask(invoke("c6", "widget_delete", json!({ "id": widget_id })))
        .await
        .unwrap();
    assert!(!del_out.is_error);
    assert_eq!(del_out.structured.as_ref().unwrap()["deleted"], true);
}

#[test]
fn content_hash_is_stable_across_timestamps() {
    let spec = WidgetSpec {
        id: "w_01J00000000000000000000099".into(),
        name: "Hash".into(),
        rev: 1,
        families: vec![WidgetFamily::Small],
        layout: Node::Text {
            text: "{{val}}".into(),
            style: TextStyle::Body,
            tone: None,
            lines: None,
        },
        data: Some(WidgetDataSource::Static {
            value: json!({ "val": "ok" }),
        }),
        refresh: WidgetRefresh::default(),
        tap: None,
        created_by: String::new(),
        updated_ms: 0,
    };
    let s1 = build_snapshot(&spec, None, 1_000_000);
    let s2 = build_snapshot(&spec, None, 2_000_000);
    assert_eq!(snapshot_content_hash(&s1), snapshot_content_hash(&s2));

    // Different data produces a different hash.
    let mut spec2 = spec;
    spec2.data = Some(WidgetDataSource::Static {
        value: json!({ "val": "changed" }),
    });
    let s3 = build_snapshot(&spec2, None, 2_000_000);
    assert_ne!(snapshot_content_hash(&s1), snapshot_content_hash(&s3));
}

#[tokio::test]
async fn actor_create_normalizes_deck_id_prefixes() {
    let dir = TempDir::new().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let store = WidgetStore::open(dir.path()).await.unwrap();
    let actor = WidgetsActor::spawn(WidgetsActor::new(store, rt, None, None));

    let created = actor
        .ask(CreateWidgetMsg {
            name: "Normalized".into(),
            families: vec![WidgetFamily::Small],
            layout: json!({ "type": "Text", "text": "hi", "style": "body" }),
            data: Some(WidgetDataSource::Deck {
                deck: "theuth://decks/my-deck".into(),
                key: Some("  ".into()),
            }),
            refresh: None,
            tap: None,
            created_by: "s".into(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(
        created.spec.data,
        Some(WidgetDataSource::Deck {
            deck: "my-deck".into(),
            key: None,
        })
    );
}

#[tokio::test]
async fn migration_drops_widget_push_tokens_and_replica_attaches_only_widgets() {
    let dir = TempDir::new().unwrap();
    let store = WidgetStore::open(dir.path()).await.unwrap();
    assert_eq!(crate::store::REPLICATED_TABLES, &["widgets"]);

    let exists: Option<(String,)> = sqlx::query_as(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'widget_push_tokens'",
    )
    .fetch_optional(store.pool())
    .await
    .unwrap();
    assert!(
        exists.is_none(),
        "migration 0002 must drop legacy widget_push_tokens table"
    );
}

#[tokio::test]
async fn widget_push_register_converts_params_and_rejects_non_paired_peers() {
    use crate::rpc::{WidgetPushRegisterParams, WidgetsApiServer};

    let params = WidgetPushRegisterParams {
        token: "ab".repeat(32),
        app: "io.theuth.ios".into(),
        topic: "io.theuth.ios.push-type.widgets".into(),
        sandbox: true,
        widget_ids: vec!["w_01JTEST".into()],
    };
    let converted: link::WidgetPushRegistration = params.clone().into();
    assert_eq!(converted.token, params.token);
    assert_eq!(converted.app, "io.theuth.ios");
    assert_eq!(
        converted.topic.as_deref(),
        Some("io.theuth.ios.push-type.widgets")
    );
    assert!(converted.sandbox);
    assert_eq!(converted.widget_ids, vec!["w_01JTEST".to_owned()]);

    // Calling widget_push_register without a paired device peer must return UNAUTHORIZED.
    let dir = TempDir::new().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let server = rpc_core::Server::new(rt);
    let mut ext = jsonrpsee::Extensions::new();
    ext.insert(rpc_core::RpcPeer::internal());
    let err = server.widget_push_register(&ext, params).await.unwrap_err();
    assert_eq!(err.code(), rpc_core::UNAUTHORIZED);
}

#[tokio::test]
async fn preview_without_renderer_returns_snapshot_and_message() {
    let dir = TempDir::new().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    crate::declare_wire(&rt).await.unwrap();
    let store = WidgetStore::open(dir.path()).await.unwrap();
    let actor = WidgetsActor::spawn(WidgetsActor::new(store, rt, None, None));

    let created = actor
        .ask(CreateWidgetMsg {
            name: "Offline preview".into(),
            families: vec![WidgetFamily::Small],
            layout: json!({ "type": "Text", "text": "{{msg}}", "style": "headline" }),
            data: Some(WidgetDataSource::Static {
                value: json!({ "msg": "Ready" }),
            }),
            refresh: None,
            tap: None,
            created_by: "s".into(),
        })
        .send()
        .await
        .unwrap();

    set_test_feed_override(Some(false));
    let out = actor
        .ask(crate::actor::PreviewWidgetMsg {
            id: created.spec.id.clone(),
            family: Some(WidgetFamily::Small),
            appearance: Some(crate::render::Appearance::Dark),
            session: SessionId::new(),
        })
        .send()
        .await
        .unwrap();
    set_test_feed_override(None);

    assert!(out.no_renderer);
    assert!(out.image_path.is_none());
    assert_eq!(out.result.snapshot.data["msg"], "Ready");
    assert_eq!(
        out.result.snapshot.layout,
        Node::Text {
            text: "Ready".into(),
            style: TextStyle::Headline,
            tone: None,
            lines: None,
        }
    );
}

#[test]
fn deck_action_declaration_check_walks_nested_stacks() {
    let layout = parse_and_validate_layout(&sample_ci_layout_json()).unwrap();
    assert!(crate::actor::spec_declares_deck_action(
        &layout,
        "theuth-ci",
        "rerun"
    ));
    assert!(!crate::actor::spec_declares_deck_action(
        &layout,
        "other-deck",
        "rerun"
    ));
    assert!(!crate::actor::spec_declares_deck_action(
        &layout,
        "theuth-ci",
        "drop_db"
    ));
}

// ---------------------------------------------------------------------------
// 7. Full-stack E2E: real DeckSupervisor + WidgetsActor + LinkActor + real
//    crates/relay router + mock APNs + device mailbox GET/decrypt + deck_action
// ---------------------------------------------------------------------------

#[tokio::test]
async fn end_to_end_real_relay_apns_push_mailbox_get_and_deck_action_roundtrip() {
    use axum::Router;
    use axum::extract::Path as AxumPath;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use decks::model::{DeclaredAction, RuntimeControlOp, RuntimeState, ScriptMode};
    use decks::owner::{
        ApproveScriptMsg, CreateDeckMsg, DeckSupervisor, ProposeScriptMsg, RuntimeControlMsg,
    };
    use decks::store::DeckStore;
    use document::{DocumentActor, DocumentsConfig};
    use link::identity::Identity;
    use link::widgets::{FetchSnapshot, MailboxKeys, WidgetMailboxClient, WidgetPushBudget};

    let _guard = TOOLS_REGISTRY_LOCK.lock().await;

    // 1. Mock APNs server recording every WidgetKit push request.
    #[derive(Clone, Debug)]
    struct ApnsCapture {
        token: String,
        push_type: String,
        topic: String,
        priority: String,
        collapse_id: String,
        body: Value,
    }
    let apns_hits: Arc<AsyncMutex<Vec<ApnsCapture>>> = Arc::new(AsyncMutex::new(Vec::new()));
    let hits_srv = apns_hits.clone();
    let apns_router = Router::new().route(
        "/3/device/{tok}",
        post(
            move |AxumPath(tok): AxumPath<String>, headers: HeaderMap, body: axum::body::Bytes| {
                let hits = hits_srv.clone();
                async move {
                    let h = |name: &str| {
                        headers
                            .get(name)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned()
                    };
                    let json_body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    hits.lock().await.push(ApnsCapture {
                        token: tok,
                        push_type: h("apns-push-type"),
                        topic: h("apns-topic"),
                        priority: h("apns-priority"),
                        collapse_id: h("apns-collapse-id"),
                        body: json_body,
                    });
                    (StatusCode::OK, "")
                }
            },
        ),
    );
    let apns_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let apns_addr = apns_listener.local_addr().unwrap();
    let apns_task = tokio::spawn(async move {
        let _ = axum::serve(apns_listener, apns_router).await;
    });

    // 2. Real in-process `crates/relay` router with real APNs route pointed at mock APNs.
    let pem = relay::push::apns::generate_test_p256_pem();
    let push_cfg = relay::push::PushConfig {
        apns_key: Some(pem),
        apns_key_id: Some("9D5S96C49W".into()),
        apns_team: Some("8H548FVL95".into()),
        apns_topics: vec!["io.theuth.ios".into()],
        push_upstream: "none".into(),
        push_serve: relay::push::ServeMode::Open,
        widget_coalesce_secs: 0,
        apns_host: Some(format!("http://{apns_addr}")),
        ..Default::default()
    };
    let (relay_app, relay_core, _relay_widgets) =
        relay::App::for_inproc_test(push_cfg).expect("relay app");
    let relay_router = relay::build_router(relay_app);
    let relay_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay_listener.local_addr().unwrap();
    let relay_task = tokio::spawn(async move {
        let _ = axum::serve(
            relay_listener,
            relay_router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let relay_ws_url = format!("ws://{relay_addr}");

    // 3. Real `LinkActor` connected over a real WS uplink to the in-process relay.
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().to_path_buf();
    let cfg = figment::Figment::new().merge(figment::providers::Serialized::defaults(json!({
        "tools": {
            "policy": {
                "read_only": "allow",
                "mutating": "allow",
                "destructive": "allow"
            }
        }
    })));
    let rt = Runtime::new(cfg, data_dir.clone());
    crate::declare_wire(&rt).await.unwrap();
    link::declare_wire(&rt).await.unwrap();
    decks::declare_wire(&rt).await.unwrap();
    document::declare_wire(&rt).await.unwrap();
    tools::declare_wire(&rt).await.unwrap();

    let eng = Identity::from_private([0x11; 32]);
    let dev = Identity::from_private([0x22; 32]);
    let link_actor = link::LinkActor::spawn_for_widget_test(
        rt.clone(),
        relay_ws_url.clone(),
        eng.clone(),
        vec![sample_paired_device_row(&dev)],
        WidgetPushBudget::new(Duration::ZERO, 10, 48),
    );

    // Wait for the real Noise NK uplink handshake to connect to the in-process relay.
    let mut connected = false;
    for _ in 0..100 {
        if link_actor.ask(link::Status).await.unwrap().connected {
            connected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(connected, "LinkActor failed to connect to in-process relay");

    // Register the iOS device's WidgetKit APNs push token via link::SetWidgetPush.
    let widget_push_token = "ab".repeat(32);
    let push_state = link_actor
        .ask(link::SetWidgetPush {
            key: dev.public,
            reg: Some(link::WidgetPushRegistration {
                token: widget_push_token.clone(),
                app: "io.theuth.ios".into(),
                topic: Some("io.theuth.ios.push-type.widgets".into()),
                sandbox: false,
                widget_ids: vec![],
            }),
        })
        .await
        .unwrap();
    assert!(push_state.enabled && push_state.relay_push);

    // 4. Real `DeckSupervisor` with a Monty script emitting frames & handling `bump` action.
    let registry = tools::registry::start(&rt).await.unwrap();
    let doc_store = document::store::Store::open(&data_dir).await.unwrap();
    let (ev_tx, _ev_rx) = tokio::sync::mpsc::unbounded_channel();
    let helper = document::helper::Helper::new(ev_tx, rt.shutdown.clone());
    let doc_actor = DocumentActor::spawn(DocumentActor::new(
        doc_store,
        helper,
        DocumentsConfig::default(),
        rt.clone(),
    ));
    let deck_store = DeckStore::open(&data_dir).await.unwrap();
    let pool = agent::repl::test_pool(2).await.expect("inproc test pool");
    let (sup_inst, _shared) = DeckSupervisor::new(
        deck_store,
        rt.clone(),
        doc_actor,
        registry.clone(),
        Some(pool),
    );
    let decks_actor = DeckSupervisor::spawn(sup_inst);

    let deck = decks_actor
        .ask(CreateDeckMsg {
            title: Some("Widget Counter Deck".into()),
            description: None,
            example: false,
            template: None,
            project: None,
            by: document::Principal::Owner { device: None },
        })
        .send()
        .await
        .unwrap();
    let deck_id = deck.doc.doc_id.clone();

    let script = r#"
counter = 0

async def on_start(last_state):
    global counter
    counter = 10

async def on_step():
    global counter
    counter += 1
    deck_emit({"counter": counter, "status": "ok"}, durable=True)
    deck_sleep(60.0)

async def on_action(action, args, ctx):
    global counter
    delta = int(args.get("delta", 1))
    counter += delta
    deck_emit({"counter": counter, "status": "bumped"}, durable=True)
    return {"counter": counter, "status": "bumped"}
"#;
    let rev = decks_actor
        .ask(ProposeScriptMsg {
            deck_id: deck_id.clone(),
            code: script.into(),
            declared_actions: vec![DeclaredAction {
                name: "bump".into(),
                title: "Bump".into(),
                description: "Increment counter".into(),
                schema: json!({
                    "type": "object",
                    "properties": { "delta": { "type": "integer", "minimum": 1, "maximum": 100 } },
                    "required": ["delta"],
                    "additionalProperties": false
                }),
                mutates_state: true,
                allow_while_paused: true,
            }],
            triggers: vec![],
            mode: ScriptMode::Hybrid,
            interval_secs: Some(60),
            schedule_cron: None,
            proposed_by: "owner".into(),
            change_summary: "widget e2e".into(),
        })
        .send()
        .await
        .unwrap();
    decks_actor
        .ask(ApproveScriptMsg {
            deck_id: deck_id.clone(),
            rev: rev.rev,
            expected_digest: rev.revision_sha256.clone(),
            approved_by: "owner".into(),
        })
        .send()
        .await
        .unwrap();
    let st = decks_actor
        .ask(RuntimeControlMsg {
            deck_id: deck_id.clone(),
            op: RuntimeControlOp::Start,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(st.state, RuntimeState::Streaming);

    // 5. Real `WidgetsActor` wired to real `DeckSupervisor` + real `LinkActor`.
    let widget_store = WidgetStore::open(&data_dir).await.unwrap();
    let widgets_actor = WidgetsActor::spawn(WidgetsActor::new(
        widget_store,
        rt.clone(),
        Some(decks_actor.clone()),
        Some(link_actor.clone()),
    ));
    crate::tools::register(&registry, widgets_actor.clone()).await;

    // 6. Agent invokes `widget_create` bound to the deck, with a `bump` Button deck_action.
    let session = SessionId::new();
    let create_out = registry
        .ask(tools::Invoke(ToolCall {
            id: "e2e-create".into(),
            name: "widget_create".into(),
            args: json!({
                "name": "Live Counter",
                "families": ["small", "medium"],
                "layout": {
                    "type": "Stack",
                    "dir": "v",
                    "gap": 6,
                    "children": [
                        { "type": "Metric", "label": "Counter", "value": "{{counter}}", "delta": "{{status}}" },
                        {
                            "type": "Button",
                            "label": "+5",
                            "symbol": "plus.circle",
                            "intent": {
                                "kind": "deck_action",
                                "deck": deck_id,
                                "action": "bump",
                                "args": { "delta": 5 }
                            }
                        }
                    ]
                },
                "data": { "deck": deck_id },
                "refresh": { "min_interval_secs": 300 }
            }),
            session,
            quiet: true,
        }))
        .await
        .unwrap();
    assert!(
        !create_out.is_error,
        "widget_create failed: {}",
        create_out.content
    );
    let widget_id = create_out.structured.as_ref().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 7. Assert mock APNs received a real `apns-push-type: widgets` push from the real relay!
    let mut first_push = None;
    for _ in 0..100 {
        let g = apns_hits.lock().await;
        if !g.is_empty() {
            first_push = Some(g[0].clone());
            break;
        }
        drop(g);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let push = first_push.expect("mock APNs should have received WidgetKit push");
    assert_eq!(push.token, widget_push_token);
    assert_eq!(push.push_type, "widgets");
    assert_eq!(push.topic, "io.theuth.ios.push-type.widgets");
    assert_eq!(push.priority, "5");
    assert_eq!(push.collapse_id, "w");
    assert_eq!(push.body, json!({ "aps": { "content-changed": true } }));

    // 8. Device fetches from the REAL relay mailbox via GET and decrypts with device-side keys!
    let dev_keys = MailboxKeys::derive_device(&dev.private, &eng.public).unwrap();
    let mailbox_client = WidgetMailboxClient::new(&relay_ws_url).unwrap();

    let FetchSnapshot::Snapshot {
        plaintext: snap1_bytes,
        etag: etag1,
        ..
    } = mailbox_client
        .get_and_decrypt(&dev_keys, &widget_id, None)
        .await
        .unwrap()
    else {
        panic!("expected decrypted initial snapshot from real relay mailbox");
    };
    let snap1: WidgetSnapshot = serde_json::from_slice(&snap1_bytes).unwrap();
    assert_eq!(snap1.widget_id, widget_id);
    assert_eq!(snap1.data["counter"], 11);
    assert_eq!(snap1.data["status"], "ok");

    // Conditional GET with matching ETag returns 304 Not Modified.
    assert_eq!(
        mailbox_client
            .get_and_decrypt(&dev_keys, &widget_id, Some(&etag1))
            .await
            .unwrap(),
        FetchSnapshot::NotModified
    );

    // Device fetches "specs" index from the REAL relay mailbox and decodes Vec<WidgetSpec>.
    let FetchSnapshot::Snapshot {
        plaintext: specs_bytes,
        ..
    } = mailbox_client
        .get_and_decrypt(&dev_keys, "specs", None)
        .await
        .unwrap()
    else {
        panic!("expected decrypted specs index from real relay mailbox");
    };
    let specs: Vec<WidgetSpec> = serde_json::from_slice(&specs_bytes).unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].id, widget_id);
    assert_eq!(specs[0].name, "Live Counter");

    // Settings telemetry reflects the successful push.
    let summary = widgets_actor
        .ask(GetWidgetMsg {
            id: widget_id.clone(),
        })
        .send()
        .await
        .unwrap()
        .unwrap();
    assert!(summary.last_push_ms.is_some());
    assert!(summary.pushes_today >= 1);
    assert!(summary.last_error.is_none());

    // 9. deck_action round trip: Button `bump` runs through `widget_action` (InvokeDeckActionMsg),
    //    deck's action increments counter by +5 (11 -> 16), and the next frame updates the mailbox snapshot!
    let action_resp = widgets_actor
        .ask(InvokeDeckActionMsg {
            widget_id: widget_id.clone(),
            deck_id: deck_id.clone(),
            action: "bump".into(),
            args: Some(json!({ "delta": 5 })),
            caller_id: "owner:ios-test".into(),
            allow_mutating: true,
        })
        .send()
        .await
        .unwrap();
    assert!(
        action_resp.ok,
        "deck action bump failed: {:?}",
        action_resp.error
    );

    let FetchSnapshot::Snapshot {
        plaintext: snap2_bytes,
        etag: etag2,
        ..
    } = mailbox_client
        .get_and_decrypt(&dev_keys, &widget_id, Some(&etag1))
        .await
        .unwrap()
    else {
        panic!("expected updated snapshot after deck_action bump");
    };
    assert_ne!(etag1, etag2);
    let snap2: WidgetSnapshot = serde_json::from_slice(&snap2_bytes).unwrap();
    assert_eq!(snap2.data["counter"], 16);
    assert_eq!(snap2.data["status"], "bumped");
    // Verify resolved Metric node reflects the bumped value.
    let Node::Stack { children, .. } = &snap2.layout else {
        panic!("expected Stack root");
    };
    let Node::Metric { value, delta, .. } = &children[0] else {
        panic!("expected Metric child");
    };
    assert_eq!(value, "16");
    assert_eq!(delta.as_deref(), Some("bumped"));

    // Clean shutdown of background servers.
    rt.shutdown.cancel();
    relay_core.stop();
    relay_task.abort();
    apns_task.abort();
}
