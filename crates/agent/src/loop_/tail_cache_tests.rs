//! 01a25c7c-51e0: Anthropic conversation-tail cache tier (`auto` | `5m` | `1h`)
//! and tier-aware cold detection tests.

use std::time::{Duration, Instant};

use super::vision_fallback_tests::Sink;
use super::*;
use crate::clock::ParkClock;
use crate::endless::{Endless, EndlessConfig, TailCacheTtl, TailMode, tail};
use crate::frame::TailCacheTier;

fn http_sse(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Anthropic Messages SSE response with explicit uncached, cache-write, and cache-read token counts.
fn anthropic_usage(input: u32, cache_write: u32, cache_read: u32) -> String {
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

/// Extract the `cache_control` JSON object on the last message of an Anthropic request body.
fn tail_cache_control(body: &str) -> serde_json::Value {
    let v: serde_json::Value = serde_json::from_str(body).expect("valid Anthropic JSON body");
    let msgs = v["messages"].as_array().expect("messages array");
    let last = msgs.last().expect("at least one message");
    if let Some(arr) = last["content"].as_array() {
        arr.last()
            .and_then(|block| block.get("cache_control"))
            .cloned()
            .unwrap_or(serde_json::Value::Null)
    } else {
        last.get("cache_control")
            .cloned()
            .unwrap_or(serde_json::Value::Null)
    }
}

struct AnthropicRig {
    agents: ActorRef<crate::supervisor::Agents>,
    rx: tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    bodies: Arc<parking_lot::Mutex<Vec<String>>>,
    store: crate::store::Store,
    clock: Arc<crate::clock::MockParkClock>,
    dir: PathBuf,
    _scratch: crate::TestDir,
}

async fn anthropic_rig(tag: &str, responses: Vec<String>, policy: TailCacheTtl) -> AnthropicRig {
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
    rt.subscribe::<crate::supervisor::Agents, AgentEvent>(&agents)
        .await;
    if policy != TailCacheTtl::Auto {
        let mut cfg = agents.ask(crate::GetEndlessSettings).await.unwrap();
        cfg.tail_cache_ttl = policy;
        agents
            .ask(crate::SetEndlessSettings { config: cfg })
            .await
            .unwrap();
    }
    AnthropicRig {
        agents,
        rx,
        bodies,
        store,
        clock,
        dir,
        _scratch: scratch,
    }
}

impl AnthropicRig {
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
        let mut seen = Vec::new();
        let res = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let ev = self.rx.recv().await.expect("event stream open");
                let done = matches!(ev, AgentEvent::TurnFinished { session, .. } if session == sid);
                seen.push(ev);
                if done {
                    return;
                }
            }
        })
        .await;
        assert!(
            res.is_ok(),
            "turn timed out for {sid}; bodies={:?}, events={seen:?}",
            self.bodies.lock().len()
        );
    }

    fn tail_marks(&self) -> Vec<serde_json::Value> {
        self.bodies
            .lock()
            .iter()
            .map(|b| tail_cache_control(b))
            .collect()
    }
}

fn mark_5m() -> serde_json::Value {
    serde_json::json!({"type": "ephemeral"})
}

fn mark_1h() -> serde_json::Value {
    serde_json::json!({"type": "ephemeral", "ttl": "1h"})
}

/// 01a25c7c-51e0: a root session, a desk session, and a desk stream all start on
/// the 5-minute tail under `auto`. They stay on 5m while warm (even on a warm miss)
/// and after >300s if the tail read still hit; they promote to 1h ONLY after a turn
/// whose tail read missed after the 5-minute lifetime, and then keep 1h.
#[test]
fn tail_cache_auto_root_desk_and_stream_promote_only_on_cold_miss_after_5m() {
    crate::with_test_registry(async {
        let reg_dir = crate::test_dir("tail-cache-reg-auto");
        let (_registry, _holds) =
            super::durability_tests::registry(reg_dir.path(), &reg_dir.path().join("hits"), false)
                .await;
        for kind_label in ["root", "desk", "stream"] {
            let responses = vec![
                // Turn 1 (t=0): initial write, prompt=12_000.
                anthropic_usage(2_000, 10_000, 0),
                // Turn 2 (t=+120s, warm): cache hit, prompt=14_000.
                anthropic_usage(2_000, 0, 12_000),
                // Turn 3 (t=+120s, warm): cache miss (read=1_000 < 80% of 14_000) — must NOT switch while warm.
                anthropic_usage(2_000, 13_000, 1_000),
                // Turn 4 (t=+360s, >5m): tail read still hit (read=15_000 of 16_000) — must NOT switch without miss.
                anthropic_usage(2_000, 0, 15_000),
                // Turn 5 (t=+360s, >5m): tail read MISSED (read=2_000 of 17_000) — promotes to 1h!
                anthropic_usage(2_000, 15_000, 2_000),
                // Turn 6 (t=+60s): sends 1h!
                anthropic_usage(1_000, 0, 18_000),
                // Turn 7 (t=+60s): keeps 1h!
                anthropic_usage(1_000, 0, 19_000),
            ];
            let mut r = anthropic_rig(
                &format!("tail-cache-{kind_label}"),
                responses,
                TailCacheTtl::Auto,
            )
            .await;

            let sid = match kind_label {
                "root" => {
                    let s = SessionId::new();
                    r.store
                        .create_session(s, "fake/m", None, None, None)
                        .await
                        .unwrap();
                    r.store.set_title(s, "root").await.unwrap();
                    r.store.set_user_titled(s).await.unwrap();
                    r.store.set_unattended(s).await.unwrap();
                    s
                }
                "desk" => {
                    let s = SessionId::new();
                    r.store
                        .create_session(s, "fake/m", None, None, None)
                        .await
                        .unwrap();
                    r.store.set_desk(s, Some("ops")).await.unwrap();
                    r.store.set_title(s, "ops").await.unwrap();
                    r.store.set_user_titled(s).await.unwrap();
                    r.store.set_unattended(s).await.unwrap();
                    s
                }
                "stream" => {
                    let desk = SessionId::new();
                    r.store
                        .create_session(desk, "fake/m", None, None, None)
                        .await
                        .unwrap();
                    r.store.set_desk(desk, Some("ops")).await.unwrap();
                    r.store
                        .set_session_memory(desk, crate::MemoryMode::Log)
                        .await
                        .unwrap();
                    let s = r
                        .agents
                        .ask(crate::ForkStream {
                            desk,
                            label: "s1".into(),
                        })
                        .await
                        .unwrap();
                    r.store.set_title(s, "s1").await.unwrap();
                    r.store.set_user_titled(s).await.unwrap();
                    r.store.set_unattended(s).await.unwrap();
                    s
                }
                _ => unreachable!(),
            };

            r.run_turn(sid, "turn 1").await;
            r.clock.advance(Duration::from_secs(120));
            r.run_turn(sid, "turn 2 warm hit").await;
            r.clock.advance(Duration::from_secs(120));
            r.run_turn(sid, "turn 3 warm miss").await;
            r.clock.advance(Duration::from_secs(360));
            r.run_turn(sid, "turn 4 past 5m but hit").await;
            r.clock.advance(Duration::from_secs(360));
            r.run_turn(sid, "turn 5 cold miss after 5m").await;
            r.clock.advance(Duration::from_secs(60));
            r.run_turn(sid, "turn 6 promoted 1h").await;
            r.clock.advance(Duration::from_secs(60));
            r.run_turn(sid, "turn 7 keeps 1h").await;

            assert_eq!(
                r.tail_marks(),
                vec![
                    mark_5m(),
                    mark_5m(),
                    mark_5m(),
                    mark_5m(),
                    mark_5m(),
                    mark_1h(),
                    mark_1h(),
                ],
                "{kind_label}: must start 5m, switch to 1h only after a cold miss >300s, and keep 1h"
            );
            assert!(
                r.store.tail_cache(sid).await.unwrap().promoted,
                "{kind_label}: promoted tier must be persisted in store"
            );
        }
    });
}

/// 01a25c7c-51e0: subagents (`depth > 0`, `SessionKind::Chat`) stay on the
/// 5-minute tail under both `auto` (even after a cold miss >300s) and `1h`.
#[test]
fn tail_cache_subagent_stays_on_5m_under_auto_and_1h() {
    crate::with_test_registry(async {
        let reg_dir = crate::test_dir("tail-cache-reg-sub");
        let (_registry, _holds) =
            super::durability_tests::registry(reg_dir.path(), &reg_dir.path().join("hits"), false)
                .await;
        for (tag, policy) in [
            ("tail-sub-auto", TailCacheTtl::Auto),
            ("tail-sub-1h", TailCacheTtl::OneHour),
        ] {
            let responses = vec![
                anthropic_usage(2_000, 10_000, 0),
                anthropic_usage(2_000, 12_000, 1_000),
                anthropic_usage(1_000, 0, 14_000),
            ];
            let mut r = anthropic_rig(tag, responses, policy).await;
            let root = SessionId::new();
            r.store
                .create_session(root, "fake/m", None, None, None)
                .await
                .unwrap();
            let sub = SessionId::new();
            r.store
                .create_session(sub, "fake/m", Some(root), Some("worker"), None)
                .await
                .unwrap();
            r.store.set_title(sub, "worker").await.unwrap();
            r.store.set_user_titled(sub).await.unwrap();

            r.run_turn(sub, "step 1").await;
            r.clock.advance(Duration::from_secs(400));
            r.run_turn(sub, "step 2 cold miss").await;
            r.clock.advance(Duration::from_secs(60));
            r.run_turn(sub, "step 3 still 5m").await;

            assert_eq!(
                r.tail_marks(),
                vec![mark_5m(), mark_5m(), mark_5m()],
                "{tag}: subagent must always stay on 5m"
            );
            assert!(
                !r.store.tail_cache(sub).await.unwrap().promoted,
                "{tag}: subagent must never mark promoted"
            );
        }
    });
}

/// 01a25c7c-51e0: promoted 1-hour tier survives an engine restart (fresh
/// `Agents` + `Session` loaded from the same on-disk SQLite store).
#[test]
fn tail_cache_1h_tier_survives_engine_restart() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("tail-cache-restart");
        let dir = scratch.path().to_path_buf();
        let (_registry, _holds) =
            super::durability_tests::registry(&dir, &dir.join("hits"), false).await;

        let sid = SessionId::new();
        // Engine 1: promote session to 1h.
        {
            let t0 = 1_800_000_000_000u64;
            let clock = crate::clock::MockParkClock::new(t0);
            let (base_url, _hits, bodies) = super::tests::fake_openai(vec![
                anthropic_usage(2_000, 10_000, 0),
                anthropic_usage(2_000, 12_000, 1_000),
            ])
            .await;
            let mut agents_val =
                crate::supervisor::tests::agents_with_keys(dir.clone(), "fake").await;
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
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let sink = kameo::actor::Spawn::spawn(Sink(tx));
            rt.subscribe::<Sink, AgentEvent>(&sink).await;
            let agents = kameo::actor::Spawn::spawn(agents_val);
            rt.subscribe::<crate::supervisor::Agents, AgentEvent>(&agents)
                .await;

            store
                .create_session(sid, "fake/m", None, None, None)
                .await
                .unwrap();
            store.set_title(sid, "restart").await.unwrap();
            store.set_user_titled(sid).await.unwrap();
            store.set_unattended(sid).await.unwrap();

            for (delay, msg) in [(0u64, "t1"), (360, "t2 cold miss")] {
                if delay > 0 {
                    clock.advance(Duration::from_secs(delay));
                }
                agents
                    .tell(crate::SendInput {
                        session: Some(sid),
                        text: msg.into(),
                        files: Vec::new(),
                        delivery: crate::Delivery::NextTurn,
                        id: None,
                        channel: None,
                        origin: None,
                    })
                    .await
                    .unwrap();
                tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        let ev = rx.recv().await.unwrap();
                        if matches!(ev, AgentEvent::TurnFinished { session, .. } if session == sid)
                        {
                            return;
                        }
                    }
                })
                .await
                .unwrap();
            }
            assert_eq!(bodies.lock().len(), 2);
            assert!(store.tail_cache(sid).await.unwrap().promoted);
        }

        // Engine 2 (fresh Agents + Session on the same data dir): first turn sends 1h immediately.
        {
            let (base_url, _hits, bodies) =
                super::tests::fake_openai(vec![anthropic_usage(1_000, 0, 14_000)]).await;
            let agents_val = crate::supervisor::tests::agents_with_keys(dir.clone(), "fake").await;
            agents_val.auth_for_test().gateways.write().unwrap().insert(
                "fake".into(),
                crate::providers::Gateway {
                    base_url,
                    key: "k".into(),
                    runtime: None,
                    protocol: Some(crate::providers::GatewayProtocol::Anthropic),
                },
            );
            let rt = agents_val.rt.clone();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let sink = kameo::actor::Spawn::spawn(Sink(tx));
            rt.subscribe::<Sink, AgentEvent>(&sink).await;
            let agents = kameo::actor::Spawn::spawn(agents_val);
            rt.subscribe::<crate::supervisor::Agents, AgentEvent>(&agents)
                .await;

            agents
                .tell(crate::SendInput {
                    session: Some(sid),
                    text: "t3 after restart".into(),
                    files: Vec::new(),
                    delivery: crate::Delivery::NextTurn,
                    id: None,
                    channel: None,
                    origin: None,
                })
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let ev = rx.recv().await.unwrap();
                    if matches!(ev, AgentEvent::TurnFinished { session, .. } if session == sid) {
                        return;
                    }
                }
            })
            .await
            .unwrap();
            let marks: Vec<_> = bodies
                .lock()
                .iter()
                .map(|b| tail_cache_control(b))
                .collect();
            assert_eq!(
                marks,
                vec![mark_1h()],
                "first turn after engine restart must keep the persisted 1h tail tier"
            );
        }
    });
}

/// 01a25c7c-51e0: `5m` never switches even after a cold miss >300s; `1h` starts
/// on 1h from the very first turn; `SetEndlessSettings` persists `tail_cache_ttl`.
#[test]
fn tail_cache_policy_5m_never_switches_and_1h_starts_on_1h() {
    crate::with_test_registry(async {
        let reg_dir = crate::test_dir("tail-cache-reg-policy");
        let (_registry, _holds) =
            super::durability_tests::registry(reg_dir.path(), &reg_dir.path().join("hits"), false)
                .await;
        // Policy = 5m: cold miss after 360s still stays 5m.
        let mut r5 = anthropic_rig(
            "tail-policy-5m",
            vec![
                anthropic_usage(2_000, 10_000, 0),
                anthropic_usage(2_000, 12_000, 1_000),
                anthropic_usage(1_000, 0, 14_000),
            ],
            TailCacheTtl::FiveMin,
        )
        .await;
        assert_eq!(
            r5.agents
                .ask(crate::GetEndlessSettings)
                .await
                .unwrap()
                .tail_cache_ttl,
            TailCacheTtl::FiveMin
        );
        let s5 = SessionId::new();
        r5.store
            .create_session(s5, "fake/m", None, None, None)
            .await
            .unwrap();
        r5.store.set_title(s5, "s5").await.unwrap();
        r5.store.set_user_titled(s5).await.unwrap();
        r5.store.set_unattended(s5).await.unwrap();
        r5.run_turn(s5, "t1").await;
        r5.clock.advance(Duration::from_secs(360));
        r5.run_turn(s5, "t2 cold miss").await;
        r5.clock.advance(Duration::from_secs(60));
        r5.run_turn(s5, "t3 still 5m").await;
        assert_eq!(r5.tail_marks(), vec![mark_5m(), mark_5m(), mark_5m()]);
        let yaml = std::fs::read_to_string(r5.dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("tail_cache_ttl: 5m"), "{yaml}");

        // Policy = 1h: starts on 1h on turn 1.
        let mut r1 = anthropic_rig(
            "tail-policy-1h",
            vec![anthropic_usage(2_000, 10_000, 0)],
            TailCacheTtl::OneHour,
        )
        .await;
        assert_eq!(
            r1.agents
                .ask(crate::GetEndlessSettings)
                .await
                .unwrap()
                .tail_cache_ttl,
            TailCacheTtl::OneHour
        );
        let s1 = SessionId::new();
        r1.store
            .create_session(s1, "fake/m", None, None, None)
            .await
            .unwrap();
        r1.store.set_title(s1, "s1").await.unwrap();
        r1.store.set_user_titled(s1).await.unwrap();
        r1.store.set_unattended(s1).await.unwrap();
        r1.run_turn(s1, "t1 starts 1h").await;
        assert_eq!(r1.tail_marks(), vec![mark_1h()]);
        let yaml = std::fs::read_to_string(r1.dir.join("config.yaml")).unwrap();
        assert!(yaml.contains("tail_cache_ttl: 1h"), "{yaml}");
    });
}

/// 01a25c7c-51e0: the 300-second expiry boundary is measured from the previous
/// request START (not end), strictly `> 300 s`, and requires a real tail read miss.
#[test]
fn tail_cache_auto_measures_elapsed_from_previous_request_start() {
    let t0 = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let state = TailCacheState {
        promoted: false,
        last_started_at: Some(t0),
        last_prompt_tokens: Some(20_000),
        ..Default::default()
    };
    // Exactly 300 s since previous request START: still within 5m lifetime.
    assert!(!should_promote_tail_cache(
        TailCacheTtl::Auto,
        true,
        state,
        t0 + chrono::Duration::seconds(300),
        22_000,
        2_000,
    ));
    // 301 s since previous request START with tail read miss (2_000 << 20_000): promotes.
    assert!(should_promote_tail_cache(
        TailCacheTtl::Auto,
        true,
        state,
        t0 + chrono::Duration::seconds(301),
        22_000,
        2_000,
    ));
    // 360 s since previous request START, but tail read HIT (19_000 / 20_000 = 95%): stays 5m.
    assert!(!should_promote_tail_cache(
        TailCacheTtl::Auto,
        true,
        state,
        t0 + chrono::Duration::seconds(360),
        22_000,
        19_000,
    ));
    // Warm miss (120 s): never promotes while warm.
    assert!(!should_promote_tail_cache(
        TailCacheTtl::Auto,
        true,
        state,
        t0 + chrono::Duration::seconds(120),
        22_000,
        0,
    ));
    // Eligibility check: desk/root (depth 0 Chat), desk stream (depth 1 Stream), ask root -> true;
    // subagents (depth >= 1 Chat) and Advisor/Observed/System -> false.
    assert!(tail_cache_1h_eligible(0, SessionKind::Chat));
    assert!(tail_cache_1h_eligible(1, SessionKind::Stream));
    assert!(tail_cache_1h_eligible(0, SessionKind::Ask));
    assert!(!tail_cache_1h_eligible(1, SessionKind::Chat));
    assert!(!tail_cache_1h_eligible(2, SessionKind::Chat));
    assert!(!tail_cache_1h_eligible(1, SessionKind::Advisor));
    assert!(!tail_cache_1h_eligible(1, SessionKind::Observed));
    assert!(!tail_cache_1h_eligible(0, SessionKind::System));
}

/// 01a25c7c-51e0: on the 1-hour Anthropic tier, a 20-minute idle gap does NOT
/// count as cold and does NOT trigger the endless tail's cold trim to the low mark;
/// on the 5-minute tier, the same 20-minute gap DOES count as cold and trims to low.
#[test]
fn tail_cache_1h_20_min_idle_is_not_cold_and_skips_endless_cold_trim() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("tail-cache-20m-cold");
        let dir = scratch.path().to_path_buf();
        let (_registry, _holds) =
            super::durability_tests::registry(&dir, &dir.join("hits"), false).await;

        let t0_ms = 1_800_000_000_000u64;
        let t0_utc = chrono::DateTime::from_timestamp_millis(t0_ms as i64).unwrap();
        let t_20m_utc = t0_utc + chrono::Duration::minutes(20);

        // 1. Direct cold detector + endless tail::trim check.
        let req_1h = Some(LastRequest {
            at: Instant::now(),
            at_utc: Some(t0_utc),
            transport: Transport::Anthropic,
            local: false,
            tier: TailCacheTier::OneHour,
        });
        let req_5m = Some(LastRequest {
            at: Instant::now(),
            at_utc: Some(t0_utc),
            transport: Transport::Anthropic,
            local: false,
            tier: TailCacheTier::FiveMin,
        });
        let cold_1h = cache_cold_at(
            0,
            req_1h,
            None,
            (Transport::Anthropic, false, TailCacheTier::OneHour),
            t_20m_utc,
        );
        let cold_5m = cache_cold_at(
            0,
            req_5m,
            None,
            (Transport::Anthropic, false, TailCacheTier::FiveMin),
            t_20m_utc,
        );
        assert!(
            !cold_1h,
            "20-minute idle gap on 1h Anthropic tier must not count as cold"
        );
        assert!(
            cold_5m,
            "20-minute idle gap on 5m Anthropic tier must count as cold"
        );

        let pad = "payload ".repeat(2_000); // ~16 KB per message
        let history = vec![
            (1, ChatMessage::user(format!("Turn 1 {pad}"))),
            (2, ChatMessage::assistant("ok 1")),
            (3, ChatMessage::user(format!("Turn 2 {pad}"))),
            (4, ChatMessage::assistant("ok 2")),
            (5, ChatMessage::user(format!("Turn 3 {pad}"))),
            (6, ChatMessage::assistant("ok 3")),
        ];
        // Tail is ~48 KB: strictly between low (24 KB) and high (64 KB).
        let total = tail::bytes(&history);
        assert!(total > 24_000 && total < 64_000, "tail bytes = {total}");
        assert!(
            tail::trim(&history, 24_000, 64_000, cold_1h).is_none(),
            "1h tier after 20m idle must not cold-trim tail between low and high"
        );
        assert!(
            tail::trim(&history, 24_000, 64_000, cold_5m).is_some(),
            "5m tier after 20m idle must cold-trim tail down to low"
        );

        // 2. Full Turn::endless_tail integration with MockParkClock advancing 20 minutes.
        let run_endless_after_20m = |tier: TailCacheTier| {
            let dir = dir.clone();
            let history = history.clone();
            async move {
                let clock = crate::clock::MockParkClock::new(t0_ms);
                let store = Store::open(&dir.join(format!("s-{}.sqlite", tier.as_str())), None)
                    .await
                    .unwrap();
                let rt = Runtime::new(Default::default(), dir.clone());
                let sid = SessionId::new();
                store
                    .create_session(sid, "anthropic/claude-sonnet-5-5", None, None, None)
                    .await
                    .unwrap();
                store
                    .set_session_memory(sid, crate::MemoryMode::Endless)
                    .await
                    .unwrap();
                for (_, m) in &history {
                    store.append(sid, m).await.unwrap();
                }
                let cfg = AgentConfig {
                    endless: EndlessConfig {
                        tail_mode: TailMode::Fixed,
                        tail_low_bytes: 24_000,
                        tail_high_bytes: 64_000,
                        cold_after_secs: 0,
                        ledger: false,
                        ..EndlessConfig::default()
                    },
                    ..AgentConfig::default()
                };
                let auth = Auth::stub(&dir);
                let client = Client::new().unwrap();
                let catalog = Arc::new(models::Catalog::load(&dir));
                let endless = Endless::new(
                    store.clone(),
                    rt.clone(),
                    client.clone(),
                    auth.clone(),
                    catalog.clone(),
                    cfg.endless.clone(),
                    None,
                );
                let resolved = catalog
                    .resolve("anthropic/claude-sonnet-5-5", &|_| false)
                    .unwrap();
                endless
                    .attach(
                        sid,
                        crate::endless::Attached {
                            model: resolved.clone(),
                            effort: None,
                            agent: "theuth".into(),
                            store: None,
                        },
                    )
                    .await
                    .unwrap();
                let mut state = SessionState::resume(0, None, history);
                let g1 = endless
                    .start_generation(sid, Some(1), 64_000, false)
                    .await
                    .unwrap();
                state.tail_gen = Some(g1.n);
                state.last_request = Some(LastRequest {
                    at: Instant::now(),
                    at_utc: Some(clock.now_utc()),
                    transport: Transport::Anthropic,
                    local: false,
                    tier,
                });
                let session = Session::new(
                    sid,
                    0,
                    (resolved, None),
                    None,
                    state,
                    Arc::new(cfg),
                    Arc::default(),
                    Arc::default(),
                    Arc::default(),
                    Arc::default(),
                    Arc::default(),
                    store,
                    client,
                    auth,
                    rt,
                    catalog,
                    None,
                    Arc::new(Semaphore::new(1)),
                    SessionResources::durable_arc(&dir),
                )
                .with_endless(endless.clone())
                .with_clock(clock.clone());
                let state = session.state.unwrap();
                let mut turn = Turn::new(session.shared, None, CancellationToken::new(), state);
                // Advance the clock by 20 minutes (1,200 s).
                clock.advance(Duration::from_secs(20 * 60));
                let view = turn.endless_tail(&endless, 256_000, false).await.unwrap();
                (view.generation, turn.state.history.len())
            }
        };

        let (gen_1h, len_1h) = run_endless_after_20m(TailCacheTier::OneHour).await;
        assert_eq!(
            (gen_1h, len_1h),
            (1, history.len()),
            "on 1h tier, a 20-minute idle gap must NOT cold-trim the endless tail"
        );

        let (gen_5m, len_5m) = run_endless_after_20m(TailCacheTier::FiveMin).await;
        assert_eq!(
            gen_5m, 2,
            "on 5m tier, a 20-minute idle gap must trigger a cold trim to a new generation"
        );
        assert!(
            len_5m < history.len(),
            "on 5m tier, cold trim must cut oldest turns down toward the low mark (kept {len_5m} of {})",
            history.len()
        );
    });
}
