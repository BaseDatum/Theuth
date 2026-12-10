//! 01a25c67: the per-agent `fallback:` list against a fake provider, through a
//! real turn. A desk whose model answers a usage-limit 429 continues on the
//! list's next entry; every other failure, an explicit model and an empty or
//! spent list leave the item-1 park (or the error) exactly as it was.

use std::sync::atomic::Ordering;
use std::time::Duration;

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
