//! 01a25c67: the per-agent `fallback:` list against a fake provider, through a
//! real turn. A desk whose model answers a usage-limit 429 continues on the
//! list's next entry; every other failure, an explicit model and an empty or
//! spent list leave the item-1 park (or the error) exactly as it was.

use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::clock::ParkClock;
use super::vision_fallback_tests::Sink;
use super::*;

const USAGE_429: &str = "429 OpenCode Go usage limit reached (5-hour, resets in 3h 12m)";

fn http(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn usage_limit() -> String {
    http("429 Too Many Requests", "text/plain", USAGE_429)
}

fn ok() -> String {
    http(
        "200 OK",
        "text/event-stream",
        concat!(
            "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
            "data: [DONE]\n\n"
        ),
    )
}

fn anthropic_ok() -> String {
    http(
        "200 OK",
        "text/event-stream",
        concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5-5\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        ),
    )
}

struct Rig {
    sid: SessionId,
    agents: ActorRef<crate::supervisor::Agents>,
    rx: tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    hits: Arc<std::sync::atomic::AtomicUsize>,
    bodies: Arc<parking_lot::Mutex<Vec<String>>>,
    store: crate::store::Store,
    _scratch: crate::TestDir,
    _registry: ActorRef<ToolRegistry>,
}

/// A desk session on `fake/m` whose provider answers `responses` in order and
/// whose agent file lists `fallback` (model ids, all on the same fake gateway).
/// `explicit`: a person picks `fake/m` with `/model` first.
async fn rig(tag: &str, responses: Vec<String>, fallback: &[&str], explicit: bool) -> Rig {
    let scratch = crate::test_dir(tag);
    let dir = scratch.path().to_path_buf();
    let (registry, _holds) =
        super::durability_tests::registry(&dir, &dir.join("hits"), false).await;
    let (base_url, hits, bodies) = super::tests::fake_openai(responses).await;
    let agents_val = crate::supervisor::tests::agents_with_keys(dir, "fake").await;
    agents_val.auth_for_test().gateways.write().unwrap().insert(
        "fake".into(),
        crate::providers::Gateway {
            base_url,
            key: "k".into(),
            runtime: None,
            protocol: None,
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
    let sid = SessionId::new();
    store
        .create_session(sid, "fake/m", None, None, None)
        .await
        .unwrap();
    agents
        .ask(crate::SetDeskModel {
            session: sid,
            model: Some("fake/m".into()),
            effort: None,
        })
        .await
        .unwrap();
    agents
        .ask(crate::SetDeskFallback {
            session: sid,
            fallback: fallback
                .iter()
                .map(|m| crate::FallbackModel {
                    harness: None,
                    model: (*m).to_owned(),
                })
                .collect(),
        })
        .await
        .unwrap();
    if explicit {
        agents
            .ask(crate::SetModel {
                session: Some(sid),
                model: "fake/m".into(),
                manual: true,
            })
            .await
            .unwrap();
    }
    Rig {
        sid,
        agents,
        rx,
        hits,
        bodies,
        store,
        _scratch: scratch,
        _registry: registry,
    }
}

impl Rig {
    async fn say(&self, text: &str) {
        self.agents
            .tell(crate::SendInput {
                session: Some(self.sid),
                text: text.into(),
                files: Vec::new(),
                delivery: crate::Delivery::NextTurn,
                id: None,
                channel: None,
                origin: None,
            })
            .await
            .unwrap();
    }

    /// Every event of the session up to its turn's end: `TurnFinished` or `TurnSuspended`.
    async fn until_turn_ends(&mut self) -> Vec<AgentEvent> {
        let sid = self.sid;
        let mut seen = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let ev = self.rx.recv().await.expect("bus closed");
                let end = matches!(
                    &ev,
                    AgentEvent::TurnFinished { session, .. }
                        | AgentEvent::TurnSuspended { session, .. } if *session == sid
                );
                seen.push(ev);
                if end {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("turn did not end; events: {seen:?}"));
        seen
    }

    /// The model each request named, in order.
    fn models_requested(&self) -> Vec<String> {
        self.bodies
            .lock()
            .iter()
            .map(|b| {
                serde_json::from_str::<serde_json::Value>(b).unwrap()["model"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }
}

fn suspended(evs: &[AgentEvent], sid: SessionId) -> bool {
    evs.iter().any(|e| {
        matches!(e, AgentEvent::TurnSuspended { session, reason, .. }
            if *session == sid && reason == USAGE_LIMIT_REASON)
    })
}

fn finished_with(evs: &[AgentEvent], sid: SessionId, stop: &str) -> bool {
    evs.iter().any(|e| {
        matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. }
            if *session == sid && stop_reason == stop)
    })
}

fn notices(evs: &[AgentEvent]) -> Vec<String> {
    evs.iter()
        .filter_map(|e| match e {
            AgentEvent::Error { message, .. } if message.starts_with("model fallback:") => {
                Some(message.clone())
            }
            _ => None,
        })
        .collect()
}

/// A usage-limit 429 on the desk's model continues the same turn on the list's
/// next entry: no park, the retry names the new model, and the old and new
/// model are named in a transcript notice, a `ModelChanged` event and the row.
#[test]
fn usage_limit_advances_the_desk_to_the_next_pair() {
    crate::with_test_registry(async {
        let mut r = rig(
            "fallback-advance",
            vec![usage_limit(), ok()],
            &["fake/n", "fake/o"],
            false,
        )
        .await;
        r.say("hello").await;
        let evs = r.until_turn_ends().await;
        assert!(
            finished_with(&evs, r.sid, "stop"),
            "turn must finish on the fallback: {evs:?}"
        );
        assert!(
            !suspended(&evs, r.sid),
            "must not park while the list has a pair: {evs:?}"
        );
        assert_eq!(r.hits.load(Ordering::SeqCst), 2);
        assert_eq!(r.models_requested(), ["m", "n"]);
        assert_eq!(
            notices(&evs),
            ["model fallback: fake/m hit a usage limit; continuing on fake/n (fallback 1 of 2)"]
        );
        assert!(
            evs.iter()
                .any(|e| matches!(e, AgentEvent::ModelChanged { session, model }
            if *session == r.sid && model == "fake/n"))
        );
        let row = r.store.session(r.sid).await.unwrap().unwrap();
        assert_eq!(row.model, "fake/n");
    });
}

/// A model a person picked with `/model` is never replaced: the usage limit
/// parks the turn as before and the provider is called once.
#[test]
fn an_explicit_model_pick_is_never_replaced() {
    crate::with_test_registry(async {
        let mut r = rig(
            "fallback-explicit",
            vec![usage_limit(), ok()],
            &["fake/n"],
            true,
        )
        .await;
        r.say("hello").await;
        let evs = r.until_turn_ends().await;
        assert!(suspended(&evs, r.sid), "explicit model parks: {evs:?}");
        assert!(notices(&evs).is_empty());
        assert_eq!(r.hits.load(Ordering::SeqCst), 1);
        assert_eq!(r.models_requested(), ["m"]);
        assert_eq!(
            r.store.session(r.sid).await.unwrap().unwrap().model,
            "fake/m"
        );
    });
}

/// An empty list changes nothing: the usage limit parks, no notice.
#[test]
fn an_empty_list_changes_nothing() {
    crate::with_test_registry(async {
        let mut r = rig("fallback-empty", vec![usage_limit(), ok()], &[], false).await;
        r.say("hello").await;
        let evs = r.until_turn_ends().await;
        assert!(suspended(&evs, r.sid), "{evs:?}");
        assert!(notices(&evs).is_empty());
        assert_eq!(r.models_requested(), ["m"]);
    });
}

/// A spent list parks: both entries are tried in order, then item 1's park.
#[test]
fn an_exhausted_list_parks() {
    crate::with_test_registry(async {
        let mut r = rig(
            "fallback-exhausted",
            vec![usage_limit(), usage_limit(), usage_limit(), ok()],
            &["fake/n", "fake/o"],
            false,
        )
        .await;
        r.say("hello").await;
        let evs = r.until_turn_ends().await;
        assert!(suspended(&evs, r.sid), "spent list parks: {evs:?}");
        assert_eq!(r.models_requested(), ["m", "n", "o"]);
        assert_eq!(notices(&evs).len(), 2, "{evs:?}");
        assert_eq!(r.hits.load(Ordering::SeqCst), 3);
    });
}

/// Only a usage limit advances the list: a deterministic client error ends the
/// turn on the same model.
#[test]
fn a_non_usage_limit_error_never_advances() {
    crate::with_test_registry(async {
        let bad = http(
            "400 Bad Request",
            "text/plain",
            "400 invalid request: bad field",
        );
        let mut r = rig("fallback-other-error", vec![bad, ok()], &["fake/n"], false).await;
        r.say("hello").await;
        let evs = r.until_turn_ends().await;
        assert!(finished_with(&evs, r.sid, "error"), "{evs:?}");
        assert!(notices(&evs).is_empty());
        assert_eq!(r.models_requested(), ["m"]);
        assert_eq!(
            r.store.session(r.sid).await.unwrap().unwrap().model,
            "fake/m"
        );
    });
}

/// A native child of the desk that names no `model` carries the desk's list.
#[test]
fn a_spawned_child_inherits_the_list() {
    crate::with_test_registry(async { child_case("fallback-child", false).await });
}

/// A spawn that passes `model:` is never replaced.
#[test]
fn a_spawn_with_a_model_is_never_replaced() {
    crate::with_test_registry(async { child_case("fallback-child-named", true).await });
}

async fn child_case(tag: &str, named: bool) {
    let mut r = rig(tag, vec![usage_limit(), ok()], &["fake/n"], false).await;
    let (_, child, _) = r
        .agents
        .ask(crate::supervisor::SpawnChild {
            parent: r.sid,
            name: Some("worker".into()),
            // An explicit role: no background role-refine side call
            // (`ExplainSideCall`) takes one of the scripted replies.
            role: Some("worker".into()),
            task: "go".into(),
            agent: None,
            cwd: None,
            model: named.then(|| "fake/m".to_owned()),
            effort: None,
            cap: None,
            skills: Vec::new(),
            call_id: String::new(),
            progress: false,
        })
        .await
        .unwrap();
    r.sid = child;
    let evs = r.until_turn_ends().await;
    if named {
        assert!(
            suspended(&evs, child),
            "a spawn `model:` is never replaced: {evs:?}"
        );
        assert_eq!(r.models_requested(), ["m"]);
    } else {
        assert!(finished_with(&evs, child, "stop"), "{evs:?}");
        assert_eq!(r.models_requested(), ["m", "n"]);
        assert_eq!(notices(&evs).len(), 1);
    }
}

/// Write a fake Python ACP harness script into `data_dir` and register it in
/// `acp/agents.yaml`. `fail_models` is a list of model names for which
/// `session/prompt` returns `fail_message` as a JSON-RPC error; any other model
/// succeeds with `reply_text`. Returns the JSONL log path of received frames.
#[cfg(not(target_os = "ios"))]
fn install_acp_error_harness(
    data_dir: &std::path::Path,
    harnesses: &[(&str, &str, &[&str], &str)],
    fail_message: &str,
) -> Vec<(String, std::path::PathBuf)> {
    let script = data_dir.join("fake_acp_fallback.py");
    std::fs::write(
        &script,
        r#"import json, sys

log_path = sys.argv[1]
default_model = sys.argv[2]
fail_models = set(m for m in sys.argv[3].split(",") if m)
reply_text = sys.argv[4]
harness_name = sys.argv[5]
fail_message = sys.argv[6]

cur_model = default_model
all_models = list(dict.fromkeys([default_model, "claude-sonnet-5-5", "gemini-3-pro", "gpt-5"]))

def make_options():
    return [
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": cur_model,
            "options": [{"value": m, "name": m} for m in all_models],
        }
    ]

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    with open(log_path, "a", encoding="utf-8") as lf:
        lf.write(json.dumps({"model": cur_model, "msg": msg}) + "\n")
        lf.flush()
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": True},
            },
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": f"s-{harness_name}", "configOptions": make_options()},
        })
    elif method == "session/load":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"configOptions": make_options()},
        })
    elif method == "session/set_config_option":
        if msg["params"]["configId"] == "model":
            cur_model = msg["params"]["value"]
        send({"jsonrpc": "2.0", "id": mid, "result": {"configOptions": make_options()}})
    elif method == "session/prompt":
        if cur_model in fail_models or "*" in fail_models:
            send({
                "jsonrpc": "2.0",
                "id": mid,
                "error": {
                    "code": -32000,
                    "message": fail_message,
                },
            })
        else:
            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": f"s-{harness_name}",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": reply_text},
                    },
                },
            })
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
    )
    .unwrap();
    let acp_dir = data_dir.join("acp");
    std::fs::create_dir_all(&acp_dir).unwrap();
    let mut yaml = String::new();
    let mut logs = Vec::new();
    for (name, default_model, fail_models, reply_text) in harnesses {
        let log = data_dir.join(format!("acp_{name}.jsonl"));
        let fails = fail_models.join(",");
        yaml.push_str(&format!(
            "{name}:\n  command: python3\n  args:\n    - \"-u\"\n    - {:?}\n    - {:?}\n    - {:?}\n    - {:?}\n    - {:?}\n    - {:?}\n    - {:?}\n  mcp: false\n  plugin: false\n",
            script.display().to_string(),
            log.display().to_string(),
            default_model,
            fails,
            reply_text,
            name,
            fail_message,
        ));
        logs.push(((*name).to_owned(), log));
    }
    std::fs::write(acp_dir.join("agents.yaml"), yaml).unwrap();
    logs
}

#[cfg(not(target_os = "ios"))]
async fn acp_desk_rig_with_error(
    tag: &str,
    harnesses: &[(&str, &str, &[&str], &str)],
    fail_message: &str,
    native_responses: Vec<String>,
    initial: (&str, &str),
    fallback: Vec<crate::FallbackModel>,
    explicit: bool,
) -> (Rig, Vec<(String, std::path::PathBuf)>) {
    let (initial_harness, initial_model) = initial;
    let scratch = crate::test_dir(tag);
    let dir = scratch.path().to_path_buf();
    let logs = install_acp_error_harness(&dir, harnesses, fail_message);
    let (registry, _holds) =
        super::durability_tests::registry(&dir, &dir.join("hits"), false).await;
    let (base_url, hits, bodies) = super::tests::fake_openai(native_responses).await;
    let agents_val = crate::supervisor::tests::agents_with_keys(dir.clone(), "anthropic").await;
    agents_val.auth_for_test().gateways.write().unwrap().insert(
        "anthropic".into(),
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
    let open = agents
        .ask(crate::CreateSession {
            options: crate::CreateSessionOptions {
                harness: Some(initial_harness.to_owned()),
                model: Some(initial_model.to_owned()),
                cwd: Some(dir.display().to_string()),
                ..Default::default()
            },
            peer: None,
        })
        .await
        .unwrap();
    let sid = open.session;
    agents
        .ask(crate::SetDeskFallback {
            session: sid,
            fallback,
        })
        .await
        .unwrap();
    if explicit {
        // Wait briefly for the harness to connect or record the explicit pick.
        agents
            .ask(crate::supervisor::SetHarnessOption {
                session: sid,
                config_id: "model".into(),
                value: initial_model.to_owned(),
            })
            .await
            .unwrap();
    }
    (
        Rig {
            sid,
            agents,
            rx,
            hits,
            bodies,
            store,
            _scratch: scratch,
            _registry: registry,
        },
        logs,
    )
}

#[cfg(not(target_os = "ios"))]
async fn acp_desk_rig(
    tag: &str,
    harnesses: &[(&str, &str, &[&str], &str)],
    native_responses: Vec<String>,
    initial_harness: &str,
    initial_model: &str,
    fallback: Vec<crate::FallbackModel>,
    explicit: bool,
) -> (Rig, Vec<(String, std::path::PathBuf)>) {
    acp_desk_rig_with_error(
        tag,
        harnesses,
        USAGE_429,
        native_responses,
        (initial_harness, initial_model),
        fallback,
        explicit,
    )
    .await
}

/// 01a25e20-27c3: an ACP (`agy`) desk hitting a usage limit switches to a
/// native `anthropic` model from its fallback list, preserves the session
/// context, emits the `model fallback:` notice and `ModelChanged`, and finishes
/// the turn without parking.
#[cfg(not(target_os = "ios"))]
#[test]
fn acp_desk_usage_limit_switches_from_agy_to_native_anthropic_model() {
    crate::with_test_registry(async {
        let (mut r, _logs) = acp_desk_rig(
            "acp-fallback-to-native",
            &[("agy", "claude-sonnet-5-5", &["claude-sonnet-5-5"], "nope")],
            vec![anthropic_ok()],
            "agy",
            "claude-sonnet-5-5",
            vec![crate::FallbackModel {
                harness: None,
                model: "anthropic/claude-sonnet-5-5".into(),
            }],
            false,
        )
        .await;
        r.say("hello from agy desk").await;
        let evs = r.until_turn_ends().await;
        assert!(
            finished_with(&evs, r.sid, "end_turn") || finished_with(&evs, r.sid, "stop"),
            "turn must finish on native fallback: {evs:?}"
        );
        assert!(
            !suspended(&evs, r.sid),
            "must not park while the fallback list has a native pair: {evs:?}"
        );
        assert_eq!(r.hits.load(Ordering::SeqCst), 1);
        assert_eq!(r.models_requested(), ["claude-sonnet-5-5"]);
        assert!(
            r.bodies
                .lock()
                .iter()
                .any(|b| b.contains("hello from agy desk")),
            "native model must receive the session context: {:?}",
            *r.bodies.lock()
        );
        let ns = notices(&evs);
        assert_eq!(ns.len(), 1, "expected one model fallback notice: {evs:?}");
        assert!(
            ns[0].starts_with("model fallback:")
                && ns[0].contains("agy")
                && ns[0].contains("anthropic/claude-sonnet-5-5"),
            "unexpected notice: {}",
            ns[0]
        );
        assert!(
            evs.iter().any(|e| matches!(
                e,
                AgentEvent::ModelChanged { session, model }
                    if *session == r.sid && model == "anthropic/claude-sonnet-5-5"
            )),
            "expected ModelChanged for native model: {evs:?}"
        );
        let row = r.store.session(r.sid).await.unwrap().unwrap();
        assert!(row.agent.is_none(), "session must now be native: {row:?}");
        assert_eq!(row.model, "anthropic/claude-sonnet-5-5");
    });
}

/// 01a25e20-27c3: an ACP (`agy`) desk hitting a usage limit advances to a
/// same-harness model and to a different ACP harness (`omp`) with session
/// handoff context and `model fallback:` notices.
#[cfg(not(target_os = "ios"))]
#[test]
fn acp_desk_usage_limit_advances_same_and_cross_harness() {
    crate::with_test_registry(async {
        let (mut r, logs) = acp_desk_rig(
            "acp-fallback-cross-harness",
            &[
                (
                    "agy",
                    "claude-sonnet-5-5",
                    &["claude-sonnet-5-5", "gemini-3-pro"],
                    "nope",
                ),
                ("omp", "gpt-5", &[], "finished on omp"),
            ],
            vec![],
            "agy",
            "claude-sonnet-5-5",
            vec![
                crate::FallbackModel {
                    harness: Some("agy".into()),
                    model: "gemini-3-pro".into(),
                },
                crate::FallbackModel {
                    harness: Some("omp".into()),
                    model: "gpt-5".into(),
                },
            ],
            false,
        )
        .await;
        r.say("keep my context across harnesses").await;
        let evs = r.until_turn_ends().await;
        assert!(
            finished_with(&evs, r.sid, "end_turn"),
            "turn must finish on omp fallback: {evs:?}"
        );
        assert!(
            !suspended(&evs, r.sid),
            "must not park while fallback entries remain: {evs:?}"
        );
        let ns = notices(&evs);
        assert_eq!(ns.len(), 2, "expected two fallback notices: {evs:?}");
        assert!(
            ns[0].contains("gemini-3-pro") && ns[1].contains("omp/gpt-5"),
            "unexpected notices: {ns:?}"
        );
        let omp_log = std::fs::read_to_string(&logs[1].1).unwrap();
        assert!(
            omp_log.contains("keep my context across harnesses"),
            "omp handoff must carry session context: {omp_log}"
        );
        let row = r.store.session(r.sid).await.unwrap().unwrap();
        assert_eq!(row.agent.as_deref(), Some("omp"));
    });
}

/// 01a25e20-27c3: an explicitly picked model on an ACP desk is never replaced
/// on a usage limit — it parks instead.
#[cfg(not(target_os = "ios"))]
#[test]
fn acp_desk_explicit_model_is_never_replaced() {
    crate::with_test_registry(async {
        let (mut r, _logs) = acp_desk_rig(
            "acp-fallback-explicit",
            &[("agy", "claude-sonnet-5-5", &["claude-sonnet-5-5"], "nope")],
            vec![anthropic_ok()],
            "agy",
            "claude-sonnet-5-5",
            vec![crate::FallbackModel {
                harness: None,
                model: "anthropic/claude-sonnet-5-5".into(),
            }],
            true,
        )
        .await;
        r.say("hello").await;
        let evs = r.until_turn_ends().await;
        assert!(
            suspended(&evs, r.sid),
            "explicit ACP model must park instead of advancing: {evs:?}"
        );
        assert!(notices(&evs).is_empty(), "must emit no fallback notice: {evs:?}");
        assert_eq!(r.hits.load(Ordering::SeqCst), 0);
        let row = r.store.session(r.sid).await.unwrap().unwrap();
        assert_eq!(row.agent.as_deref(), Some("agy"));
    });
}

/// 01a25e20-27c3: when every fallback entry on an ACP desk also hits a usage
/// limit, the exhausted list falls through to the usage-limit park.
#[cfg(not(target_os = "ios"))]
#[test]
fn acp_desk_exhausted_fallback_list_parks() {
    crate::with_test_registry(async {
        let (mut r, _logs) = acp_desk_rig(
            "acp-fallback-exhausted",
            &[(
                "agy",
                "claude-sonnet-5-5",
                &["claude-sonnet-5-5", "gemini-3-pro"],
                "nope",
            )],
            vec![],
            "agy",
            "claude-sonnet-5-5",
            vec![crate::FallbackModel {
                harness: Some("agy".into()),
                model: "gemini-3-pro".into(),
            }],
            false,
        )
        .await;
        r.say("hello").await;
        let evs = r.until_turn_ends().await;
        assert!(
            suspended(&evs, r.sid),
            "exhausted ACP fallback list must park: {evs:?}"
        );
        assert_eq!(
            notices(&evs).len(),
            1,
            "must advance once before parking on exhaustion: {evs:?}"
        );
    });
}

/// 01a25fc9-e3ef #1: a desk parallel stream (`SessionKind::Stream`, `stream_of = desk`)
/// inherits its desk's usage-limit `fallback:` list and advances on a 429 usage limit.
#[test]
fn desk_parallel_stream_advances_on_usage_limit() {
    crate::with_test_registry(async {
        let mut r = rig(
            "fallback-stream",
            vec![usage_limit(), ok()],
            &["fake/n"],
            false,
        )
        .await;
        let desk = r.sid;
        r.store
            .set_session_memory(desk, crate::MemoryMode::Log)
            .await
            .unwrap();
        let stream = r
            .agents
            .ask(crate::ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .unwrap();
        r.sid = stream;
        r.say("work on stream").await;
        let evs = r.until_turn_ends().await;
        assert!(
            finished_with(&evs, stream, "stop"),
            "stream must finish on the fallback model: {evs:?}"
        );
        assert!(
            !suspended(&evs, stream),
            "stream must not park while the desk has a fallback: {evs:?}"
        );
        assert_eq!(r.models_requested(), ["m", "n"]);
        assert_eq!(notices(&evs).len(), 1, "{evs:?}");
        assert_eq!(
            r.store.session(stream).await.unwrap().unwrap().model,
            "fake/n"
        );
    });
}

/// 01a25fc9-e3ef #2: after a desk advances onto a fallback model, it stays on
/// the fallback until the primary's reset time passes, then reverts back to the
/// primary on the next turn.
#[test]
fn desk_reverts_to_primary_on_next_turn_after_reset() {
    crate::with_test_registry(async {
        let t0 = 1_800_000_000_000u64;
        let clock = crate::clock::MockParkClock::new(t0);
        let scratch = crate::test_dir("fallback-revert");
        let dir = scratch.path().to_path_buf();
        let (_registry, _holds) =
            super::durability_tests::registry(&dir, &dir.join("hits"), false).await;
        let (base_url, hits, bodies) =
            super::tests::fake_openai(vec![usage_limit(), ok(), ok(), ok()]).await;
        let mut agents_val = crate::supervisor::tests::agents_with_keys(dir, "fake").await;
        agents_val.clock = clock.clone();
        agents_val.auth_for_test().gateways.write().unwrap().insert(
            "fake".into(),
            crate::providers::Gateway {
                base_url,
                key: "k".into(),
                runtime: None,
                protocol: None,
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
        let sid = SessionId::new();
        store
            .create_session(sid, "fake/m", None, None, None)
            .await
            .unwrap();
        // Mark as a desk with a user title so background title/suggestions calls
        // do not consume the sequential fake server queue.
        store.set_desk(sid, Some("ops")).await.unwrap();
        store.set_title(sid, "desk").await.unwrap();
        store.set_user_titled(sid).await.unwrap();
        agents
            .ask(crate::SetDeskModel {
                session: sid,
                model: Some("fake/m".into()),
                effort: None,
            })
            .await
            .unwrap();
        agents
            .ask(crate::SetDeskFallback {
                session: sid,
                fallback: vec![crate::FallbackModel {
                    harness: None,
                    model: "fake/n".into(),
                }],
            })
            .await
            .unwrap();
        let mut r = Rig {
            sid,
            agents,
            rx,
            hits,
            bodies,
            store,
            _scratch: scratch,
            _registry,
        };

        // Turn 1: primary hits usage limit (`resets in 3h 12m`), advances to `fake/n`.
        r.say("turn 1").await;
        let evs1 = r.until_turn_ends().await;
        assert!(finished_with(&evs1, sid, "stop"), "{evs1:?}");
        assert_eq!(r.models_requested(), ["m", "n"]);

        // Advance 1h (still before 3h 12m reset): Turn 2 stays on `fake/n`.
        clock.advance(Duration::from_secs(3600));
        r.say("turn 2").await;
        let evs2 = r.until_turn_ends().await;
        assert!(finished_with(&evs2, sid, "stop"), "{evs2:?}");
        assert_eq!(r.models_requested(), ["m", "n", "n"]);

        // Advance past 3h 12m reset (+2h 15m): Turn 3 reverts back to `fake/m`.
        clock.advance(Duration::from_secs(2 * 3600 + 15 * 60));
        r.say("turn 3").await;
        let evs3 = r.until_turn_ends().await;
        assert!(finished_with(&evs3, sid, "stop"), "{evs3:?}");
        assert_eq!(
            r.models_requested(),
            ["m", "n", "n", "m"],
            "desk must revert to primary `m` after reset time: {evs3:?}"
        );
        assert!(
            evs3.iter().any(|e| matches!(
                e,
                AgentEvent::ModelChanged { session, model } if *session == sid && model == "fake/m"
            )),
            "revert must emit ModelChanged for primary: {evs3:?}"
        );
        assert_eq!(r.store.session(sid).await.unwrap().unwrap().model, "fake/m");
    });
}

/// 01a25fc9-e3ef #4: an explicit `/model` pick equal to the desk's primary
/// survives a restart (never advances on a usage limit), and a configured-model
/// follow (`manual: false`) clears the persisted explicit flag so fallback works again.
#[test]
fn explicit_model_equal_to_primary_survives_restart_and_clears_on_follow() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("fallback-explicit-restart");
        let dir = scratch.path().to_path_buf();
        let (_registry, _holds) =
            super::durability_tests::registry(&dir, &dir.join("hits"), false).await;
        let sid = SessionId::new();

        // Boot 1: desk on `fake/m`, user explicitly runs `/model fake/m`.
        {
            let agents_val = crate::supervisor::tests::agents_with_keys(dir.clone(), "fake").await;
            let store = agents_val.store.clone();
            let agents: ActorRef<crate::supervisor::Agents> =
                kameo::actor::Spawn::spawn(agents_val);
            store
                .create_session(sid, "fake/m", None, None, None)
                .await
                .unwrap();
            agents
                .ask(crate::SetDeskModel {
                    session: sid,
                    model: Some("fake/m".into()),
                    effort: None,
                })
                .await
                .unwrap();
            agents
                .ask(crate::SetDeskFallback {
                    session: sid,
                    fallback: vec![crate::FallbackModel {
                        harness: None,
                        model: "fake/n".into(),
                    }],
                })
                .await
                .unwrap();
            agents
                .ask(crate::SetModel {
                    session: Some(sid),
                    model: "fake/m".into(),
                    manual: true,
                })
                .await
                .unwrap();
            agents.stop_gracefully().await.ok();
            agents.wait_for_shutdown().await;
        }

        // Boot 2: fresh supervisor on the same DB; roster re-sends SetDeskModel + SetDeskFallback.
        {
            let (base_url, hits, bodies) =
                super::tests::fake_openai(vec![usage_limit(), ok()]).await;
            let agents_val = crate::supervisor::tests::agents_with_keys(dir.clone(), "fake").await;
            agents_val.auth_for_test().gateways.write().unwrap().insert(
                "fake".into(),
                crate::providers::Gateway {
                    base_url,
                    key: "k".into(),
                    runtime: None,
                    protocol: None,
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
            agents
                .ask(crate::SetDeskModel {
                    session: sid,
                    model: Some("fake/m".into()),
                    effort: None,
                })
                .await
                .unwrap();
            agents
                .ask(crate::SetDeskFallback {
                    session: sid,
                    fallback: vec![crate::FallbackModel {
                        harness: None,
                        model: "fake/n".into(),
                    }],
                })
                .await
                .unwrap();
            let mut r = Rig {
                sid,
                agents: agents.clone(),
                rx,
                hits,
                bodies,
                store,
                _scratch: crate::test_dir("fallback-explicit-restart-holder"),
                _registry: _registry.clone(),
            };
            r.say("after restart").await;
            let evs = r.until_turn_ends().await;
            assert!(
                suspended(&evs, sid),
                "explicit /model equal to primary must still park after restart: {evs:?}"
            );
            assert!(notices(&evs).is_empty(), "{evs:?}");
            assert_eq!(r.models_requested(), ["m"]);

            // Cancel the parked turn, then apply a configured-model follow (`manual: false`)
            // which clears the persisted explicit flag.
            let _ = agents
                .ask(crate::Cancel {
                    session: sid,
                    keep: None,
                    scope: crate::CancelScope::Root,
                    reason: crate::CancelReason::Stop,
                    hold_queue: false,
                })
                .await;
            agents
                .ask(crate::SetModel {
                    session: Some(sid),
                    model: "fake/m".into(),
                    manual: false,
                })
                .await
                .unwrap();
            agents.stop_gracefully().await.ok();
            agents.wait_for_shutdown().await;
        }

        // Boot 3: after configured-model follow cleared explicit, fallback advances on usage limit.
        {
            let (base_url, hits, bodies) =
                super::tests::fake_openai(vec![usage_limit(), ok()]).await;
            let agents_val = crate::supervisor::tests::agents_with_keys(dir.clone(), "fake").await;
            agents_val.auth_for_test().gateways.write().unwrap().insert(
                "fake".into(),
                crate::providers::Gateway {
                    base_url,
                    key: "k".into(),
                    runtime: None,
                    protocol: None,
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
            agents
                .ask(crate::SetDeskModel {
                    session: sid,
                    model: Some("fake/m".into()),
                    effort: None,
                })
                .await
                .unwrap();
            agents
                .ask(crate::SetDeskFallback {
                    session: sid,
                    fallback: vec![crate::FallbackModel {
                        harness: None,
                        model: "fake/n".into(),
                    }],
                })
                .await
                .unwrap();
            let mut r = Rig {
                sid,
                agents,
                rx,
                hits,
                bodies,
                store,
                _scratch: scratch,
                _registry,
            };
            r.say("after follow").await;
            let evs = r.until_turn_ends().await;
            assert!(
                finished_with(&evs, sid, "stop"),
                "configured-model follow must clear explicit flag across restart: {evs:?}"
            );
            assert_eq!(r.models_requested(), ["m", "n"]);
        }
    });
}

fn server_500() -> String {
    http("500 Internal Server Error", "text/plain", "500 internal server error")
}

fn server_529_overloaded() -> String {
    http(
        "529 Overloaded",
        "application/json",
        r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
    )
}

/// A desk rig backed by a controllable `MockParkClock` (and marked as a
/// user-titled desk so background title/suggestion calls never consume the fake
/// provider queue).
async fn clocked_rig(
    tag: &str,
    responses: Vec<String>,
    fallback: &[&str],
    explicit: bool,
) -> (Rig, Arc<crate::clock::MockParkClock>) {
    let t0 = 1_800_000_000_000u64;
    let clock = crate::clock::MockParkClock::new(t0);
    let scratch = crate::test_dir(tag);
    let dir = scratch.path().to_path_buf();
    let (_registry, _holds) =
        super::durability_tests::registry(&dir, &dir.join("hits"), false).await;
    let (base_url, hits, bodies) = super::tests::fake_openai(responses).await;
    let mut agents_val = crate::supervisor::tests::agents_with_keys(dir, "fake").await;
    agents_val.clock = clock.clone();
    agents_val.auth_for_test().gateways.write().unwrap().insert(
        "fake".into(),
        crate::providers::Gateway {
            base_url,
            key: "k".into(),
            runtime: None,
            protocol: None,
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
    let sid = SessionId::new();
    store
        .create_session(sid, "fake/m", None, None, None)
        .await
        .unwrap();
    store.set_desk(sid, Some("ops")).await.unwrap();
    store.set_title(sid, "desk").await.unwrap();
    store.set_user_titled(sid).await.unwrap();
    agents
        .ask(crate::SetDeskModel {
            session: sid,
            model: Some("fake/m".into()),
            effort: None,
        })
        .await
        .unwrap();
    agents
        .ask(crate::SetDeskFallback {
            session: sid,
            fallback: fallback
                .iter()
                .map(|m| crate::FallbackModel {
                    harness: None,
                    model: (*m).to_owned(),
                })
                .collect(),
        })
        .await
        .unwrap();
    if explicit {
        agents
            .ask(crate::SetModel {
                session: Some(sid),
                model: "fake/m".into(),
                manual: true,
            })
            .await
            .unwrap();
    }
    (
        Rig {
            sid,
            agents,
            rx,
            hits,
            bodies,
            store,
            _scratch: scratch,
            _registry,
        },
        clock,
    )
}

/// Drain events until `TurnFinished` or `TurnSuspended` for `r.sid`, waking
/// `MockParkClock` whenever a transient retry backoff is waiting.
async fn until_turn_ends_driving_retries(
    r: &mut Rig,
    clock: &crate::clock::MockParkClock,
) -> Vec<AgentEvent> {
    let sid = r.sid;
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut tick = tokio::time::interval(Duration::from_millis(5));
        loop {
            tokio::select! {
                ev = r.rx.recv() => {
                    let ev = ev.expect("bus closed");
                    let end = matches!(
                        &ev,
                        AgentEvent::TurnFinished { session, .. }
                            | AgentEvent::TurnSuspended { session, .. } if *session == sid
                    );
                    seen.push(ev);
                    if end {
                        return;
                    }
                }
                _ = tick.tick() => {
                    if clock.waiter_count() > 0
                        && let Some(&(_, deadline)) = clock.recorded_waits().last()
                        && deadline > clock.now_ms()
                    {
                        clock.set_ms(deadline);
                    }
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("turn did not end; events: {seen:?}"));
    seen
}

/// (a) HTTP 5xx exhausts same-model transient retries, then advances to the
/// next fallback entry and finishes the turn on it.
#[test]
fn server_error_5xx_advances_after_retries_exhausted() {
    crate::with_test_registry(async {
        let (mut r, clock) = clocked_rig(
            "fallback-5xx",
            vec![
                server_500(),
                server_500(),
                server_500(),
                server_500(),
                ok(),
            ],
            &["fake/n", "fake/o"],
            false,
        )
        .await;
        r.say("hello").await;
        let evs = until_turn_ends_driving_retries(&mut r, &clock).await;
        assert!(
            finished_with(&evs, r.sid, "stop"),
            "turn must finish on fallback after 5xx retries spent: {evs:?}"
        );
        assert!(!suspended(&evs, r.sid), "must not park on 5xx: {evs:?}");
        assert_eq!(r.models_requested(), ["m", "m", "m", "m", "n"]);
        assert_eq!(
            notices(&evs),
            ["model fallback: fake/m hit a server error; continuing on fake/n (fallback 1 of 2)"]
        );
        assert!(
            evs.iter().any(|e| matches!(
                e,
                AgentEvent::ModelChanged { session, model }
                    if *session == r.sid && model == "fake/n"
            )),
            "expected ModelChanged for fake/n: {evs:?}"
        );
        assert_eq!(
            r.store.session(r.sid).await.unwrap().unwrap().model,
            "fake/n"
        );
    });
}

/// (b) HTTP 529 overloaded (`overloaded_error`) exhausts same-model retries,
/// then advances to the next fallback entry and finishes the turn on it.
#[test]
fn server_error_529_overloaded_advances_after_retries_exhausted() {
    crate::with_test_registry(async {
        let (mut r, clock) = clocked_rig(
            "fallback-529",
            vec![
                server_529_overloaded(),
                server_529_overloaded(),
                server_529_overloaded(),
                server_529_overloaded(),
                ok(),
            ],
            &["fake/n"],
            false,
        )
        .await;
        r.say("hello").await;
        let evs = until_turn_ends_driving_retries(&mut r, &clock).await;
        assert!(
            finished_with(&evs, r.sid, "stop"),
            "turn must finish on fallback after 529 retries spent: {evs:?}"
        );
        assert_eq!(r.models_requested(), ["m", "m", "m", "m", "n"]);
        assert_eq!(
            notices(&evs),
            ["model fallback: fake/m hit a server error; continuing on fake/n (fallback 1 of 1)"]
        );
        assert!(
            evs.iter().any(|e| matches!(
                e,
                AgentEvent::ModelChanged { session, model }
                    if *session == r.sid && model == "fake/n"
            )),
            "expected ModelChanged for fake/n: {evs:?}"
        );
        assert_eq!(
            r.store.session(r.sid).await.unwrap().unwrap().model,
            "fake/n"
        );
    });
}

/// (c) Plain 400 client error never retries and never fails over: the turn ends
/// with an error on the primary model.
#[test]
fn client_error_400_never_advances_fallback() {
    crate::with_test_registry(async {
        let bad = http(
            "400 Bad Request",
            "text/plain",
            "400 invalid_request_error: bad parameter",
        );
        let (mut r, clock) = clocked_rig(
            "fallback-400",
            vec![bad, ok()],
            &["fake/n"],
            false,
        )
        .await;
        r.say("hello").await;
        let evs = until_turn_ends_driving_retries(&mut r, &clock).await;
        assert!(finished_with(&evs, r.sid, "error"), "{evs:?}");
        assert!(notices(&evs).is_empty(), "{evs:?}");
        assert_eq!(r.models_requested(), ["m"]);
        assert_eq!(
            r.store.session(r.sid).await.unwrap().unwrap().model,
            "fake/m"
        );
    });
}

/// (d) An explicit `/model` pick opts out of server-error fallback: after
/// retries are spent, the turn ends with an error on the chosen model.
#[test]
fn server_error_with_explicit_model_pick_never_advances() {
    crate::with_test_registry(async {
        let (mut r, clock) = clocked_rig(
            "fallback-5xx-explicit",
            vec![
                server_500(),
                server_500(),
                server_500(),
                server_500(),
                ok(),
            ],
            &["fake/n"],
            true,
        )
        .await;
        r.say("hello").await;
        let evs = until_turn_ends_driving_retries(&mut r, &clock).await;
        assert!(
            finished_with(&evs, r.sid, "error"),
            "explicit model must end with error after 5xx retries spent: {evs:?}"
        );
        assert!(notices(&evs).is_empty(), "{evs:?}");
        assert_eq!(r.models_requested(), ["m", "m", "m", "m"]);
        assert_eq!(
            r.store.session(r.sid).await.unwrap().unwrap().model,
            "fake/m"
        );
    });
}

/// (e) After a server-error fallback, turns stay on the fallback while inside
/// the revert window (default 1h), then revert back to the primary on the next
/// fresh turn once the window has passed.
#[test]
fn server_error_fallback_reverts_to_primary_after_window() {
    crate::with_test_registry(async {
        let (mut r, clock) = clocked_rig(
            "fallback-5xx-revert",
            vec![
                server_500(),
                server_500(),
                server_500(),
                server_500(),
                ok(),
                ok(),
                ok(),
            ],
            &["fake/n"],
            false,
        )
        .await;

        // Turn 1: primary hits 500 four times -> advances to fake/n and succeeds.
        r.say("turn 1").await;
        let evs1 = until_turn_ends_driving_retries(&mut r, &clock).await;
        assert!(finished_with(&evs1, r.sid, "stop"), "{evs1:?}");
        assert_eq!(r.models_requested(), ["m", "m", "m", "m", "n"]);

        // 55 minutes later (still inside the 1h default window): Turn 2 stays on fake/n.
        clock.advance(Duration::from_secs(55 * 60));
        r.say("turn 2").await;
        let evs2 = until_turn_ends_driving_retries(&mut r, &clock).await;
        assert!(finished_with(&evs2, r.sid, "stop"), "{evs2:?}");
        assert_eq!(r.models_requested(), ["m", "m", "m", "m", "n", "n"]);

        // 10 more minutes later (past 1h): Turn 3 reverts to primary fake/m.
        clock.advance(Duration::from_secs(10 * 60));
        r.say("turn 3").await;
        let evs3 = until_turn_ends_driving_retries(&mut r, &clock).await;
        assert!(finished_with(&evs3, r.sid, "stop"), "{evs3:?}");
        assert_eq!(
            r.models_requested(),
            ["m", "m", "m", "m", "n", "n", "m"],
            "desk must revert to primary `m` after cooldown window: {evs3:?}"
        );
        assert!(
            evs3.iter().any(|e| matches!(
                e,
                AgentEvent::ModelChanged { session, model }
                    if *session == r.sid && model == "fake/m"
            )),
            "revert must emit ModelChanged for primary: {evs3:?}"
        );
        assert_eq!(
            notices(&evs3),
            ["model fallback: fake/m server error cooldown elapsed; reverting from fake/n"]
        );
        assert_eq!(
            r.store.session(r.sid).await.unwrap().unwrap().model,
            "fake/m"
        );
    });
}

/// (f) When the primary is still failing with 5xx after the revert window
/// passes, the reverted turn exhausts retries on the primary and fails over to
/// the fallback again cleanly.
#[test]
fn server_error_revert_fails_over_again_when_primary_still_failing() {
    crate::with_test_registry(async {
        let (mut r, clock) = clocked_rig(
            "fallback-5xx-revert-fail-again",
            vec![
                // Turn 1: primary fails 4 times, fallback succeeds.
                server_500(),
                server_500(),
                server_500(),
                server_500(),
                ok(),
                // Turn 2 (after 1h): primary still fails 4 times, fallback succeeds again.
                server_500(),
                server_500(),
                server_500(),
                server_500(),
                ok(),
            ],
            &["fake/n"],
            false,
        )
        .await;

        r.say("turn 1").await;
        let evs1 = until_turn_ends_driving_retries(&mut r, &clock).await;
        assert!(finished_with(&evs1, r.sid, "stop"), "{evs1:?}");
        assert_eq!(r.models_requested(), ["m", "m", "m", "m", "n"]);

        // Advance past the 1h cooldown window.
        clock.advance(Duration::from_secs(3601));
        r.say("turn 2").await;
        let evs2 = until_turn_ends_driving_retries(&mut r, &clock).await;
        assert!(finished_with(&evs2, r.sid, "stop"), "{evs2:?}");
        assert_eq!(
            r.models_requested(),
            ["m", "m", "m", "m", "n", "m", "m", "m", "m", "n"],
            "reverted primary still failing must fail over cleanly again: {evs2:?}"
        );
        assert_eq!(
            notices(&evs2),
            [
                "model fallback: fake/m server error cooldown elapsed; reverting from fake/n",
                "model fallback: fake/m hit a server error; continuing on fake/n (fallback 1 of 1)",
            ]
        );
        assert_eq!(
            r.store.session(r.sid).await.unwrap().unwrap().model,
            "fake/n"
        );
    });
}

/// ACP desk hitting a server error (529 overloaded) switches to its fallback
/// model with a "server error" notice instead of failing the turn or parking.
#[cfg(not(target_os = "ios"))]
#[test]
fn acp_desk_server_error_switches_to_native_fallback() {
    crate::with_test_registry(async {
        let (mut r, _logs) = acp_desk_rig_with_error(
            "acp-fallback-server-error",
            &[("agy", "claude-sonnet-5-5", &["claude-sonnet-5-5"], "nope")],
            "529 Overloaded: overloaded_error, try again later",
            vec![anthropic_ok()],
            ("agy", "claude-sonnet-5-5"),
            vec![crate::FallbackModel {
                harness: None,
                model: "anthropic/claude-sonnet-5-5".into(),
            }],
            false,
        )
        .await;
        r.say("hello from agy desk").await;
        let evs = r.until_turn_ends().await;
        assert!(
            finished_with(&evs, r.sid, "end_turn") || finished_with(&evs, r.sid, "stop"),
            "turn must finish on native fallback after ACP server error: {evs:?}"
        );
        assert!(
            !suspended(&evs, r.sid),
            "ACP server error must not park: {evs:?}"
        );
        assert_eq!(r.hits.load(Ordering::SeqCst), 1);
        let ns = notices(&evs);
        assert_eq!(ns.len(), 1, "expected one model fallback notice: {evs:?}");
        assert!(
            ns[0].contains("hit a server error")
                && ns[0].contains("anthropic/claude-sonnet-5-5"),
            "unexpected notice: {}",
            ns[0]
        );
        assert_eq!(
            r.store.session(r.sid).await.unwrap().unwrap().model,
            "anthropic/claude-sonnet-5-5"
        );
    });
}

/// ACP desk hitting a server error with an empty fallback list ends with an
/// error (does NOT park like a usage limit).
#[cfg(not(target_os = "ios"))]
#[test]
fn acp_desk_server_error_with_empty_list_errors_without_parking() {
    crate::with_test_registry(async {
        let (mut r, _logs) = acp_desk_rig_with_error(
            "acp-fallback-server-error-empty",
            &[("agy", "claude-sonnet-5-5", &["claude-sonnet-5-5"], "nope")],
            "503 Service Unavailable",
            vec![],
            ("agy", "claude-sonnet-5-5"),
            vec![],
            false,
        )
        .await;
        r.say("hello").await;
        let evs = r.until_turn_ends().await;
        assert!(
            finished_with(&evs, r.sid, "error"),
            "ACP server error with no fallback must error: {evs:?}"
        );
        assert!(
            !suspended(&evs, r.sid),
            "ACP server error must never park: {evs:?}"
        );
        assert!(notices(&evs).is_empty(), "{evs:?}");
    });
}

#[test]
fn fallback_revert_secs_config_default_and_yaml() {
    assert_eq!(crate::AgentConfig::default().fallback_revert_secs, 3600);
    let custom: crate::AgentConfig =
        serde_yaml::from_str("fallback_revert_secs: 120\n").unwrap();
    assert_eq!(custom.fallback_revert_secs, 120);
}
