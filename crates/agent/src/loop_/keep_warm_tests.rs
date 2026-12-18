//! 01a25c7c-8688: Wake-aware Anthropic 1-hour prompt-cache keep-warm ping tests.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::vision_fallback_tests::Sink;
use super::*;
use crate::endless::TailCacheTtl;
use crate::frame::TailCacheTier;
use crate::supervisor::keep_warm::{KeepWarmSweep, RegisterTaskWakeProbe, TaskWakeProbe};

fn http_sse(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn http_json(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn anthropic_sse(input: u32, cache_write: u32, cache_read: u32) -> String {
    let body = format!(
        concat!(
            "event: message_start\n",
            "data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5-5\",\"content\":[],\"stop_reason\":null,\"usage\":{{\"input_tokens\":{input},\"cache_creation_input_tokens\":{cache_write},\"cache_read_input_tokens\":{cache_read},\"output_tokens\":1}}}}}}\n\n",
            "event: content_block_start\n",
            "data: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n",
            "event: content_block_delta\n",
            "data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"ok\"}}}}\n\n",
            "event: content_block_stop\n",
            "data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n",
            "event: message_delta\n",
            "data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":5}}}}\n\n",
            "event: message_stop\n",
            "data: {{\"type\":\"message_stop\"}}\n\n"
        ),
        input = input,
        cache_write = cache_write,
        cache_read = cache_read,
    );
    http_sse(&body)
}

fn anthropic_ping_json(input: u32, cache_write: u32, cache_read: u32) -> String {
    let body = serde_json::json!({
        "id": "msg_kw",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-5-5",
        "content": [],
        "stop_reason": "max_tokens",
        "usage": {
            "input_tokens": input,
            "cache_creation_input_tokens": cache_write,
            "cache_read_input_tokens": cache_read,
            "output_tokens": 0
        }
    })
    .to_string();
    http_json("200 OK", &body)
}

struct FlagWakeProbe(Arc<AtomicBool>);

#[async_trait::async_trait]
impl TaskWakeProbe for FlagWakeProbe {
    async fn has_pending_wake(&self, _session: SessionId, _desk: Option<&str>) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

struct KeepWarmRig {
    agents: ActorRef<crate::supervisor::Agents>,
    rx: tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    bodies: Arc<parking_lot::Mutex<Vec<String>>>,
    store: crate::store::Store,
    clock: Arc<crate::clock::MockParkClock>,
    wake_flag: Arc<AtomicBool>,
    _scratch: crate::TestDir,
}

async fn keep_warm_rig(
    tag: &str,
    responses: Vec<String>,
    policy: TailCacheTtl,
    keep_warm_pings: Option<bool>,
) -> KeepWarmRig {
    let t0 = 1_800_000_000_000u64;
    let clock = crate::clock::MockParkClock::new(t0);
    let scratch = crate::test_dir(tag);
    let dir = scratch.path().to_path_buf();
    let (base_url, _hits, bodies) = super::tests::fake_openai(responses).await;
    let mut agents_val = crate::supervisor::tests::agents_with_keys(dir.clone(), "fake").await;
    agents_val.clock = clock.clone();
    agents_val.auth_for_test().gateways.write().unwrap().insert(
        "fake".into(),
        crate::providers::Gateway {
            base_url,
            key: "k".into(),
            runtime: None,
            protocol: Some(crate::providers::GatewayProtocol::Anthropic),
        },
    );
    let store = agents_val.store.clone();
    let rt = agents_val.rt.clone();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let sink = kameo::actor::Spawn::spawn(Sink(tx));
    rt.subscribe::<Sink, AgentEvent>(&sink).await;
    let agents = kameo::actor::Spawn::spawn(agents_val);
    // Register as AGENT_ACTOR so `continuation::notify(InputConsumed / TurnReturned)`
    // reaches this test supervisor's ledger cleanly.
    if let Ok(Some(prev)) =
        kameo::actor::ActorRef::<crate::supervisor::Agents>::lookup(crate::AGENT_ACTOR)
    {
        prev.kill();
        prev.wait_for_shutdown().await;
    }
    kameo::registry::ACTOR_REGISTRY
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(crate::AGENT_ACTOR);
    agents.register(crate::AGENT_ACTOR).unwrap();
    rt.subscribe::<crate::supervisor::Agents, AgentEvent>(&agents)
        .await;
    let wake_flag = Arc::new(AtomicBool::new(false));
    agents
        .tell(RegisterTaskWakeProbe(Arc::new(FlagWakeProbe(Arc::clone(
            &wake_flag,
        )))))
        .await
        .unwrap();
    let mut cfg = agents.ask(crate::GetEndlessSettings).await.unwrap();
    cfg.tail_cache_ttl = policy;
    cfg.keep_warm_pings = keep_warm_pings;
    agents
        .ask(crate::SetEndlessSettings { config: cfg })
        .await
        .unwrap();
    KeepWarmRig {
        agents,
        rx,
        bodies,
        store,
        clock,
        wake_flag,
        _scratch: scratch,
    }
}

impl KeepWarmRig {
    async fn run_turn(&mut self, sid: SessionId, text: &str) {
        self.agents
            .tell(crate::SendInput {
                session: Some(sid),
                text: text.into(),
                files: Vec::new(),
                delivery: crate::Delivery::NextTurn,
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();
        let res = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let ev = self.rx.recv().await.expect("event stream open");
                if matches!(ev, AgentEvent::TurnFinished { session, .. } if session == sid) {
                    return;
                }
            }
        })
        .await;
        assert!(res.is_ok(), "turn timed out for {sid}");
        // Wait until `Session` has processed `TurnTaskDone` and returned `TurnReturned`
        // to `Agents` so the session is genuinely idle before the test sweeps.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if let Ok(map) = self.agents.ask(crate::ActivityOf(vec![sid])).await
                && map.get(&sid).is_none_or(|a| a.turn_started_at.is_none())
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn create_session(&self) -> SessionId {
        let sid = SessionId::new();
        self.store
            .create_session(sid, "fake/claude-sonnet-5-5", None, None, None)
            .await
            .unwrap();
        // Suppress detached title/suggest calls so mock server responses map 1:1 to turns & pings.
        self.store.set_title(sid, "kw-test").await.unwrap();
        self.store.set_user_titled(sid).await.unwrap();
        self.store.set_unattended(sid).await.unwrap();
        sid
    }

    async fn teardown(self) {
        self.agents.kill();
        self.agents.wait_for_shutdown().await;
        kameo::registry::ACTOR_REGISTRY
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(crate::AGENT_ACTOR);
    }
}

/// 01a25c7c-8688: pure rule tests for 50/100 min cadence, 60 min expiry guard,
/// max 2 pings per idle stretch, and Hermes's 2-consecutive-miss stop rule.
#[test]
fn keep_warm_pure_timing_and_miss_rules() {
    let t0 = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let mut s = TailCacheState {
        promoted: true,
        last_started_at: Some(t0),
        last_prompt_tokens: Some(15_000),
        ..Default::default()
    };
    // 5m tier never pings.
    assert!(!keep_warm_ping_due(
        TailCacheTier::FiveMin,
        s,
        t0 + chrono::Duration::minutes(50)
    ));
    // Under 50 min: not due.
    assert!(!keep_warm_ping_due(
        TailCacheTier::OneHour,
        s,
        t0 + chrono::Duration::minutes(49)
    ));
    // At 50 min: due!
    assert!(keep_warm_ping_due(
        TailCacheTier::OneHour,
        s,
        t0 + chrono::Duration::minutes(50)
    ));
    // At 60 min (already expired): do not waste a ping.
    assert!(!keep_warm_ping_due(
        TailCacheTier::OneHour,
        s,
        t0 + chrono::Duration::minutes(60)
    ));

    // Ping #1 at 50 min hits!
    let t1 = t0 + chrono::Duration::minutes(50);
    assert!(record_keep_warm_ping_outcome(&mut s, t1, 15_000, 14_500));
    assert_eq!(s.idle_pings, 1);
    assert_eq!(s.consecutive_ping_misses, 0);
    assert!(!s.keep_warm_disabled);

    // At 99 min (49 min after ping #1): not due.
    assert!(!keep_warm_ping_due(
        TailCacheTier::OneHour,
        s,
        t0 + chrono::Duration::minutes(99)
    ));
    // At 100 min (50 min after ping #1): due!
    let t2 = t0 + chrono::Duration::minutes(100);
    assert!(keep_warm_ping_due(TailCacheTier::OneHour, s, t2));

    // Ping #2 hits: now at max 2 pings for this idle stretch.
    assert!(record_keep_warm_ping_outcome(&mut s, t2, 15_000, 14_500));
    assert_eq!(s.idle_pings, 2);
    assert!(!keep_warm_ping_due(
        TailCacheTier::OneHour,
        s,
        t0 + chrono::Duration::minutes(150)
    ));

    // Hermes stop rule: 2 misses in a row disable pinging for this session.
    let mut m = TailCacheState {
        promoted: true,
        last_started_at: Some(t0),
        last_prompt_tokens: Some(15_000),
        ..Default::default()
    };
    assert!(!record_keep_warm_ping_outcome(&mut m, t1, 15_000, 0));
    assert_eq!(m.consecutive_ping_misses, 1);
    assert!(!m.keep_warm_disabled);
    assert!(!record_keep_warm_ping_outcome(&mut m, t2, 15_000, 200));
    assert_eq!(m.consecutive_ping_misses, 2);
    assert!(m.keep_warm_disabled);
    // Even after a real turn resets idle_pings, keep_warm_disabled stays off.
    m.idle_pings = 0;
    m.last_ping_at = None;
    assert!(!keep_warm_ping_due(TailCacheTier::OneHour, m, t1));
}

/// 01a25c7c-8688: pings fire ONLY when a wake is pending, at 50 and 100 min
/// (max 2 per idle stretch), send exact matching frame with `max_tokens: 0` and
/// `stream: false`, record `CallKind::KeepWarm`, and leave the transcript untouched.
#[test]
fn keep_warm_requires_pending_wake_caps_at_two_and_preserves_transcript() {
    crate::with_test_registry(async {
        let reg_dir = crate::test_dir("kw-reg-1");
        let (_registry, _holds) =
            super::durability_tests::registry(reg_dir.path(), &reg_dir.path().join("hits"), false)
                .await;
        let responses = vec![
            // Turn 1 (1h tier): prompt=12_000.
            anthropic_sse(2_000, 10_000, 0),
            // Ping #1 at 50 min: reads 12_000 from cache, 0 write.
            anthropic_ping_json(0, 0, 12_000),
            // Ping #2 at 100 min: reads 12_000 from cache, 0 write.
            anthropic_ping_json(0, 0, 12_000),
        ];
        let mut r = keep_warm_rig("kw-wake-cap", responses, TailCacheTtl::OneHour, None).await;
        let sid = r.create_session().await;
        r.run_turn(sid, "hello world").await;

        let (_, _, history_before) = r.store.frame(sid).await.unwrap();
        let msg_count_before = history_before.len();
        assert_eq!(r.bodies.lock().len(), 1);

        // Advance to 50 min with NO pending wake -> NO ping!
        r.clock.advance(Duration::from_secs(50 * 60));
        let out = r.agents.ask(KeepWarmSweep).await.unwrap();
        assert!(out.is_empty(), "no pending wake must not fire: {out:?}");
        assert_eq!(r.bodies.lock().len(), 1);

        // Enable a pending wake (e.g. task wake / live blocker) -> Ping #1 fires!
        r.wake_flag.store(true, Ordering::SeqCst);
        let out1 = r.agents.ask(KeepWarmSweep).await.unwrap();
        assert_eq!(out1.len(), 1);
        assert!(
            matches!(
                out1[0],
                (
                    s,
                    KeepWarmOutcome::Hit {
                        cache_read: 12_000,
                        cache_write: 0,
                        max_tokens_used: 0
                    }
                ) if s == sid
            ),
            "unexpected ping #1 outcome: {out1:?}"
        );
        assert_eq!(r.bodies.lock().len(), 2);

        // Verify Ping #1 request body matches Turn 1's system, tools, messages,
        // thinking, and output_config, with `max_tokens: 0` and `stream: false`.
        let bodies = r.bodies.lock().clone();
        let b0: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
        let b1: serde_json::Value = serde_json::from_str(&bodies[1]).unwrap();
        assert_eq!(b1["max_tokens"], serde_json::json!(0), "{b1}");
        assert_eq!(b1["stream"], serde_json::json!(false), "{b1}");
        assert_eq!(b1["system"], b0["system"], "system prompt must match");
        assert_eq!(b1["tools"], b0["tools"], "tools must match");
        assert_eq!(b1["messages"], b0["messages"], "messages must match");
        assert_eq!(b1["thinking"], b0["thinking"], "thinking config must match");
        assert_eq!(
            b1["output_config"], b0["output_config"],
            "output_config must match"
        );

        // At 99 min (49 min after ping #1): too early for ping #2.
        r.clock.advance(Duration::from_secs(49 * 60));
        assert!(r.agents.ask(KeepWarmSweep).await.unwrap().is_empty());

        // At 100 min (50 min after ping #1): Ping #2 fires!
        r.clock.advance(Duration::from_secs(60));
        let out2 = r.agents.ask(KeepWarmSweep).await.unwrap();
        assert_eq!(out2.len(), 1);
        assert!(matches!(out2[0].1, KeepWarmOutcome::Hit { .. }));
        assert_eq!(r.bodies.lock().len(), 3);

        // At 150 min: already sent 2 pings in this idle stretch -> NO 3rd ping!
        r.clock.advance(Duration::from_secs(50 * 60));
        let out3 = r.agents.ask(KeepWarmSweep).await.unwrap();
        assert!(
            out3.is_empty(),
            "must cap at 2 pings per idle stretch: {out3:?}"
        );
        assert_eq!(r.bodies.lock().len(), 3);

        // Transcript is completely untouched by the 2 pings.
        let (_, _, history_after) = r.store.frame(sid).await.unwrap();
        assert_eq!(history_after.len(), msg_count_before);

        // Accounting ledger recorded exactly 1 `round` and 2 `keep_warm` calls.
        let kinds: Vec<(String, i64)> = sqlx::query_as(
            "SELECT kind, COUNT(*) FROM model_calls WHERE owner_id = ? GROUP BY kind ORDER BY kind",
        )
        .bind(sid.to_string())
        .fetch_all(r.store.pool())
        .await
        .unwrap();
        assert_eq!(
            kinds,
            vec![("keep_warm".to_owned(), 2), ("round".to_owned(), 1)]
        );
        r.teardown().await;
    });
}

/// 01a25c7c-8688: a real turn cancels/resets the idle ping stretch so pings do
/// not fire until 50 min after the new turn, and a fresh 2-ping budget starts.
#[test]
fn keep_warm_real_turn_cancels_and_resets_idle_stretch() {
    crate::with_test_registry(async {
        let reg_dir = crate::test_dir("kw-reg-reset");
        let (_registry, _holds) =
            super::durability_tests::registry(reg_dir.path(), &reg_dir.path().join("hits"), false)
                .await;
        let responses = vec![
            // Turn 1
            anthropic_sse(2_000, 10_000, 0),
            // Ping #1 at 50 min
            anthropic_ping_json(0, 0, 12_000),
            // Turn 2 at 70 min (cancels/resets the idle stretch before ping #2)
            anthropic_sse(1_000, 0, 12_000),
            // New Ping #1 at 70 + 50 = 120 min
            anthropic_ping_json(0, 0, 13_000),
        ];
        let mut r = keep_warm_rig("kw-reset", responses, TailCacheTtl::OneHour, None).await;
        let sid = r.create_session().await;
        r.wake_flag.store(true, Ordering::SeqCst);

        r.run_turn(sid, "turn 1").await;
        r.clock.advance(Duration::from_secs(50 * 60));
        assert_eq!(r.agents.ask(KeepWarmSweep).await.unwrap().len(), 1);

        // Real turn at +20 min (total 70 min).
        r.clock.advance(Duration::from_secs(20 * 60));
        r.run_turn(sid, "turn 2").await;

        let tc = r.store.tail_cache(sid).await.unwrap();
        assert_eq!(tc.idle_pings, 0);
        assert!(tc.last_ping_at.is_none());

        // At +30 min after Turn 2 (would have been 100 min after Turn 1): NO ping!
        r.clock.advance(Duration::from_secs(30 * 60));
        assert!(r.agents.ask(KeepWarmSweep).await.unwrap().is_empty());

        // At +50 min after Turn 2: fresh Ping #1 fires!
        r.clock.advance(Duration::from_secs(20 * 60));
        let out = r.agents.ask(KeepWarmSweep).await.unwrap();
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0].1, KeepWarmOutcome::Hit { .. }));
        r.teardown().await;
    });
}

/// 01a25c7c-8688: Hermes's stop rule — 2 consecutive ping misses disable
/// pinging for that session permanently (even across later turns).
#[test]
fn keep_warm_two_consecutive_misses_disable_session() {
    crate::with_test_registry(async {
        let reg_dir = crate::test_dir("kw-reg-miss");
        let (_registry, _holds) =
            super::durability_tests::registry(reg_dir.path(), &reg_dir.path().join("hits"), false)
                .await;
        let responses = vec![
            // Turn 1
            anthropic_sse(2_000, 10_000, 0),
            // Ping #1 at 50 min: MISS (cache_read = 0)
            anthropic_ping_json(12_000, 0, 0),
            // Ping #2 at 100 min: MISS (cache_read = 100 << 12_000) -> disables!
            anthropic_ping_json(11_900, 0, 100),
            // Turn 2 later: resets idle_pings, but keep_warm_disabled stays true!
            anthropic_sse(2_000, 10_000, 0),
        ];
        let mut r = keep_warm_rig("kw-miss", responses, TailCacheTtl::OneHour, None).await;
        let sid = r.create_session().await;
        r.wake_flag.store(true, Ordering::SeqCst);

        r.run_turn(sid, "turn 1").await;

        r.clock.advance(Duration::from_secs(50 * 60));
        let out1 = r.agents.ask(KeepWarmSweep).await.unwrap();
        assert!(matches!(
            out1[0].1,
            KeepWarmOutcome::Miss {
                consecutive_misses: 1,
                disabled: false,
                ..
            }
        ));

        r.clock.advance(Duration::from_secs(50 * 60));
        let out2 = r.agents.ask(KeepWarmSweep).await.unwrap();
        assert!(matches!(
            out2[0].1,
            KeepWarmOutcome::Miss {
                consecutive_misses: 2,
                disabled: true,
                ..
            }
        ));

        // Even after a real turn and another 50-min idle gap, pinging stays OFF.
        r.clock.advance(Duration::from_secs(10 * 60));
        r.run_turn(sid, "turn 2").await;
        r.clock.advance(Duration::from_secs(50 * 60));
        let out3 = r.agents.ask(KeepWarmSweep).await.unwrap();
        assert!(
            out3.is_empty(),
            "disabled session must not ping again: {out3:?}"
        );
        assert!(r.store.tail_cache(sid).await.unwrap().keep_warm_disabled);
        r.teardown().await;
    });
}

/// 01a25c7c-8688: durable `waits` rows and running `jobs` rows count as pending
/// wakes, and `max_tokens: 0` refusal falls back cleanly to `max_tokens: 1`.
#[test]
fn keep_warm_durable_wait_and_max_tokens_zero_fallback() {
    crate::with_test_registry(async {
        let reg_dir = crate::test_dir("kw-reg-wait");
        let (_registry, _holds) =
            super::durability_tests::registry(reg_dir.path(), &reg_dir.path().join("hits"), false)
                .await;
        let responses = vec![
            // Turn 1
            anthropic_sse(2_000, 10_000, 0),
            // Ping attempt 0 with max_tokens=0 refused by provider
            http_json(
                "400 Bad Request",
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: must be >= 1"}}"#,
            ),
            // Ping attempt 1 fallback with max_tokens=1 succeeds!
            anthropic_ping_json(0, 0, 12_000),
        ];
        let mut r = keep_warm_rig("kw-wait-fb", responses, TailCacheTtl::OneHour, None).await;
        let sid = r.create_session().await;
        r.run_turn(sid, "start work").await;

        // Insert a live child_result wait row in `waits` (wake_flag stays false!).
        sqlx::query(
            "INSERT INTO waits (session_id, tool_call_id, kind, target, deadline, payload) \
             VALUES (?1, 'tc1', 'child_result', 'child-1', NULL, '{}')",
        )
        .bind(sid.to_string())
        .execute(r.store.pool())
        .await
        .unwrap();

        r.clock.advance(Duration::from_secs(50 * 60));
        let out = r.agents.ask(KeepWarmSweep).await.unwrap();
        assert_eq!(out.len(), 1);
        assert!(
            matches!(
                out[0].1,
                KeepWarmOutcome::Hit {
                    cache_read: 12_000,
                    max_tokens_used: 1,
                    ..
                }
            ),
            "expected max_tokens=1 fallback hit: {out:?}"
        );
        let bodies = r.bodies.lock().clone();
        assert_eq!(bodies.len(), 3);
        let b1: serde_json::Value = serde_json::from_str(&bodies[1]).unwrap();
        let b2: serde_json::Value = serde_json::from_str(&bodies[2]).unwrap();
        assert_eq!(b1["max_tokens"], serde_json::json!(0));
        assert_eq!(b2["max_tokens"], serde_json::json!(1));
        r.teardown().await;
    });
}

/// 01a25c7c-8688: setting default is OFF on Claude subscription routes and ON
/// on API-key routes, using the backend's route logic; explicit setting overrides.
#[tokio::test]
async fn keep_warm_setting_defaults_by_route_and_persists() {
    let dir = crate::test_dir("kw-route-default");
    let a = crate::supervisor::tests::agents_with_keys(dir.path().to_path_buf(), "anthropic").await;
    let catalog = models::Catalog::load(std::path::Path::new("/nonexistent"));
    let resolved = catalog
        .resolve("anthropic/claude-opus-5-5", &|_| true)
        .unwrap();

    // 1. API-key route (no oauth login): defaults ON.
    assert!(!crate::backend::is_anthropic_subscription_route(
        &resolved,
        a.auth_for_test()
    ));
    assert!(crate::backend::keep_warm_enabled_for_model(
        None,
        &resolved,
        a.auth_for_test()
    ));
    assert!(!crate::backend::keep_warm_enabled_for_model(
        Some(false),
        &resolved,
        a.auth_for_test()
    ));

    // 2. Claude subscription route (oauth login, no API key in vault): defaults OFF!
    let auth = a.auth_for_test();
    auth.set_vault(None);
    auth.oauth
        .save(
            "anthropic",
            &oauth::Tokens {
                access_token: "sub-token".into(),
                refresh_token: None,
                expires_at: 4_102_444_800,
                account_id: None,
                plan_type: None,
            },
        )
        .await
        .unwrap();
    assert!(crate::backend::is_anthropic_subscription_route(
        &resolved,
        a.auth_for_test()
    ));
    assert!(!crate::backend::keep_warm_enabled_for_model(
        None,
        &resolved,
        a.auth_for_test()
    ));
    // Owner opt-in overrides subscription default.
    assert!(crate::backend::keep_warm_enabled_for_model(
        Some(true),
        &resolved,
        a.auth_for_test()
    ));

    // 3. GetEndlessSettings exposes keep_warm_pings_default = Some(false) on subscription,
    //    and SetEndlessSettings persists explicit keep_warm_pings to config.yaml.
    let agents: ActorRef<crate::supervisor::Agents> = kameo::actor::Spawn::spawn(a);
    let got = agents.ask(crate::GetEndlessSettings).await.unwrap();
    assert_eq!(got.keep_warm_pings, None);
    assert_eq!(got.keep_warm_pings_default, Some(false));

    let mut next = got.clone();
    next.keep_warm_pings = Some(true);
    let saved = agents
        .ask(crate::SetEndlessSettings { config: next })
        .await
        .unwrap();
    assert_eq!(saved.keep_warm_pings, Some(true));
    assert_eq!(saved.keep_warm_pings_default, Some(false));
    let yaml = std::fs::read_to_string(dir.path().join("config.yaml")).unwrap();
    assert!(yaml.contains("keep_warm_pings: true"), "{yaml}");
}
