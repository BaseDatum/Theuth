//! 76 §7: a cancel that names the heard prefix. A raw OpenAI-compatible
//! endpoint streams two sentences and the naming chunk of a tool call, then
//! holds the stream open; the real [`Session`] actor is cancelled mid-stream.
//! `CancelTurn { keep: Some(..) }` persists exactly the prefix and finishes
//! with `interrupted`; `keep: None` on the same session is today's cancel.
//! The post-turn case: a request whose text contains [`FINISH`] gets three
//! sentences and a closed stream, and [`TrimTurn`] rewrites the persisted
//! reply to the heard prefix. One tokio test per scenario set: the tool
//! registry is a process-global actor bound to the runtime that spawned it.

use std::sync::Arc;
use std::time::Duration;

use genai::Client;
use genai::chat::ChatRole;
use kameo::actor::Spawn as _;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::vision_fallback_tests::Sink;
use super::*;

const FIRST: &str = "The build is green. ";
const SECOND: &str = "Two tests were skipped. ";
/// What the caller says was heard: the two sentences, as `talk` would join them.
const KEEP: &str = "The build is green. Two tests were skipped.";
/// A prompt containing this word gets a reply that finishes: `THREE`.
const FINISH: &str = "reply in full";
const THREE: &str = "One. Two. Three.";

/// One SSE line as one HTTP chunk.
fn sse(line: &str) -> String {
    let line = format!("data: {line}\n\n");
    format!("{:x}\r\n{line}\r\n", line.len())
}

/// One delta as one HTTP chunk.
fn chunk(delta: serde_json::Value) -> String {
    sse(&json!({"choices": [{"index": 0, "delta": delta}]}).to_string())
}

/// Read one request: headers, then its `Content-Length` body; the body.
async fn drain_request(sock: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut piece = [0u8; 4096];
    let mut want = usize::MAX;
    let mut body_at = 0;
    while buf.len() < want {
        let Ok(n) = sock.read(&mut piece).await else {
            break;
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&piece[..n]);
        if want == usize::MAX
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            body_at = pos + 4;
            want = body_at + len;
        }
    }
    String::from_utf8_lossy(&buf[body_at.min(buf.len())..]).into_owned()
}

/// A local OpenAI-compatible endpoint: every request gets `FIRST`, `SECOND`
/// and a chunk naming a `shell` call, then the stream is held until the
/// client hangs up (the cancel) or 30 s pass. The stream never ends, so the
/// call is never in a `StreamEnd`. A request mentioning `FINISH` instead
/// gets `THREE` and a closed stream: a short reply that finished streaming.
async fn holding_openai() -> (String, Requests) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1/", listener.local_addr().unwrap());
    let requests: Requests = Arc::default();
    let log = requests.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                let request = drain_request(&mut sock).await;
                log.lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(request.clone());
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                if request.contains(FINISH) {
                    let body = format!(
                        "{head}{}{}{}0\r\n\r\n",
                        chunk(json!({"role": "assistant", "content": THREE})),
                        sse(&json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})
                            .to_string()),
                        sse("[DONE]"),
                    );
                    let _ = sock.write_all(body.as_bytes()).await;
                    return;
                }
                let body = format!(
                    "{head}{}{}{}",
                    chunk(json!({"role": "assistant", "content": FIRST})),
                    chunk(json!({"content": SECOND})),
                    chunk(
                        json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                        "function": {"name": "shell", "arguments": ""}}]})
                    ),
                );
                let _ = sock.write_all(body.as_bytes()).await;
                let mut sink = [0u8; 64];
                let _ = tokio::time::timeout(Duration::from_secs(30), async {
                    while matches!(sock.read(&mut sink).await, Ok(n) if n > 0) {}
                })
                .await;
            });
        }
    });
    (base_url, requests)
}

/// Request bodies the endpoint received, in order.
type Requests = Arc<std::sync::Mutex<Vec<String>>>;

struct Harness {
    store: Store,
    id: SessionId,
    events: UnboundedReceiver<AgentEvent>,
    actor: ActorRef<Session>,
    /// Dropped last: the scratch dir outlives the actor that uses it.
    _dir: crate::TestDir,
}

impl Harness {
    /// A session actor on a fresh store whose model is the gateway at `base_url`.
    async fn new(base_url: String) -> Self {
        let scratch = crate::test_dir("interrupt");
        let dir = scratch.path().to_path_buf();
        let store = Store::open_memory().await.unwrap();
        let id = SessionId::new();
        store
            .create_session(id, "fake/m", None, None, None)
            .await
            .unwrap();
        let auth = Auth::stub(&dir);
        auth.gateways
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                "fake".into(),
                crate::providers::Gateway {
                    base_url,
                    key: "k".into(),
                    runtime: None,
                    protocol: None,
                },
            );
        let model = Resolved {
            id: "fake/m".into(),
            genai: "fake::m".into(),
            provider: Some("fake".into()),
            model: None,
        };
        let rt = Runtime::new(figment::Figment::new(), dir.clone());
        let (tx, events) = unbounded_channel();
        let sink = Sink::spawn_with_mailbox(Sink(tx), runtime::subscriber_mailbox());
        rt.subscribe::<Sink, AgentEvent>(&sink).await;
        let actor = Session::spawn(Session::new(
            id,
            0,
            (model, None),
            None,
            SessionState::resume(0, None, vec![]),
            Arc::new(AgentConfig::default()),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            store.clone(),
            Client::new().unwrap(),
            auth,
            rt,
            Arc::new(models::Catalog::load(&dir)),
            None,
            Arc::new(Semaphore::new(1)),
            SessionResources::durable_arc(&dir),
        ));
        Self {
            store,
            id,
            events,
            actor,
            _dir: scratch,
        }
    }

    /// Bus events up to and including the first `done` one.
    async fn drain_until(&mut self, done: impl Fn(&AgentEvent) -> bool) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(10), self.events.recv())
                .await
                .expect("event within 10s")
                .expect("bus alive");
            let stop = done(&ev);
            out.push(ev);
            if stop {
                return out;
            }
        }
    }

    /// Open a turn.
    async fn tell(&self, text: &str) {
        self.actor
            .tell(UserInput {
                channel: None,
                id: None,
                text: text.into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
    }

    /// Open a turn the endpoint completes (`FINISH` in `text`) and wait for
    /// its handback; returns its `turn_seq`.
    async fn finished_turn(&mut self, text: &str) -> i64 {
        assert!(text.contains(FINISH));
        self.tell(text).await;
        let events = self.settled().await;
        assert_ne!(stop_reason(&events), "error", "{events:#?}");
        events
            .iter()
            .find_map(|e| match e {
                AgentEvent::TurnStarted { turn_seq, .. } => Some(*turn_seq),
                _ => None,
            })
            .expect("TurnStarted")
    }

    /// Events through the turn's handback (`TurnFinished`, then the settled
    /// `ContextChanged`): only then is the actor idle for an edit.
    async fn settled(&mut self) -> Vec<AgentEvent> {
        let mut events = self
            .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
            .await;
        events.extend(
            self.drain_until(
                |e| matches!(e, AgentEvent::ContextChanged { reason, .. } if reason == "settled"),
            )
            .await,
        );
        events
    }

    /// Open a turn, wait for the tool call to be named (both sentences have
    /// streamed by then), cancel with `keep`, and return every event through
    /// `TurnFinished`.
    async fn interrupted_turn(&mut self, text: &str, keep: Option<String>) -> Vec<AgentEvent> {
        self.tell(text).await;
        let mut events = self
            .drain_until(|e| matches!(e, AgentEvent::ToolCallPending { .. }))
            .await;
        assert_eq!(deltas(&events), [FIRST, SECOND]);
        self.actor
            .tell(CancelTurn {
                keep,
                drain_queue: false,
                hold_queue: false,
            })
            .await
            .unwrap();
        events.extend(
            self.drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
                .await,
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolCallStarted { .. })),
            "the tool named in the dropped stream never dispatches: {events:#?}"
        );
        events
    }

    /// `(role, last line)` of every stored row, in order — the user rows
    /// carry the `<time/>` tag on their first line.
    async fn rows(&self) -> Vec<(ChatRole, String)> {
        self.store
            .messages(self.id)
            .await
            .unwrap()
            .into_iter()
            .map(|(_, m)| {
                let text = text_of(&m.content);
                (m.role, text.lines().last().unwrap_or_default().to_owned())
            })
            .collect()
    }
}

fn deltas(events: &[AgentEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TextDelta { text, .. } => Some(text.as_ref()),
            _ => None,
        })
        .collect()
}

fn stop_reason(events: &[AgentEvent]) -> &str {
    events
        .iter()
        .find_map(|e| match e {
            AgentEvent::TurnFinished { stop_reason, .. } => Some(stop_reason.as_str()),
            _ => None,
        })
        .expect("TurnFinished")
}

#[test]
fn cancel_with_keep_persists_the_heard_prefix_then_a_plain_cancel_drops() {
    crate::with_test_registry(scenarios());
}

async fn scenarios() {
    let scratch = crate::test_dir("interrupt-reg");
    let reg_dir = scratch.path().to_path_buf();
    let reg_rt = Runtime::new(figment::Figment::new(), reg_dir.clone());
    tools::registry::start(&reg_rt).await.unwrap();

    let (base_url, _) = holding_openai().await;
    let mut h = Harness::new(base_url).await;

    // `keep: Some` — exactly the heard prefix, as one assistant message; no
    // recovery note; the turn finishes `interrupted`.
    let events = h.interrupted_turn("Report.", Some(KEEP.into())).await;
    assert_eq!(stop_reason(&events), "interrupted");
    assert_eq!(
        h.rows().await,
        [
            (ChatRole::User, "Report.".to_owned()),
            (ChatRole::Assistant, KEEP.to_owned()),
        ]
    );

    // `keep: None` on the same session — today's cancel: nothing of the
    // stream is persisted, and the earlier prefix did not leak into this turn.
    let events = h.interrupted_turn("Again.", None).await;
    assert_eq!(stop_reason(&events), "cancelled");
    assert_eq!(
        h.rows().await,
        [
            (ChatRole::User, "Report.".to_owned()),
            (ChatRole::Assistant, KEEP.to_owned()),
            (ChatRole::User, "Again.".to_owned()),
        ]
    );

    // An empty prefix persists nothing but still stops as `interrupted`.
    let events = h.interrupted_turn("Once more.", Some(String::new())).await;
    assert_eq!(stop_reason(&events), "interrupted");
    assert_eq!(h.rows().await.len(), 4, "{:#?}", h.rows().await);
}

#[test]
fn trim_rewrites_the_finished_reply_to_the_heard_prefix() {
    crate::with_test_registry(trim_scenarios());
}

/// 76 §7, the post-turn case: `TrimTurn` on a reply that finished streaming.
async fn trim_scenarios() {
    let scratch = crate::test_dir("trim-reg");
    let reg_dir = scratch.path().to_path_buf();
    let reg_rt = Runtime::new(figment::Figment::new(), reg_dir.clone());
    tools::registry::start(&reg_rt).await.unwrap();

    let (base_url, requests) = holding_openai().await;
    let mut h = Harness::new(base_url).await;

    // Refused while a turn runs: the held stream is in flight.
    h.tell("Report.").await;
    h.drain_until(|e| matches!(e, AgentEvent::ToolCallPending { .. }))
        .await;
    assert_eq!(
        h.actor
            .ask(TrimTurn {
                turn: 0,
                keep: "x".into()
            })
            .await
            .map_err(|e| e.to_string()),
        Err("turn in flight".to_owned())
    );
    h.actor
        .tell(CancelTurn {
            keep: None,
            drain_queue: false,
            hold_queue: false,
        })
        .await
        .unwrap();
    h.settled().await;

    // A short reply finishes streaming in full; the user heard two sentences.
    // Its user row follows the cancelled turn's, so it is no turn *start* in
    // the store's sense — `turn_seq` is still what `talk` has.
    let turn = h.finished_turn("Please reply in full.").await;
    assert_eq!(
        h.rows().await,
        [
            (ChatRole::User, "Report.".to_owned()),
            (ChatRole::User, "Please reply in full.".to_owned()),
            (ChatRole::Assistant, THREE.to_owned()),
        ]
    );
    h.actor
        .ask(TrimTurn {
            turn,
            keep: "One. Two.".into(),
        })
        .await
        .unwrap();
    let events = h
        .drain_until(|e| matches!(e, AgentEvent::ContextChanged { .. }))
        .await;
    assert!(matches!(
        events.last(),
        Some(AgentEvent::ContextChanged { reason, .. }) if reason == "trim"
    ));
    assert_eq!(
        h.rows().await[2],
        (ChatRole::Assistant, "One. Two.".to_owned())
    );

    // The in-memory history was replaced too: the next request carries the
    // heard prefix and not the third sentence.
    let turn = h.finished_turn("Please reply in full again.").await;
    let last = requests
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .last()
        .cloned()
        .unwrap();
    assert!(last.contains("One. Two."), "{last}");
    assert!(!last.contains("Three."), "{last}");

    // Empty `keep` deletes the reply; a second trim finds nothing.
    h.actor
        .ask(TrimTurn {
            turn,
            keep: String::new(),
        })
        .await
        .unwrap();
    h.drain_until(|e| matches!(e, AgentEvent::ContextChanged { .. }))
        .await;
    assert_eq!(
        h.rows()
            .await
            .into_iter()
            .map(|(r, _)| r)
            .collect::<Vec<_>>(),
        [
            ChatRole::User,
            ChatRole::User,
            ChatRole::Assistant,
            ChatRole::User
        ]
    );
    let breakdown = h.actor.ask(ContextBreakdownNow).await.unwrap().unwrap();
    assert_eq!(breakdown.tail_messages, 4);
    assert_eq!(
        h.actor
            .ask(TrimTurn {
                turn,
                keep: "z".into()
            })
            .await
            .map_err(|e| e.to_string()),
        Err("no assistant row".to_owned())
    );
}

/// The follow-up queued behind the first turn in the drain test.
const DRAINED_FOLLOWUP: &str = "Queued follow-up that must be drained.";

#[test]
fn cancel_turn_drain_queue_discards_queued_followup() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("drain-queue-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();

        let (base_url, requests) = holding_openai().await;
        let mut h = Harness::new(base_url).await;

        h.tell("First turn.").await;
        h.drain_until(|e| matches!(e, AgentEvent::ToolCallPending { .. }))
            .await;
        // Count turn requests only: background title/tag calls hit the same
        // endpoint at random times and may quote the user's text.
        assert_eq!(turn_requests(&requests, "First turn.").len(), 1);
        assert!(turn_requests(&requests, DRAINED_FOLLOWUP).is_empty());

        // Queue a follow-up while the first turn is genuinely in flight.
        h.actor
            .tell(UserInput {
                channel: None,
                id: Some(runtime::InputId::new()),
                text: DRAINED_FOLLOWUP.into(),
                files: Vec::new(),
                ticket: None,
                scope: None,
                defer: false,
                origin: None,
            })
            .await
            .unwrap();
        let queued = h.actor.ask(QueuedInputs).await.unwrap();
        assert_eq!(
            queued.len(),
            1,
            "follow-up should be queued behind active turn"
        );

        h.actor
            .tell(CancelTurn {
                keep: None,
                drain_queue: true,
                hold_queue: false,
            })
            .await
            .unwrap();
        let events = h
            .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
            .await;
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::TurnFinished { stop_reason, .. } if stop_reason == "cancelled"
        )));

        // Queue must now be empty and no second model request should start.
        let queued_after = h.actor.ask(QueuedInputs).await.unwrap();
        assert!(
            queued_after.is_empty(),
            "drain_queue=true must discard queued follow-up: {queued_after:?}"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        let drained = turn_requests(&requests, DRAINED_FOLLOWUP);
        assert!(
            drained.is_empty(),
            "drained follow-up must not trigger a second turn: {} request(s)",
            drained.len()
        );
        assert_eq!(
            turn_requests(&requests, "First turn.").len(),
            1,
            "only the first turn may have hit the model"
        );
    });
}

/// Two identified messages queue behind a turn held mid-stream; both contain
/// [`FINISH`], so any turn they open completes.
const QUEUED_A: &str = "Queued A, reply in full.";
const QUEUED_B: &str = "Queued B, reply in full.";

fn queued_input(id: runtime::InputId, text: &str) -> UserInput {
    UserInput {
        channel: None,
        id: Some(id),
        text: text.into(),
        files: Vec::new(),
        ticket: None,
        scope: None,
        defer: false,
        origin: None,
    }
}

/// The 50 §6.3 scenario: a turn is in flight, two identified messages queue, then
/// Stop with `hold_queue`. Returns once the cancelled turn has handed back and the
/// actor has settled (the drain, if any, ran), with every event up to then.
async fn stopped_with_two_queued(
    h: &mut Harness,
    hold_queue: bool,
) -> ([runtime::InputId; 2], Vec<AgentEvent>) {
    h.tell("First turn.").await;
    h.drain_until(|e| matches!(e, AgentEvent::ToolCallPending { .. }))
        .await;
    let ids = [runtime::InputId::new(), runtime::InputId::new()];
    for (id, text) in ids.iter().zip([QUEUED_A, QUEUED_B]) {
        h.actor.tell(queued_input(*id, text)).await.unwrap();
    }
    assert_eq!(h.actor.ask(QueuedInputs).await.unwrap().len(), 2);
    h.actor
        .tell(CancelTurn {
            keep: None,
            drain_queue: false,
            hold_queue,
        })
        .await
        .unwrap();
    let events = h
        .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        .await;
    (ids, events)
}

/// The model requests so far that mention `needle`.
fn mentioning(requests: &Requests, needle: &str) -> Vec<String> {
    requests
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|r| r.contains(needle))
        .cloned()
        .collect()
}

/// Like [`mentioning`], but only turn requests: the background title and tag
/// calls (bodies carrying `Current title: ` / `User's last message:`) quote the
/// user's text too, and fire at random times, so they are filtered out.
fn turn_requests(requests: &Requests, needle: &str) -> Vec<String> {
    mentioning(requests, needle)
        .into_iter()
        .filter(|r| !r.contains("Current title: ") && !r.contains("User's last message:"))
        .collect()
}

/// Events until the actor's next handback settles (`ContextChanged settled`).
async fn until_settled(h: &mut Harness) -> Vec<AgentEvent> {
    h.drain_until(|e| matches!(e, AgentEvent::ContextChanged { reason, .. } if reason == "settled"))
        .await
}

fn turn_started_texts(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TurnStarted { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// Test 1: Stop with `hold_queue = true` while two messages are queued starts no
/// turn; both stay queued, listed `held`, announced by `QueueHeld`.
#[test]
fn hold_queue_stop_starts_no_turn_and_lists_both_held() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("hold-queue-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();
        let (base_url, requests) = holding_openai().await;
        let mut h = Harness::new(base_url).await;

        let (ids, mut events) = stopped_with_two_queued(&mut h, true).await;
        events.extend(until_settled(&mut h).await);
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::TurnFinished { stop_reason, .. } if stop_reason == "cancelled"
        )));
        assert!(
            events.iter().any(|e| matches!(
                e,
                AgentEvent::QueueHeld { ids: held, .. } if *held == ids
            )),
            "QueueHeld names both, in order: {events:#?}"
        );

        let listed = h.actor.ask(QueuedInputs).await.unwrap();
        assert_eq!(
            listed.iter().map(|q| (q.id, q.held)).collect::<Vec<_>>(),
            [(ids[0], true), (ids[1], true)],
            "both are listed held, in order: {listed:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            h.events.try_recv().is_err(),
            "nothing more happens after the Stop settled"
        );
        assert!(
            mentioning(&requests, QUEUED_A).is_empty()
                && mentioning(&requests, QUEUED_B).is_empty(),
            "held inputs must not reach the model"
        );
        assert!(
            turn_started_texts(&events).is_empty(),
            "no turn started after the Stop: {events:#?}"
        );
    });
}

/// Test 2 (regression guard, green at base): Stop with `hold_queue = false` is
/// today's behaviour — the queue drains into the next turn once the cancelled one
/// unwinds (50 §6.3), in order, in one batch.
#[test]
fn stop_without_hold_queue_still_drains_the_queue() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("no-hold-queue-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();
        let (base_url, requests) = holding_openai().await;
        let mut h = Harness::new(base_url).await;

        let (ids, _) = stopped_with_two_queued(&mut h, false).await;
        let next = h
            .drain_until(|e| matches!(e, AgentEvent::TurnStarted { .. }))
            .await;
        assert_eq!(
            turn_started_texts(&next),
            [format!("{QUEUED_A}\n{QUEUED_B}")],
            "the drain opens one turn with both, oldest first"
        );
        for id in ids {
            assert!(
                next.iter().any(|e| matches!(
                    e,
                    AgentEvent::InputInjected { id: got, .. } if *got == id
                )),
                "{id:?} injected: {next:#?}"
            );
        }
        assert!(
            !next
                .iter()
                .any(|e| matches!(e, AgentEvent::QueueHeld { .. })),
            "nothing is held by default"
        );
        // `TurnStarted` is published before the request reaches the server: wait for it.
        for _ in 0..100 {
            if !mentioning(&requests, QUEUED_A).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let sent = mentioning(&requests, QUEUED_A);
        assert!(!sent.is_empty(), "the drained turn reached the model");
        for r in &sent {
            assert!(
                matches!((r.find(QUEUED_A), r.find(QUEUED_B)), (Some(a), Some(b)) if a < b),
                "both queued messages ride one request, A before B"
            );
        }
        assert!(h.actor.ask(QueuedInputs).await.unwrap().is_empty());
    });
}

/// Test 3: `ReleaseHeld` runs the held inputs through the normal drain, in order.
/// The drain batches what one scope admits, so they share one turn (as after any
/// turn end) — oldest first, each injected once, in order.
#[test]
fn release_held_runs_them_in_order_through_the_normal_drain() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("release-held-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();
        let (base_url, requests) = holding_openai().await;
        let mut h = Harness::new(base_url).await;

        let (ids, _) = stopped_with_two_queued(&mut h, true).await;
        until_settled(&mut h).await;
        assert!(mentioning(&requests, QUEUED_A).is_empty());

        let released = h.actor.ask(ReleaseHeld::default()).await.unwrap();
        assert_eq!(released, ids, "released in the order they were queued");
        let mut events = h
            .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
            .await;
        events.extend(until_settled(&mut h).await);
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::QueueReleased { ids: got, .. } if *got == ids
        )));
        let injected: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::InputInjected { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(injected, ids, "injected once each, oldest first");
        assert_eq!(
            turn_started_texts(&events),
            [format!("{QUEUED_A}\n{QUEUED_B}")]
        );
        let sent = mentioning(&requests, QUEUED_A);
        assert!(!sent.is_empty(), "the release reached the model");
        for r in &sent {
            assert!(
                matches!((r.find(QUEUED_A), r.find(QUEUED_B)), (Some(a), Some(b)) if a < b),
                "A reaches the model before B, in one request"
            );
        }
        assert!(h.actor.ask(QueuedInputs).await.unwrap().is_empty());
        // Nothing left held: a second release is a no-op.
        assert!(
            h.actor
                .ask(ReleaseHeld::default())
                .await
                .unwrap()
                .is_empty()
        );
    });
}

const QUEUED_C: &str = "Queued C, reply in full.";

/// Like [`stopped_with_two_queued`] with three messages (A, B, C), always `hold_queue`.
async fn stopped_with_three_held(h: &mut Harness) -> [runtime::InputId; 3] {
    h.tell("First turn.").await;
    h.drain_until(|e| matches!(e, AgentEvent::ToolCallPending { .. }))
        .await;
    let ids = [
        runtime::InputId::new(),
        runtime::InputId::new(),
        runtime::InputId::new(),
    ];
    for (id, text) in ids.iter().zip([QUEUED_A, QUEUED_B, QUEUED_C]) {
        h.actor.tell(queued_input(*id, text)).await.unwrap();
    }
    assert_eq!(h.actor.ask(QueuedInputs).await.unwrap().len(), 3);
    h.actor
        .tell(CancelTurn {
            keep: None,
            drain_queue: false,
            hold_queue: true,
        })
        .await
        .unwrap();
    h.drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        .await;
    until_settled(h).await;
    ids
}

/// `ReleaseHeld { ids: Some(..) }` releases only those held inputs, ahead of the queue and in
/// their ORIGINAL held order (not the order given); the rest stay held; the event carries
/// only the released ids. Asserts on request text, not request counts (background
/// title/tag requests make counts racy).
#[test]
fn release_subset_runs_only_those_in_order_and_keeps_the_rest_held() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("release-subset-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();
        let (base_url, requests) = holding_openai().await;
        let mut h = Harness::new(base_url).await;

        let [a, b, c] = stopped_with_three_held(&mut h).await;
        assert!(mentioning(&requests, QUEUED_A).is_empty());

        // Given as [C, A, A-again, unknown]: only held ones, once, in held order.
        let given = vec![c, a, a, runtime::InputId::new()];
        let released = h.actor.ask(ReleaseHeld { ids: Some(given) }).await.unwrap();
        assert_eq!(released, [a, c], "held order, not the order given");
        let mut events = h
            .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
            .await;
        events.extend(until_settled(&mut h).await);
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::QueueReleased { ids: got, .. } if *got == [a, c]
        )));
        let injected: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::InputInjected { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(injected, [a, c], "injected once each, A then C");
        assert_eq!(
            turn_started_texts(&events),
            [format!("{QUEUED_A}\n{QUEUED_C}")]
        );
        let sent = mentioning(&requests, QUEUED_A);
        assert!(!sent.is_empty(), "the release reached the model");
        for r in &sent {
            assert!(
                matches!((r.find(QUEUED_A), r.find(QUEUED_C)), (Some(x), Some(y)) if x < y),
                "A reaches the model before C"
            );
        }
        assert!(
            mentioning(&requests, QUEUED_B).is_empty(),
            "B is still held: no request mentions it"
        );
        let listed = h.actor.ask(QueuedInputs).await.unwrap();
        assert_eq!(
            listed.iter().map(|q| (q.id, q.held)).collect::<Vec<_>>(),
            [(b, true)],
            "{listed:?}"
        );
    });
}

/// Regression guard: `ids: None` still releases everything held (passes at base too: it
/// is today's behaviour).
#[test]
fn release_without_ids_still_releases_all() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("release-all-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();
        let (base_url, requests) = holding_openai().await;
        let mut h = Harness::new(base_url).await;

        let ids = stopped_with_three_held(&mut h).await;
        let released = h.actor.ask(ReleaseHeld { ids: None }).await.unwrap();
        assert_eq!(released, ids, "all three, in held order");
        let mut events = h
            .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
            .await;
        events.extend(until_settled(&mut h).await);
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::QueueReleased { ids: got, .. } if *got == ids
        )));
        assert_eq!(
            turn_started_texts(&events),
            [format!("{QUEUED_A}\n{QUEUED_B}\n{QUEUED_C}")]
        );
        for needle in [QUEUED_A, QUEUED_B, QUEUED_C] {
            assert!(!mentioning(&requests, needle).is_empty(), "{needle}");
        }
        assert!(h.actor.ask(QueuedInputs).await.unwrap().is_empty());
    });
}

/// Test 4: discarding held inputs (`WithdrawInput` per id — what `QueueDiscardHeld`
/// does) empties the queue and starts no turn.
#[test]
fn discarding_held_inputs_empties_the_queue_and_starts_no_turn() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("discard-held-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();
        let (base_url, requests) = holding_openai().await;
        let mut h = Harness::new(base_url).await;

        let (ids, _) = stopped_with_two_queued(&mut h, true).await;
        until_settled(&mut h).await;
        for (id, text) in ids.iter().zip([QUEUED_A, QUEUED_B]) {
            assert_eq!(h.actor.ask(WithdrawInput(*id)).await.unwrap(), text);
        }
        let events = h
            .drain_until(|e| matches!(e, AgentEvent::InputWithdrawn { id, .. } if *id == ids[1]))
            .await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::InputWithdrawn { id, .. } if *id == ids[0]))
        );
        assert!(h.actor.ask(QueuedInputs).await.unwrap().is_empty());
        assert!(
            h.actor
                .ask(ReleaseHeld::default())
                .await
                .unwrap()
                .is_empty(),
            "nothing left to release"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(h.events.try_recv().is_err(), "no turn starts");
        assert!(mentioning(&requests, QUEUED_A).is_empty());
    });
}

/// A message typed while others are held is a new input: it starts its turn at once,
/// and the held ones stay held — the turn's own batch drain never takes them.
#[test]
fn new_input_while_held_starts_a_turn_and_leaves_the_held_ones() {
    crate::with_test_registry(async {
        let scratch = crate::test_dir("new-while-held-reg");
        let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
        tools::registry::start(&reg_rt).await.unwrap();
        let (base_url, requests) = holding_openai().await;
        let mut h = Harness::new(base_url).await;

        let (ids, _) = stopped_with_two_queued(&mut h, true).await;
        until_settled(&mut h).await;

        let fresh = runtime::InputId::new();
        let fresh_text = "Fresh message, reply in full.";
        h.actor.tell(queued_input(fresh, fresh_text)).await.unwrap();
        let mut events = h
            .drain_until(|e| matches!(e, AgentEvent::TurnFinished { .. }))
            .await;
        events.extend(until_settled(&mut h).await);
        assert_eq!(turn_started_texts(&events), [fresh_text]);
        assert!(!mentioning(&requests, fresh_text).is_empty());
        assert!(
            mentioning(&requests, QUEUED_A).is_empty(),
            "the held ones never reached the model"
        );

        let listed = h.actor.ask(QueuedInputs).await.unwrap();
        assert_eq!(
            listed.iter().map(|q| (q.id, q.held)).collect::<Vec<_>>(),
            [(ids[0], true), (ids[1], true)],
            "the held ones were not drained by the unrelated turn's end"
        );
    });
}
