//! Item 10: two-node mesh replication tests for `pause_all` over an in-process
//! loopback [`replica::Transport`] (modeled on `crates/tasks/tests/two_node_sync.rs`).
//!
//! Verifies:
//! 1. `pause_all` set on node A replicates to connected node B;
//! 2. An engine offline while `pause_all` changes applies the current value on reconnect;
//! 3. A later resume on B wins over A's earlier pause by HLC last-writer-wins.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mesh::EngineId;
use mesh::store::Store;
use replica::{ByteStream, Engine, PeerEvent, PeerId, ReplicaHandle, Transport};
use runtime::PauseAll;
use tokio::sync::{broadcast, mpsc};

type Inbound = (PeerId, Box<dyn ByteStream>);

#[derive(Default)]
struct Switch {
    inboxes: Mutex<HashMap<(PeerId, String), mpsc::UnboundedSender<Inbound>>>,
    peers: Mutex<Vec<PeerId>>,
    links: Mutex<Vec<(PeerId, PeerId)>>,
}

impl Switch {
    fn linked(&self, a: &PeerId, b: &PeerId) -> bool {
        self.links
            .lock()
            .unwrap()
            .iter()
            .any(|(x, y)| (x == a && y == b) || (x == b && y == a))
    }
}

struct Loop {
    me: PeerId,
    switch: Arc<Switch>,
    inboxes: Mutex<HashMap<String, Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>>>>,
    events: broadcast::Sender<PeerEvent>,
}

impl Loop {
    fn new(name: &str, switch: &Arc<Switch>) -> Arc<Self> {
        let me = PeerId(name.to_owned());
        let mut rxs = HashMap::new();
        for &alpn in &[replica::ALPN_RECORDS, replica::ALPN_RECORDS2] {
            let (tx, rx) = mpsc::unbounded_channel();
            switch
                .inboxes
                .lock()
                .unwrap()
                .insert((me.clone(), alpn.to_owned()), tx);
            rxs.insert(alpn.to_owned(), Arc::new(tokio::sync::Mutex::new(rx)));
        }
        switch.peers.lock().unwrap().push(me.clone());
        Arc::new(Self {
            me,
            switch: switch.clone(),
            inboxes: Mutex::new(rxs),
            events: broadcast::channel(64).0,
        })
    }
}

#[async_trait::async_trait]
impl Transport for Loop {
    fn peers(&self) -> Vec<PeerId> {
        let peers = self.switch.peers.lock().unwrap();
        peers
            .iter()
            .filter(|p| **p != self.me && self.switch.linked(&self.me, p))
            .cloned()
            .collect()
    }

    async fn open(&self, peer: &PeerId, alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
        anyhow::ensure!(
            self.switch.linked(&self.me, peer),
            "{} is unreachable",
            peer
        );
        let (mine, theirs) = tokio::io::duplex(1 << 20);
        let inboxes = self.switch.inboxes.lock().unwrap();
        let to = inboxes
            .get(&(peer.clone(), alpn.to_owned()))
            .ok_or_else(|| anyhow::anyhow!("no such peer/alpn {peer} {alpn}"))?;
        to.send((self.me.clone(), Box::new(theirs)))
            .map_err(|_| anyhow::anyhow!("peer gone"))?;
        Ok(Box::new(mine))
    }

    async fn accept(&self, alpn: &str) -> anyhow::Result<Inbound> {
        let rx = self
            .inboxes
            .lock()
            .unwrap()
            .get(alpn)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no inbox for {alpn}"))?;
        let mut guard = rx.lock().await;
        guard
            .recv()
            .await
            .ok_or_else(|| anyhow::anyhow!("inbox closed"))
    }

    fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
        self.events.subscribe()
    }
}

struct Node {
    _dir: tempfile::TempDir,
    id: PeerId,
    store: Store,
    _engine: Arc<Engine>,
    handle: ReplicaHandle,
    transport: Arc<Loop>,
    gate: runtime::PauseAllGate,
    stop: tokio_util::sync::CancellationToken,
}

impl Node {
    async fn new(name: &str, switch: &Arc<Switch>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let gate = runtime::PauseAllGate::load(dir.path());
        let stop = tokio_util::sync::CancellationToken::new();
        let store = Store::open(&dir.path().join("mesh.sqlite"), EngineId(name.into()))
            .await
            .unwrap();
        let engine = Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let handle = engine
            .attach(
                store.pool(),
                &["peers", "engine_stats", "availability", "mesh_meta"],
            )
            .await
            .unwrap();
        let transport = Loop::new(name, switch);
        engine.register_transport(transport.clone());
        // Mirror the production mesh replica watcher: incoming `mesh_meta["pause_all"]`
        // updates the node's `PauseAllGate`.
        let mut feed = handle.subscribe();
        let own = handle.origin().clone();
        let store2 = store.clone();
        let gate2 = gate.clone();
        let stop2 = stop.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = stop2.cancelled() => break,
                    ev = feed.recv() => match ev {
                        Ok(batch) => {
                            if batch.origin == own {
                                continue;
                            }
                            if batch.changes.iter().any(|c| c.table == "mesh_meta" && c.pk == "pause_all")
                                && let Ok(Some(state)) = store2.pause_all_get().await
                            {
                                let _ = gate2.set(state);
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if let Ok(Some(state)) = store2.pause_all_get().await {
                                let _ = gate2.set(state);
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        });
        Self {
            _dir: dir,
            id: PeerId(name.to_owned()),
            store,
            _engine: engine,
            handle,
            transport,
            gate,
            stop,
        }
    }

    async fn set_pause_all(&self, state: PauseAll) {
        self.store.pause_all_set(&state).await.unwrap();
        self.gate.set(state).unwrap();
        let _ = self.handle.flush().await.unwrap();
    }
}

fn connect(switch: &Switch, a: &Node, b: &Node) {
    {
        let mut links = switch.links.lock().unwrap();
        if !links
            .iter()
            .any(|(x, y)| (*x == a.id && *y == b.id) || (*x == b.id && *y == a.id))
        {
            links.push((a.id.clone(), b.id.clone()));
        }
    }
    let _ = a.transport.events.send(PeerEvent::Connected(b.id.clone()));
    let _ = b.transport.events.send(PeerEvent::Connected(a.id.clone()));
}

fn disconnect(switch: &Switch, a: &Node, b: &Node) {
    switch
        .links
        .lock()
        .unwrap()
        .retain(|(x, y)| !((*x == a.id && *y == b.id) || (*x == b.id && *y == a.id)));
    let _ = a
        .transport
        .events
        .send(PeerEvent::Disconnected(b.id.clone()));
    let _ = b
        .transport
        .events
        .send(PeerEvent::Disconnected(a.id.clone()));
}

async fn wait_gate(node: &Node, want: PauseAll) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if node.gate.state() == want
            && node.store.pause_all_get().await.unwrap() == Some(want.clone())
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "node {} did not converge to {want:?}; gate={:?}, store={:?}",
            node.id,
            node.gate.state(),
            node.store.pause_all_get().await.unwrap()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Item 10: pause on A reaches B; an engine offline at the time applies it on
/// reconnect; a later resume on B wins over A's earlier pause (HLC).
#[tokio::test]
async fn pause_all_mesh_replication_reconnect_and_hlc_lww() {
    let switch = Arc::new(Switch::default());
    let a = Node::new("node-a", &switch).await;
    let b = Node::new("node-b", &switch).await;
    let c = Node::new("node-c", &switch).await;

    // 1. Live connected sync: A and B are connected; C is offline.
    connect(&switch, &a, &b);
    let paused_a = PauseAll::active(1_700_000_001_000, "engine-a");
    a.set_pause_all(paused_a.clone()).await;
    wait_gate(&b, paused_a.clone()).await;
    assert!(b.gate.is_paused());
    assert!(!c.gate.is_paused(), "offline node C has not synced yet");

    // 2. Offline reconnect: C connects to A and immediately applies the current paused state.
    connect(&switch, &a, &c);
    wait_gate(&c, paused_a.clone()).await;
    assert!(c.gate.is_paused());

    // 3. Partition + HLC LWW: disconnect A and B, A pauses at t1, then B resumes later at t2 > t1.
    // Reconnect: B's later resume must win over A's earlier pause on BOTH A and B.
    disconnect(&switch, &a, &b);
    let paused_a_t1 = PauseAll::active(1_700_000_002_000, "engine-a");
    a.set_pause_all(paused_a_t1.clone()).await;

    // Advance wall clock by >20ms so B's replica HLC is strictly newer than A's.
    tokio::time::sleep(Duration::from_millis(30)).await;
    let resumed_b_t2 = PauseAll::inactive();
    b.set_pause_all(resumed_b_t2.clone()).await;

    connect(&switch, &a, &b);
    wait_gate(&a, resumed_b_t2.clone()).await;
    wait_gate(&b, resumed_b_t2.clone()).await;
    assert!(!a.gate.is_paused());
    assert!(!b.gate.is_paused());

    a.stop.cancel();
    b.stop.cancel();
    c.stop.cancel();
}
