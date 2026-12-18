//! Item 10 + B3: two-node/three-node mesh replication tests for `pause_all` over
//! an in-process loopback [`replica::Transport`], driving the PRODUCTION [`mesh::Mesh`]
//! actor (`SetPauseAll` / `GetPauseAll`), production startup `reconcile_pause_all`,
//! and production `spawn_replica_watcher` (no re-implemented watcher).
//!
//! Verifies:
//! 1. `SetPauseAll` on node A replicates to connected node B through the production
//!    watcher, flips B's `PauseAllGate`, and emits `MeshEvent::Changed { reason: "pause_all" }`;
//! 2. An engine offline while `pause_all` changes applies the current value on reconnect
//!    and emits `MeshEvent::Changed { reason: "pause_all" }`;
//! 3. A later resume on B wins over A's earlier pause by HLC last-writer-wins on both nodes
//!    and emits `MeshEvent::Changed { reason: "pause_all" }` on the flipped node;
//! 4. Startup reconcile applies replicated `mesh_meta["pause_all"]` into the local gate
//!    (emitting `MeshEvent::Changed { reason: "pause_all" }`) and seeds `mesh_meta["pause_all"]`
//!    from a locally paused gate when the replicated key is absent.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mesh::store::Store;
use mesh::{EngineId, GetPauseAll, MeshEvent, PauseAllTestMesh, SetPauseAll};
use replica::{ByteStream, Engine, PeerEvent, PeerId, Transport};
use runtime::{PauseAll, Runtime};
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
    rt: Runtime,
    store: Store,
    _engine: Arc<Engine>,
    transport: Arc<Loop>,
    mesh: PauseAllTestMesh,
}

impl Node {
    async fn new(name: &str, switch: &Arc<Switch>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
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

        // Start the REAL production Mesh actor, reconcile, and replica watcher.
        let mesh = mesh::start_pause_all_test_mesh(rt.clone(), store.clone(), Some(handle), name)
            .await
            .unwrap();

        Self {
            _dir: dir,
            id: PeerId(name.to_owned()),
            rt,
            store,
            _engine: engine,
            transport,
            mesh,
        }
    }

    async fn set_pause_all(&self, state: PauseAll) {
        let got = self
            .mesh
            .actor
            .ask(SetPauseAll(state.clone()))
            .await
            .unwrap();
        assert_eq!(got, state.normalized());
    }

    async fn shutdown(self) {
        self.rt.shutdown.cancel();
        self.mesh.shutdown().await;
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

fn drain_events(rx: &mut broadcast::Receiver<MeshEvent>) {
    while rx.try_recv().is_ok() {}
}

async fn wait_gate_and_event(node: &mut Node, want: PauseAll) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut saw_event = false;
    loop {
        while let Ok(ev) = node.mesh.events.try_recv() {
            if matches!(ev, MeshEvent::Changed { ref reason } if reason == "pause_all") {
                saw_event = true;
            }
        }
        let store_state = node.mesh.actor.ask(GetPauseAll).await.unwrap();
        if node.rt.pause_all_state() == want && store_state == Some(want.clone()) && saw_event {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "node {} did not converge to {want:?}; gate={:?}, store={:?}, saw_event={saw_event}",
            node.id,
            node.rt.pause_all_state(),
            store_state,
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Item 10 + B3: production `SetPauseAll` + production replica watcher syncs across
/// connected peers, catches up an offline peer on reconnect, resolves partition conflicts
/// via HLC LWW, and emits `MeshEvent::Changed { reason: "pause_all" }` on each flip.
#[tokio::test]
async fn pause_all_mesh_replication_reconnect_and_hlc_lww() {
    let switch = Arc::new(Switch::default());
    let mut a = Node::new("node-a", &switch).await;
    let mut b = Node::new("node-b", &switch).await;
    let mut c = Node::new("node-c", &switch).await;

    drain_events(&mut a.mesh.events);
    drain_events(&mut b.mesh.events);
    drain_events(&mut c.mesh.events);

    // 1. Live connected sync: A and B are connected; C is offline.
    connect(&switch, &a, &b);
    let paused_a = PauseAll::active(1_700_000_001_000, "engine-a");
    a.set_pause_all(paused_a.clone()).await;
    wait_gate_and_event(&mut b, paused_a.clone()).await;
    assert!(b.rt.is_paused_all());
    assert!(
        !c.rt.is_paused_all(),
        "offline node C must not be paused before connecting"
    );

    // 2. Offline reconnect: C connects to A and applies the current paused state
    // via the production watcher, emitting `MeshEvent::Changed { reason: "pause_all" }`.
    connect(&switch, &a, &c);
    wait_gate_and_event(&mut c, paused_a.clone()).await;
    assert!(c.rt.is_paused_all());

    // 3. Partition + HLC LWW: disconnect A and B, A pauses at t1, then B resumes later at t2 > t1.
    // Reconnect: B's later resume must win over A's earlier pause on BOTH A and B, and A must
    // emit `MeshEvent::Changed { reason: "pause_all" }` on the replicated flip.
    disconnect(&switch, &a, &b);
    drain_events(&mut a.mesh.events);
    drain_events(&mut b.mesh.events);

    let paused_a_t1 = PauseAll::active(1_700_000_002_000, "engine-a");
    a.set_pause_all(paused_a_t1).await;
    drain_events(&mut a.mesh.events);

    // Advance wall clock so B's replica HLC is strictly newer than A's.
    tokio::time::sleep(Duration::from_millis(30)).await;
    let resumed_b_t2 = PauseAll::inactive();
    b.set_pause_all(resumed_b_t2.clone()).await;

    connect(&switch, &a, &b);
    wait_gate_and_event(&mut a, resumed_b_t2.clone()).await;
    assert!(!a.rt.is_paused_all());
    assert!(!b.rt.is_paused_all());
    assert_eq!(b.store.pause_all_get().await.unwrap(), Some(resumed_b_t2));

    a.shutdown().await;
    b.shutdown().await;
    c.shutdown().await;
}

/// B3: Production startup reconcile (`Ctx::reconcile_pause_all`) applies replicated
/// `mesh_meta["pause_all"]` into an unpaused local gate (emitting `MeshEvent::Changed`),
/// and seeds `mesh_meta["pause_all"]` from a locally paused gate when absent in the store.
#[tokio::test]
async fn pause_all_startup_reconcile_applies_replicated_and_seeds_local() {
    // Case A: replicated store is paused while local gate starts unpaused.
    let dir_a = tempfile::tempdir().unwrap();
    let rt_a = Runtime::new(Default::default(), dir_a.path().to_path_buf());
    assert!(!rt_a.is_paused_all());
    let store_a = Store::open(&dir_a.path().join("mesh.sqlite"), EngineId("eng-a".into()))
        .await
        .unwrap();
    let remote_paused = PauseAll::active(1_700_000_005_000, "remote-hub");
    store_a.pause_all_set(&remote_paused).await.unwrap();

    let mut mesh_a = mesh::start_pause_all_test_mesh(rt_a.clone(), store_a, None, "eng-a")
        .await
        .unwrap();
    assert_eq!(
        rt_a.pause_all_state(),
        remote_paused,
        "startup reconcile must apply replicated pause_all into local gate"
    );
    let mut saw_event = false;
    while let Ok(ev) = mesh_a.events.try_recv() {
        if matches!(ev, MeshEvent::Changed { ref reason } if reason == "pause_all") {
            saw_event = true;
        }
    }
    assert!(
        saw_event,
        "startup reconcile must emit MeshEvent::Changed {{ reason: \"pause_all\" }}"
    );
    rt_a.shutdown.cancel();
    mesh_a.shutdown().await;

    // Case B: local gate is persisted paused while mesh_meta["pause_all"] is absent.
    let dir_b = tempfile::tempdir().unwrap();
    let rt_b = Runtime::new(Default::default(), dir_b.path().to_path_buf());
    let local_paused = PauseAll::active(1_700_000_006_000, "eng-b");
    rt_b.pause_all_gate().set(local_paused.clone()).unwrap();
    let store_b = Store::open(&dir_b.path().join("mesh.sqlite"), EngineId("eng-b".into()))
        .await
        .unwrap();
    assert_eq!(store_b.pause_all_get().await.unwrap(), None);

    let mesh_b = mesh::start_pause_all_test_mesh(rt_b.clone(), store_b.clone(), None, "eng-b")
        .await
        .unwrap();
    assert_eq!(
        store_b.pause_all_get().await.unwrap(),
        Some(local_paused),
        "startup reconcile must seed mesh_meta[\"pause_all\"] from a locally paused gate"
    );
    rt_b.shutdown.cancel();
    mesh_b.shutdown().await;
}
