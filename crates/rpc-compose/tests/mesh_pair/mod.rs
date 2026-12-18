//! Two engines in one process for the remote-approval tests (183 §5.1): the owner "a" of a
//! session, with its event relay serving `Watch` streams and its `theuth/rpc/1` dispatch, and a
//! front door "b" whose client watches that session. The kameo registry is process-wide, so the
//! approval and tool registry actors are a's and the agent, replica and sessions actors are b's.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use agent::store::Store;
use futures::StreamExt as _;
use jsonrpsee::core::server::Subscription;
use replica::{ALPN_RPC, ALPN_SESSIONS, ByteStream, PeerEvent, PeerId, Transport};
use runtime::{Plugin as _, Runtime, SessionId};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc};
use wire::RuntimeWire as _;

type Inbound = (PeerId, Box<dyn ByteStream>);

/// One side of a two-engine link carrying `theuth/rpc/1` and `theuth/sessions/1`.
struct Link {
    me: PeerId,
    peer: PeerId,
    to_peer: HashMap<&'static str, mpsc::UnboundedSender<Inbound>>,
    inbound: HashMap<&'static str, tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>>,
    events: broadcast::Sender<PeerEvent>,
}

fn link() -> (Arc<Link>, Arc<Link>) {
    let mut to_a = HashMap::new();
    let mut to_b = HashMap::new();
    let mut in_a = HashMap::new();
    let mut in_b = HashMap::new();
    for alpn in [ALPN_RPC, ALPN_SESSIONS] {
        let (tx, rx) = mpsc::unbounded_channel();
        to_a.insert(alpn, tx);
        in_a.insert(alpn, tokio::sync::Mutex::new(rx));
        let (tx, rx) = mpsc::unbounded_channel();
        to_b.insert(alpn, tx);
        in_b.insert(alpn, tokio::sync::Mutex::new(rx));
    }
    let a = Arc::new(Link {
        me: PeerId("a".into()),
        peer: PeerId("b".into()),
        to_peer: to_b,
        inbound: in_a,
        events: broadcast::channel(8).0,
    });
    let b = Arc::new(Link {
        me: PeerId("b".into()),
        peer: PeerId("a".into()),
        to_peer: to_a,
        inbound: in_b,
        events: broadcast::channel(8).0,
    });
    (a, b)
}

#[async_trait::async_trait]
impl Transport for Link {
    fn peers(&self) -> Vec<PeerId> {
        vec![self.peer.clone()]
    }

    async fn open(&self, peer: &PeerId, alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
        anyhow::ensure!(*peer == self.peer, "no such peer");
        let to = self
            .to_peer
            .get(alpn)
            .ok_or_else(|| anyhow::anyhow!("refused"))?;
        let (mine, theirs) = tokio::io::duplex(1 << 20);
        to.send((self.me.clone(), Box::new(theirs)))
            .map_err(|_| anyhow::anyhow!("peer gone"))?;
        Ok(Box::new(mine))
    }

    async fn accept(&self, alpn: &str) -> anyhow::Result<Inbound> {
        let Some(rx) = self.inbound.get(alpn) else {
            std::future::pending::<()>().await;
            unreachable!()
        };
        rx.lock()
            .await
            .recv()
            .await
            .ok_or_else(|| anyhow::anyhow!("closed"))
    }

    fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
        self.events.subscribe()
    }
}

/// The owner's `theuth/sessions/1` accept loop: every stream to `relay`.
fn accept_sessions(relay: kameo::actor::ActorRef<sessionsync::events::EventRelay>, t: Arc<Link>) {
    use sessionsync::types::Msg;
    tokio::spawn(async move {
        while let Ok((_, stream)) = t.accept(ALPN_SESSIONS).await {
            let mut framed = sessionsync::events::framed(stream);
            let Some(Ok(first)) = framed.next().await else {
                continue;
            };
            let (session, from_seq, bus) = match Msg::decode(&first) {
                Ok(Msg::Events { session, from_seq }) => (session, from_seq, false),
                Ok(Msg::Watch { session, from_seq }) => (session, from_seq, true),
                _ => continue,
            };
            let r = relay.clone();
            tokio::spawn(async move {
                sessionsync::events::serve(&r, framed, session, from_seq, bus).await
            });
        }
    });
}

/// The next frame of `topic` on a wire feed (5 s at most).
async fn next_of(feed: &mut broadcast::Receiver<Arc<wire::WireFrame>>, topic: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let f = feed.recv().await.expect("wire feed");
            if f.descriptor.as_ref().is_some_and(|d| d.topic == topic) {
                return f.event.clone();
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {topic} within 5 s"))
}

/// The front door's client API (the modules the desktop talks to) on a fresh connection.
pub fn client(rt: &Runtime) -> (jsonrpsee::Methods, rpc_core::RpcPeerGuard) {
    let server = rpc_compose::new_server(rt.clone());
    let mut methods: jsonrpsee::Methods = rpc_core::merge_described([
        rpc_compose::rpc_module(server.clone()),
        agent::rpc_module(server.clone()),
        sessionsync::rpc_module(server.clone()),
        tasks::rpc_module(server.clone()),
        tools::rpc_module(server),
    ])
    .expect("test RPC descriptors")
    .module
    .into();
    let (peer, guard) = rpc_core::RpcPeer::open();
    methods.extensions_mut().insert(peer);
    (methods, guard)
}

/// The next `subscribe_topics` item's event (out of its `{topic, version, event}` envelope).
pub async fn next(sub: &mut Subscription) -> Value {
    let item: Value = tokio::time::timeout(Duration::from_secs(5), sub.next())
        .await
        .expect("an event within 5 s")
        .expect("stream open")
        .expect("decodable")
        .0;
    match item.get("event") {
        Some(event) if item.get("topic").is_some() => event.clone(),
        _ => item,
    }
}

/// Items until one of `ty` (inclusive) that `pick` accepts, or panic after 5 s.
pub async fn until(sub: &mut Subscription, ty: &str, pick: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let v = next(sub).await;
            if v["type"] == ty && pick(&v) {
                return v;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {ty} within 5 s"))
}

/// Until b's follow of the session reports `live` (5 s at most).
async fn follow_state(feed: &mut broadcast::Receiver<Arc<wire::WireFrame>>, live: bool) {
    let topic = <sessionsync::events::FollowState as wire::WireEvent>::TOPIC;
    let reached = tokio::time::timeout(Duration::from_secs(5), async {
        while next_of(feed, topic).await["live"] != live {}
    })
    .await;
    assert!(reached.is_ok(), "b's follow never became live={live}");
}

/// The two engines, linked, with b following a's session live.
pub struct Pair {
    pub dir: tempfile::TempDir,
    pub session: SessionId,
    pub rt_a: Runtime,
    pub store_a: Store,
    pub rt_b: Runtime,
    following: Option<rpc_core::Following>,
}

impl Pair {
    /// a owns `session`; `owner` is a's `theuth/rpc/1` dispatch (forwarded calls land there).
    pub async fn start(owner: impl FnOnce(&Runtime) -> jsonrpsee::Methods) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (la, lb) = link();
        let session = SessionId::new();

        let rt_a = Runtime::new(figment::Figment::new(), dir.path().join("a"));
        std::fs::create_dir_all(&rt_a.data_dir).unwrap();
        tools::declare_wire(&rt_a).await.unwrap();
        tools::registry::start(&rt_a).await.unwrap();
        let store_a = Store::open(
            &dir.path().join("a.sqlite"),
            Some(mesh::EngineId("a".into())),
        )
        .await
        .unwrap();
        store_a
            .create_session(session, "m", None, None, None)
            .await
            .unwrap();
        let relay_a = sessionsync::events::EventRelay::spawn_on(&rt_a, store_a.clone()).await;
        relay_a
            .tell(sessionsync::events::SetTransport(la.clone()))
            .await
            .unwrap();
        accept_sessions(relay_a, la.clone());
        let methods = owner(&rt_a);
        tokio::spawn(agent::rpc_forward::serve(rt_a.clone(), la, methods));

        // b's replica row names "a" as the owner (written under a's identity).
        let rt_b = Runtime::new(figment::Figment::new(), dir.path().join("b"));
        std::fs::create_dir_all(&rt_b.data_dir).unwrap();
        let theirs = Store::open(
            &rt_b.data_dir.join("sessions.sqlite"),
            Some(mesh::EngineId("a".into())),
        )
        .await
        .unwrap();
        theirs
            .create_session(session, "m", None, None, None)
            .await
            .unwrap();
        theirs.close().await;
        agent::spawn_test_agents(rt_b.clone(), |_: &str| true)
            .await
            .unwrap();
        tools::declare_wire(&rt_b).await.unwrap();
        tasks::declare_wire(&rt_b).await.ok();
        Box::new(replica::ReplicaPlugin).start(&rt_b).await.unwrap();
        replica::actor()
            .unwrap()
            .ask(replica::RegisterTransport(lb))
            .await
            .unwrap();
        Box::new(sessionsync::SessionSyncPlugin)
            .start(&rt_b)
            .await
            .unwrap();

        // A client of b watches the session (`set_event_focus` holds this guard): b follows a.
        let mut feed = rt_b.wire_events();
        let following = sessionsync::events::follow(session).expect("relay running");
        follow_state(&mut feed, true).await;
        Self {
            dir,
            session,
            rt_a,
            store_a,
            rt_b,
            following: Some(following),
        }
    }

    /// b's client leaves the session and comes back (a refocus): the stream reopens and the
    /// owner replays the cards still pending.
    pub async fn refollow(&mut self) {
        let mut feed = self.rt_b.wire_events();
        self.following.take();
        follow_state(&mut feed, false).await;
        self.following = Some(sessionsync::events::follow(self.session).expect("relay running"));
        follow_state(&mut feed, true).await;
    }

    pub async fn close(mut self) {
        self.following.take();
        self.store_a.close().await;
    }
}
