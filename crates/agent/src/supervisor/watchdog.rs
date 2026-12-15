//! Supervisor watchdog for wedged sessions whose turn task already exited.
//!
//! Periodically probes every live native session marked running (in `self.running`
//! or unreturned in `self.ledger`). If its turn task finished without delivering
//! `TurnDone` (or the session actor itself died while marked running), runs the
//! same recovery path as [`crate::loop_::CancelTurn`] and publishes
//! [`WatchdogRecovered`] on the runtime bus so the Attention inbox raises an item
//! naming the session.

use std::time::Duration;

use futures::future::join_all;
use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use runtime::{SessionId, TurnId};
use tokio_util::sync::CancellationToken;

use super::{Agents, LiveActor};
use crate::loop_::RecoverDeadTurn;

/// How often the supervisor watchdog checks running sessions for dead turn tasks.
pub(crate) const WATCHDOG_EVERY: Duration = Duration::from_secs(15);

/// Per-session probe timeout so a single slow actor cannot stall a sweep.
const WATCHDOG_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Bus event published when the supervisor watchdog recovers a wedged session.
/// Subscribed by `roster::attention::Attention` to surface an Attention item
/// naming the recovered session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchdogRecovered {
    /// Recovered session id.
    pub session: SessionId,
    /// In-flight turn id if the dead task belonged to a model turn (`None` for mini-turns).
    pub turn: Option<TurnId>,
    /// Unix milliseconds when the watchdog recovered the session.
    pub at_ms: u64,
    /// Human-readable reason shown in the Attention item detail.
    pub detail: String,
}

/// `ask` → `Vec<SessionId>`: run one watchdog sweep over every session marked
/// running, recovering any whose turn task (or actor) has already died.
#[derive(Clone, Copy, Debug)]
pub struct WatchdogSweep;

/// Spawn the background watchdog timer that periodically asks `Agents` for a
/// [`WatchdogSweep`] until `shutdown` fires or `Agents` stops.
pub(crate) fn spawn_watchdog(
    agents: ActorRef<Agents>,
    shutdown: CancellationToken,
    every: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(every) => {}
            }
            if agents.ask(WatchdogSweep).await.is_err() {
                return;
            }
        }
    })
}

impl Message<WatchdogSweep> for Agents {
    type Reply = kameo::reply::DelegatedReply<Vec<SessionId>>;

    async fn handle(
        &mut self,
        _: WatchdogSweep,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let mut alive = Vec::new();
        let mut dead_actors = Vec::new();
        for (&id, live) in &self.sessions {
            if !(self.running.contains(&id) || !self.ledger.is_idle(id)) {
                continue;
            }
            match &live.actor {
                LiveActor::Native(a) if a.is_alive() => alive.push((id, a.clone())),
                LiveActor::Native(_) => dead_actors.push(id),
                #[cfg(not(target_os = "ios"))]
                LiveActor::Acp(_) => {}
            }
        }

        let mut recovered = Vec::new();
        let rt = self.rt.clone();
        let clock = self.clock.clone();

        for id in dead_actors {
            tracing::warn!(
                session = %id,
                "watchdog: session actor stopped while marked running; unloading"
            );
            self.unload_session_only(id).await;
            let ev = WatchdogRecovered {
                session: id,
                turn: None,
                at_ms: clock.now_ms(),
                detail: "session actor stopped while marked running".to_owned(),
            };
            rt.publish(ev).await;
            recovered.push(id);
        }

        if alive.is_empty() {
            if let Some(tx) = tx {
                tx.send(recovered);
            }
            return reply;
        }

        tokio::spawn(async move {
            let results = join_all(alive.into_iter().map(|(id, actor)| async move {
                let res =
                    tokio::time::timeout(WATCHDOG_PROBE_TIMEOUT, actor.ask(RecoverDeadTurn)).await;
                (id, res)
            }))
            .await;

            for (id, res) in results {
                match res {
                    Ok(Ok(Some(rec))) => {
                        tracing::warn!(
                            session = %id,
                            turn = ?rec.turn,
                            "watchdog: recovered session with finished turn task"
                        );
                        rt.publish(WatchdogRecovered {
                            session: id,
                            turn: rec.turn,
                            at_ms: clock.now_ms(),
                            detail: rec.detail,
                        })
                        .await;
                        recovered.push(id);
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        tracing::debug!(session = %id, "watchdog: probe skipped (actor closed): {e}");
                    }
                    Err(_) => {
                        tracing::warn!(session = %id, "watchdog: probe timed out");
                    }
                }
            }
            if let Some(tx) = tx {
                tx.send(recovered);
            }
        });
        reply
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentEvent;
    use crate::loop_::AbortTurnTaskForTest;
    use crate::rpc_sessions::AgentSessionsApiServer as _;
    use crate::supervisor::tests::{With, agents_with};
    use kameo::actor::Spawn as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn has_session(agents: &ActorRef<Agents>, id: SessionId) -> bool {
        agents
            .ask(With(move |ag: &mut Agents| ag.sessions.contains_key(&id)))
            .await
            .unwrap()
    }

    /// Subscribe to any bus event `E` on `rt` into a channel.
    async fn subscribe<E: Clone + Send + 'static>(
        rt: &runtime::Runtime,
    ) -> tokio::sync::mpsc::UnboundedReceiver<E> {
        #[derive(kameo::Actor)]
        struct Sink<E: Send + 'static>(tokio::sync::mpsc::UnboundedSender<E>);
        impl<E: Send + 'static> Message<E> for Sink<E> {
            type Reply = ();
            async fn handle(&mut self, msg: E, _: &mut Context<Self, ()>) {
                let _ = self.0.send(msg);
            }
        }
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let actor = Sink::spawn_with_mailbox(Sink(tx), runtime::subscriber_mailbox());
        rt.subscribe::<Sink<E>, E>(&actor).await;
        rx
    }

    /// Fake OpenAI server: first request blocks until `release`, later ones
    /// return a minimal valid SSE reply.
    async fn fake_openai_blocking_first() -> (String, Arc<AtomicUsize>, Arc<tokio::sync::Notify>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1/", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(tokio::sync::Notify::new());
        let (counter, rel) = (hits.clone(), release.clone());
        tokio::spawn(async move {
            let body = concat!(
                "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
                "data: [DONE]\n\n"
            );
            while let Ok((mut sock, _)) = listener.accept().await {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                let rel = rel.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    if n == 1 {
                        rel.notified().await;
                        return;
                    }
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (base_url, hits, release)
    }

    /// 01a25bee-7807: the supervisor watchdog detects a running session whose
    /// turn task already exited, recovers it with NO Stop press, drains queued
    /// inputs, clears `Agents.running`, and publishes `WatchdogRecovered`.
    #[test]
    fn watchdog_recovers_wedged_session_without_stop_press() {
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents_with(false).await;
            let rt = a.rt.clone();
            let store = a.store.clone();
            tools::registry::start(&rt).await.unwrap();

            // Register a fake gateway so turns actually enter the model call and block.
            let (base_url, hits, release) = fake_openai_blocking_first().await;
            a.auth
                .gateways
                .write()
                .unwrap_or_else(|p| p.into_inner())
                .insert(
                    "fake".into(),
                    crate::providers::Gateway {
                        base_url,
                        key: "test-key".into(),
                        runtime: None,
                        protocol: None,
                    },
                );
            a.configured = Arc::new(|ns: &str| ns == "fake");
            a.default_model = "fake/m".into();

            let mut wd_rx = subscribe::<WatchdogRecovered>(&rt).await;
            let mut ev_rx = subscribe::<AgentEvent>(&rt).await;

            let agents = Agents::spawn_with_mailbox(a, runtime::subscriber_mailbox());
            rt.subscribe::<Agents, AgentEvent>(&agents).await;

            // 1. Send a real input so the session enters a blocking turn.
            let id = agents
                .ask(crate::SendInput {
                    session: None,
                    id: None,
                    text: "hang".into(),
                    files: Vec::new(),
                    channel: None,
                    delivery: crate::Delivery::Steer,
                    origin: None,
                })
                .await
                .unwrap();

            let wait_hit = tokio::time::Instant::now() + Duration::from_secs(5);
            while hits.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < wait_hit {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(hits.load(Ordering::SeqCst), 1, "first turn must reach model");

            // Wait for Agents to record `running`.
            let wait_run = tokio::time::Instant::now() + Duration::from_secs(2);
            while tokio::time::Instant::now() < wait_run {
                if agents
                    .ask(With(move |ag: &mut Agents| ag.running.contains(&id)))
                    .await
                    .unwrap()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                agents
                    .ask(With(move |ag: &mut Agents| ag.running.contains(&id)))
                    .await
                    .unwrap(),
                "Agents must mark the session running"
            );

            // Queue a follow-up input behind the live turn.
            agents
                .ask(crate::SendInput {
                    session: Some(id),
                    id: None,
                    text: "after-watchdog".into(),
                    files: Vec::new(),
                    channel: None,
                    delivery: crate::Delivery::Steer,
                    origin: None,
                })
                .await
                .unwrap();

            // 2. Kill the turn task directly without pressing Stop.
            let native = agents
                .ask(With(move |ag: &mut Agents| match &ag.sessions[&id].actor {
                    LiveActor::Native(actor) => actor.clone(),
                    #[cfg(not(target_os = "ios"))]
                    LiveActor::Acp(_) => panic!("expected native session"),
                }))
                .await
                .unwrap();
            assert!(native.ask(AbortTurnTaskForTest).await.unwrap());
            assert!(
                agents
                    .ask(With(move |ag: &mut Agents| ag.running.contains(&id)))
                    .await
                    .unwrap(),
                "session must stay wedged in Agents.running before watchdog fires"
            );

            // 3. Start the periodic watchdog (NO Stop press!) and verify unprompted recovery.
            let shutdown = CancellationToken::new();
            let wd_task = spawn_watchdog(
                agents.clone(),
                shutdown.clone(),
                Duration::from_millis(50),
            );

            let rec = tokio::time::timeout(Duration::from_secs(3), wd_rx.recv())
                .await
                .expect("watchdog must publish WatchdogRecovered without any Stop press")
                .expect("bus open");
            assert_eq!(rec.session, id);
            assert!(rec.turn.is_some());
            assert!(rec.detail.contains("watchdog"), "detail: {}", rec.detail);

            // Wait for the queued follow-up turn to start and finish cleanly.
            let mut saw_followup_started = false;
            let mut saw_followup_finished = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline && !saw_followup_finished {
                match tokio::time::timeout(Duration::from_millis(100), ev_rx.recv()).await {
                    Ok(Some(AgentEvent::TurnStarted { session, text, .. }))
                        if session == id && text == "after-watchdog" =>
                    {
                        saw_followup_started = true;
                    }
                    Ok(Some(AgentEvent::TurnFinished { session, .. }))
                        if session == id && saw_followup_started =>
                    {
                        saw_followup_finished = true;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => {}
                }
            }
            assert!(
                saw_followup_started && saw_followup_finished,
                "queued input must run after watchdog recovery"
            );

            let idle_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while tokio::time::Instant::now() < idle_deadline {
                let running = agents
                    .ask(With(move |ag: &mut Agents| ag.running.contains(&id)))
                    .await
                    .unwrap();
                if !running {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                !agents
                    .ask(With(move |ag: &mut Agents| ag.running.contains(&id)))
                    .await
                    .unwrap(),
                "Agents.running must clear after watchdog recovery"
            );
            let msgs = store.messages(id).await.unwrap();
            assert!(msgs.iter().any(|(_, m)| {
                m.content
                    .joined_texts()
                    .is_some_and(|t| t.contains("after-watchdog"))
            }));

            shutdown.cancel();
            let _ = wd_task.await;
            release.notify_waiters();
            agents.kill();
        });
    }

    /// 01a25bee-7807: the owner-only `unload_session` RPC unloads a wedged root
    /// desk without restarting the engine or deleting its history, and rejects guests.
    #[test]
    fn owner_unload_session_rpc_unloads_wedged_root_desk_and_rejects_guest() {
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents_with(true).await;
            let rt = a.rt.clone();
            let store = a.store.clone();
            let (root_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
            store.set_desk(root_desk, Some("research")).await.unwrap();
            store
                .append(root_desk, &genai::chat::ChatMessage::user("keep my history"))
                .await
                .unwrap();

            let agents = Agents::spawn(a);
            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(crate::AGENT_ACTOR);
            agents.register(crate::AGENT_ACTOR).unwrap();

            // Load the root desk into `self.sessions` and mark it wedged/running.
            agents
                .ask(crate::PinTitle {
                    session: root_desk,
                    pinned: false,
                })
                .await
                .unwrap();
            agents
                .ask(With(move |ag: &mut Agents| {
                    ag.running.insert(root_desk);
                }))
                .await
                .unwrap();
            assert!(has_session(&agents, root_desk).await);

            let server = rpc_core::Server::new(rt);
            // Guest peer is refused.
            let (guest_peer, _guest_guard) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
            let mut guest_ext = jsonrpsee::Extensions::new();
            guest_ext.insert(guest_peer);
            let err = server
                .unload_session(&guest_ext, root_desk)
                .await
                .expect_err("guest must be refused on owner-only unload_session RPC");
            assert!(
                err.message().contains("owner only"),
                "unexpected guest error: {err:?}"
            );
            assert!(
                has_session(&agents, root_desk).await,
                "rejected guest call must not unload the desk"
            );

            // Owner RPC unloads the wedged root desk.
            let (owner_peer, _owner_guard) = rpc_core::RpcPeer::open();
            let mut owner_ext = jsonrpsee::Extensions::new();
            owner_ext.insert(owner_peer);
            assert!(
                server
                    .unload_session(&owner_ext, root_desk)
                    .await
                    .unwrap(),
                "first unload_session must report true (actor unloaded)"
            );
            assert!(
                !has_session(&agents, root_desk).await,
                "root desk actor must be unloaded from self.sessions"
            );
            assert!(
                !agents
                    .ask(With(move |ag: &mut Agents| ag.running.contains(&root_desk)))
                    .await
                    .unwrap(),
                "root desk must no longer be marked running after unload"
            );

            // Second call is a clean idempotent no-op returning false.
            assert!(
                !server
                    .unload_session(&owner_ext, root_desk)
                    .await
                    .unwrap(),
                "second unload_session on already-unloaded desk must return false"
            );

            // History in SQLite is preserved and LoadSession reports not running.
            let loaded = agents
                .ask(crate::LoadSession {
                    session: root_desk,
                    before: None,
                    limit: None,
                    settled_only: false,
                })
                .await
                .unwrap();
            assert!(!loaded.running);
            assert!(
                store
                    .messages(root_desk)
                    .await
                    .unwrap()
                    .iter()
                    .any(|(_, m)| {
                        m.content
                            .joined_texts()
                            .is_some_and(|t| t.contains("keep my history"))
                    }),
                "unload_session must preserve session history"
            );

            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(crate::AGENT_ACTOR);
            agents.kill();
        });
    }
}
