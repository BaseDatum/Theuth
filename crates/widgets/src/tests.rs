//! Comprehensive tests for `widgets`:
//! - Closed `Node` set validation & rejection of unknown/malformed nodes and unsafe URLs
//! - `{{path}}` / `{{path|default}}` binding resolution across all node types (including Gauge, Sparkline, List, Button, Date)
//! - Deck-bound data slicing & static data snapshots
//! - Push rate limiting (`refresh.min_interval_secs`), deduplication, and 60/day daily budget
//! - ChaCha20-Poly1305 + X25519/HKDF-SHA256 encrypted snapshot envelope round-trip + HTTP relay mailbox delivery
//! - SQLite store + `replica::attach` mesh sync round-trip
//! - End-to-end agent tools (`widget_create`, `widget_update`, `widget_list`, `widget_delete`, `widget_preview`)
//! - `deck_action` intent authorization check

use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use kameo::actor::Spawn;
use parking_lot::Mutex;
use runtime::{Runtime, SessionId};
use serde_json::{Value, json};
use tempfile::TempDir;
use tools::{ListTools, ToolCall};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::actor::{
    CreateWidgetMsg, DeckFrameUpdatedMsg, InvokeDeckActionMsg, StaticTargetProvider, WidgetsActor,
};
use crate::model::{
    ButtonIntent, DAILY_PUSH_BUDGET, DateStyle, ItemsOrBind, ListItem, Node, NumberOrBind,
    TextStyle, Tone, ValuesOrBind, WidgetDataSource, WidgetFamily, WidgetRefresh, WidgetSnapshot,
    WidgetSpec, WidgetTap, generate_widget_id,
};
use crate::relay_client::{
    HttpWidgetRelayClient, PushDeliveryReport, WidgetMailboxPayload, WidgetPushTarget,
    WidgetRelayClient, derive_widget_key, open_snapshot, relay_http_origin, seal_snapshot,
};
use crate::render::{Client, WidgetRenderAnswer, WidgetRenderRequested, set_test_feed_override};
use crate::snapshot::{
    DAY_MS, PushGateDecision, PushRateState, build_snapshot, evaluate_push_gate,
    interpolate_template, resolve_data, resolve_node, snapshot_content_hash,
};
use crate::store::WidgetStore;
use crate::validate::{parse_and_validate_layout, validate_spec};

// ---------------------------------------------------------------------------
// Recording relay mock for actor & tool tests
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RecordingRelay {
    pushes: Mutex<Vec<(WidgetSnapshot, usize)>>,
}

impl RecordingRelay {
    fn count(&self) -> usize {
        self.pushes.lock().len()
    }

    fn last_snapshot(&self) -> Option<WidgetSnapshot> {
        self.pushes.lock().last().map(|(s, _)| s.clone())
    }
}

#[async_trait]
impl WidgetRelayClient for RecordingRelay {
    async fn push_snapshot(
        &self,
        snapshot: &WidgetSnapshot,
        targets: &[WidgetPushTarget],
    ) -> Result<PushDeliveryReport, String> {
        self.pushes.lock().push((snapshot.clone(), targets.len()));
        Ok(PushDeliveryReport {
            attempted: targets.len(),
            delivered: targets.len(),
            skipped_no_targets: targets.is_empty(),
            warning: None,
        })
    }
}

fn sample_target() -> WidgetPushTarget {
    WidgetPushTarget {
        device_id: "dev12345".into(),
        pairing_key: [0x42u8; 32],
        push_token: Some("ab".repeat(32)),
        app_id: "io.theuth.ios".into(),
        sandbox: false,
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
// 3. Rate limiting & daily budget tests
// ---------------------------------------------------------------------------

#[test]
fn rate_limiter_enforces_min_interval_dedup_and_daily_budget() {
    let mut state = PushRateState::default();
    let day0 = 20_000 * DAY_MS + 1_000;

    // First push allowed.
    assert_eq!(
        evaluate_push_gate(&state, 900, DAILY_PUSH_BUDGET, "h1", day0, false),
        PushGateDecision::Allow
    );
    state.record_push(day0, "h1".into());

    // Identical content hash skipped as Unchanged.
    assert_eq!(
        evaluate_push_gate(
            &state,
            900,
            DAILY_PUSH_BUDGET,
            "h1",
            day0 + 1_000_000,
            false
        ),
        PushGateDecision::Unchanged
    );

    // Different content hash within min_interval_secs (900s) is rate-limited.
    assert_eq!(
        evaluate_push_gate(&state, 900, DAILY_PUSH_BUDGET, "h2", day0 + 300_000, false),
        PushGateDecision::MinInterval {
            retry_after_ms: 600_000
        }
    );

    // After 900s elapsed, allowed.
    assert_eq!(
        evaluate_push_gate(&state, 900, DAILY_PUSH_BUDGET, "h2", day0 + 900_000, false),
        PushGateDecision::Allow
    );

    // Exhaust 60/day budget.
    for i in 1..DAILY_PUSH_BUDGET {
        let t = day0 + u64::from(i) * 900_000;
        state.record_push(t, format!("hash_{i}"));
    }
    assert_eq!(state.pushes_for_day(day0), DAILY_PUSH_BUDGET);
    assert_eq!(
        evaluate_push_gate(
            &state,
            900,
            DAILY_PUSH_BUDGET,
            "hash_new",
            day0 + 60 * 900_000,
            true // even force respects daily budget
        ),
        PushGateDecision::DailyBudgetExhausted {
            pushes_today: DAILY_PUSH_BUDGET,
            budget: DAILY_PUSH_BUDGET,
        }
    );

    // Next UTC day resets budget!
    let day1 = day0 + DAY_MS;
    assert_eq!(
        evaluate_push_gate(&state, 900, DAILY_PUSH_BUDGET, "hash_day1", day1, false),
        PushGateDecision::Allow
    );
}

// ---------------------------------------------------------------------------
// 4. Encrypted relay mailbox tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn relay_client_encrypts_and_posts_to_mailbox() {
    let key = derive_widget_key(&[0x55u8; 32]);
    let snap = WidgetSnapshot {
        widget_id: "w_01J00000000000000000000003".into(),
        rev: 2,
        generated_ms: 1_765_927_600_000,
        layout: Node::Text {
            text: "92%".into(),
            style: TextStyle::Title,
            tone: Some(Tone::Success),
            lines: Some(1),
        },
        data: json!({ "passRate": 92 }),
        stale_after_ms: 1_765_929_400_000,
    };

    let sealed = seal_snapshot(&snap, &key).expect("seal");
    let opened = open_snapshot(&sealed, &snap.widget_id, snap.rev, &key).expect("open");
    assert_eq!(opened, snap);

    // Tampered rev (AAD mismatch) must fail decryption.
    assert!(open_snapshot(&sealed, &snap.widget_id, snap.rev + 1, &key).is_err());

    // Wrong key must fail decryption.
    let bad_key = derive_widget_key(&[0x99u8; 32]);
    assert!(open_snapshot(&sealed, &snap.widget_id, snap.rev, &bad_key).is_err());

    // Verify HTTP POST to mock relay mailbox.
    assert_eq!(
        relay_http_origin("wss://relay.theuth.io/"),
        "https://relay.theuth.io"
    );
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/widgets/v1/mailbox/dev12345/{}",
            snap.widget_id
        )))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let client = HttpWidgetRelayClient::new(&server.uri());
    let target = sample_target();
    let report = client
        .push_snapshot(&snap, std::slice::from_ref(&target))
        .await
        .expect("relay push ok");
    assert_eq!(report.attempted, 1);
    assert_eq!(report.delivered, 1);

    // Inspect captured HTTP body and decrypt it with the device key.
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1);
    let body: WidgetMailboxPayload = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(body.widget_id, snap.widget_id);
    assert_eq!(body.envelope.v, 1);
    assert_eq!(body.envelope.alg, "chacha20poly1305");
    assert_eq!(body.app_id, "io.theuth.ios");
    assert!(body.trigger_push);
    let dev_key = derive_widget_key(&target.pairing_key);
    let decrypted = open_snapshot(&body.envelope, &body.widget_id, body.rev, &dev_key).unwrap();
    assert_eq!(decrypted, snap);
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
// 6. Actor deck-frame push trigger + rate limiting + agent tools + preview
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agent_tools_crud_deck_frame_pushes_and_preview() {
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
    let relay = Arc::new(RecordingRelay::default());
    let targets = Arc::new(StaticTargetProvider(Mutex::new(vec![sample_target()])));

    let actor = WidgetsActor::spawn(
        WidgetsActor::new(store, rt.clone(), None, relay.clone(), targets).with_daily_budget(3),
    );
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

    // 1. widget_create (validates closed Node set, stores, triggers initial push #1)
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
    assert_eq!(relay.count(), 1);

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

    // 3. Deck frame updates on a fixed deterministic UTC day (immune to wall-clock midnight crossings):
    //    - First frame at day_base + 60s (< 300s min_interval from create? No, create was at wall clock;
    //      use explicit deterministic timestamps on day_base to test interval, dedup, and 3/day budget).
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
    // Push #1 on day_base (relay total = 2)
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
    assert_eq!(relay.count(), 2);
    let pushed = relay.last_snapshot().unwrap();
    assert_eq!(pushed.data["passPct"], 95);

    // Different frame within min_interval_secs (60s < 300s) -> rate-limited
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
    assert_eq!(relay.count(), 2);

    // Identical frame after min_interval_secs -> unchanged (doesn't burn push quota)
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
    assert_eq!(relay.count(), 2);

    // Push #2 and #3 on day_base -> exhausts test daily_budget=3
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
    let r3 = actor
        .ask(DeckFrameUpdatedMsg {
            deck_id: "theuth-ci".into(),
            frame: json!({ "summary": { "passRate": 0.6, "passPct": 60 } }),
            now_ms_override: Some(day_base + 800_000),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r3.allowed, 1);
    assert_eq!(relay.count(), 4);

    // Push #4 on the same UTC day is blocked by daily budget (3/3)
    let r4 = actor
        .ask(DeckFrameUpdatedMsg {
            deck_id: "theuth-ci".into(),
            frame: json!({ "summary": { "passRate": 0.5, "passPct": 50 } }),
            now_ms_override: Some(day_base + 1_200_000),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r4.rate_limited_budget, 1);
    assert_eq!(relay.count(), 4);

    // 4. widget_update bumps rev to 2 (runs at wall-clock UTC day, separate from day_base)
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
    assert_eq!(relay.count(), 5);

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
    let relay = Arc::new(RecordingRelay::default());
    let targets = Arc::new(StaticTargetProvider::default());
    let actor = WidgetsActor::spawn(WidgetsActor::new(store, rt, None, relay, targets));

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
async fn register_push_token_validates_and_persists() {
    let dir = TempDir::new().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let store = WidgetStore::open(dir.path()).await.unwrap();
    let relay = Arc::new(RecordingRelay::default());
    let targets = Arc::new(StaticTargetProvider::default());
    let actor = WidgetsActor::spawn(WidgetsActor::new(store.clone(), rt, None, relay, targets));

    // Reject invalid hex length
    let err = actor
        .ask(crate::actor::RegisterPushTokenMsg {
            device_id: "dev1".into(),
            widget_id: "w_01J00000000000000000000001".into(),
            push_token: "not-hex".into(),
            app_id: None,
            sandbox: false,
        })
        .send()
        .await
        .unwrap_err();
    assert!(err.to_string().contains("64 hex"));

    // Accept valid 64-char hex token and normalize to lowercase
    actor
        .ask(crate::actor::RegisterPushTokenMsg {
            device_id: "dev1".into(),
            widget_id: "*".into(),
            push_token: "AB".repeat(32),
            app_id: Some("io.theuth.ios".into()),
            sandbox: true,
        })
        .send()
        .await
        .unwrap();

    let rows = store
        .list_push_tokens_for_widget("w_01J00000000000000000000001")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].push_token, "ab".repeat(32));
    assert!(rows[0].sandbox);
    assert_eq!(rows[0].app_id, "io.theuth.ios");
}

#[tokio::test]
async fn preview_without_renderer_returns_snapshot_and_message() {
    let dir = TempDir::new().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    crate::declare_wire(&rt).await.unwrap();
    let store = WidgetStore::open(dir.path()).await.unwrap();
    let relay = Arc::new(RecordingRelay::default());
    let targets = Arc::new(StaticTargetProvider::default());
    let actor = WidgetsActor::spawn(WidgetsActor::new(store, rt, None, relay, targets));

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

#[test]
fn x25519_hkdf_mailbox_keys_match_both_sides_and_round_trip() {
    use crate::relay_client::derive_mailbox_keys_x25519;

    let engine_priv: [u8; 32] = [0x11; 32];
    let device_priv: [u8; 32] = [0x22; 32];
    let engine_pub = link::identity::public_of(&engine_priv);
    let device_pub = link::identity::public_of(&device_priv);

    let engine_side = derive_mailbox_keys_x25519(&engine_priv, &device_pub).unwrap();
    let device_side = derive_mailbox_keys_x25519(&device_priv, &engine_pub).unwrap();

    assert_eq!(engine_side.symmetric_key, device_side.symmetric_key);
    assert_eq!(engine_side.auth_token, device_side.auth_token);
    assert_eq!(engine_side.auth_token.len(), 43); // 32 bytes base64url no-pad

    let spec = WidgetSpec {
        id: generate_widget_id(1_700_000_000_000),
        name: "CI Health".into(),
        rev: 2,
        families: vec![WidgetFamily::Medium],
        layout: parse_and_validate_layout(&sample_ci_layout_json()).unwrap(),
        data: Some(WidgetDataSource::Deck {
            deck: "theuth-ci".into(),
            key: Some("summary".into()),
        }),
        refresh: WidgetRefresh {
            min_interval_secs: 900,
        },
        tap: None,
        created_by: "sess-test".into(),
        updated_ms: 1_700_000_000_000,
    };
    let snap = build_snapshot(
        &spec,
        Some(&json!({ "summary": { "passPct": 99 } })),
        1_700_000_000_000,
    );
    let sealed = seal_snapshot(&snap, &engine_side.symmetric_key).unwrap();
    let opened =
        open_snapshot(&sealed, &snap.widget_id, snap.rev, &device_side.symmetric_key).unwrap();
    assert_eq!(opened, snap);
}
