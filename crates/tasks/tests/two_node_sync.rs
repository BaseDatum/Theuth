//! Two-node convergence tests for the replicated task board over an in-process
//! loopback [`replica::Transport`].
//!
//! Exercises live create/move replication, home-engine checkout enforcement,
//! post-partition convergence with zero duplicates, and the `tasks.state`
//! terminal-wins merge rule (`done` / `cancelled` beat concurrent non-terminal
//! writes with newer HLCs, while explicit user reopens still propagate).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use replica::{ByteStream, Engine, Hlc, PeerEvent, PeerId, ReplicaHandle, Transport};
use sqlx::Row as _;
use tasks::config::TasksConfig;
use tasks::ledger::Ledger;
use tasks::store::Store;
use tasks::thread::Thread;
use tasks::types::{Owner, TaskCreate, TaskId, TaskPatch, TaskState, WakeReason};
use tokio::sync::{broadcast, mpsc};

type Inbound = (PeerId, Box<dyn ByteStream>);

/// In-process loopback switch connecting simulated mesh peers.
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
            .ok_or_else(|| anyhow::anyhow!("unsupported alpn {alpn}"))?;
        rx.lock()
            .await
            .recv()
            .await
            .ok_or_else(|| anyhow::anyhow!("switch closed"))
    }

    fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
        self.events.subscribe()
    }
}

/// Connect or partition `a` and `b` and emit peer events to both transports.
fn link(switch: &Switch, a: &Loop, b: &Loop, up: bool) {
    let mut links = switch.links.lock().unwrap();
    links.retain(|(x, y)| !((x == &a.me && y == &b.me) || (x == &b.me && y == &a.me)));
    if up {
        links.push((a.me.clone(), b.me.clone()));
    }
    drop(links);
    let ev = |p: &PeerId| {
        if up {
            PeerEvent::Connected(p.clone())
        } else {
            PeerEvent::Disconnected(p.clone())
        }
    };
    let _ = a.events.send(ev(&b.me));
    let _ = b.events.send(ev(&a.me));
}

struct NoopThread;

#[async_trait::async_trait]
impl Thread for NoopThread {
    async fn create(
        &self,
        _task: &str,
        _title: &str,
        _body: &str,
        _home: Option<&str>,
    ) -> Option<String> {
        None
    }

    async fn set_home(&self, _doc: &str, _home: &str) {}

    async fn append(&self, _doc: &str, _markdown: &str) {}

    async fn read(&self, _doc: &str) -> Option<String> {
        None
    }

    async fn headings(&self, _doc: &str) -> Result<Option<document::DocHeadings>, String> {
        Ok(None)
    }
}

struct Node {
    engine_id: String,
    _engine: Arc<Engine>,
    store: Store,
    ledger: Ledger,
    handle: ReplicaHandle,
    transport: Arc<Loop>,
    clock_ms: Arc<AtomicU64>,
    _dir: tempfile::TempDir,
}

impl Node {
    async fn new(engine_id: &str, switch: &Arc<Switch>, start_ms: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let store = Store::open(&dir.path().join("tasks.sqlite"))
            .await
            .unwrap()
            .with_hlc_origin(engine_id);
        let handle = tasks::attach_replica(&engine, &store).await.unwrap();
        let transport = Loop::new(engine_id, switch);
        engine.register_transport(transport.clone());

        let clock_ms = Arc::new(AtomicU64::new(start_ms));
        let clk = clock_ms.clone();
        let mut ledger = Ledger::new(
            store.clone(),
            TasksConfig::default(),
            Arc::new(NoopThread),
            Arc::new(move || clk.load(Ordering::SeqCst)),
            engine_id.to_owned(),
        );
        ledger.homed = true;
        ledger.synced = Arc::new(|| true);
        ledger.lease = Arc::new(|| false);

        Self {
            engine_id: engine_id.to_owned(),
            _engine: engine,
            store,
            ledger,
            handle,
            transport,
            clock_ms,
            _dir: dir,
        }
    }

    fn set_time(&self, ms: u64) {
        self.clock_ms.store(ms, Ordering::SeqCst);
    }

    async fn flush(&self) {
        self.handle.flush().await.unwrap();
    }

    async fn state_hlc(&self, id: &TaskId) -> Option<Hlc> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(self._dir.path().join("replica.sqlite")),
            )
            .await
            .unwrap();
        let text: Option<String> = sqlx::query_scalar(
            "SELECT hlc FROM col_clock WHERE table_name = 'tasks' AND pk = ? AND column_name = 'state'",
        )
        .bind(&id.0)
        .fetch_optional(&pool)
        .await
        .unwrap();
        text.as_deref().and_then(Hlc::parse)
    }
}

fn base_time_ms() -> u64 {
    // Keep synthetic timestamps within `replica::MAX_SKEW` of wall clock.
    platform::time::now_ms().saturating_sub(60_000)
}

fn new_task(title: &str, owner: Owner) -> TaskCreate {
    TaskCreate {
        title: title.to_owned(),
        brief: "two-node sync test".to_owned(),
        owner,
        state: TaskState::Todo,
        reviewer: None,
        parent: None,
        project: None,
        where_: None,
        harness: None,
        external: vec![],
        done_when: None,
        attachments: vec![],
        priority: None,
        blockers: vec![],
        accent: None,
        why: None,
        item: None,
        graph: None,
        params: Default::default(),
        assign: Default::default(),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct BoardRow {
    id: String,
    title: String,
    owner: String,
    state: String,
    home: Option<String>,
}

async fn board_rows(store: &Store) -> Vec<BoardRow> {
    sqlx::query("SELECT id, title, owner, state, home FROM tasks ORDER BY id")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .into_iter()
        .map(|r| BoardRow {
            id: r.get(0),
            title: r.get(1),
            owner: r.get(2),
            state: r.get(3),
            home: r.get(4),
        })
        .collect()
}

async fn row_counts(store: &Store) -> (i64, i64) {
    let row = sqlx::query("SELECT COUNT(*), COUNT(DISTINCT id) FROM tasks")
        .fetch_one(store.pool())
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

async fn wait_for<F, Fut>(label: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if cond().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for: {label}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Cases (a), (b), (c):
/// - create on A replicates to B with identical id, owner, state and home;
/// - move on B replicates back to A;
/// - B is refused checkout of a task homed on A with the specific home error.
#[tokio::test]
async fn create_move_and_home_checkout_refusal() {
    let t0 = base_time_ms();
    let switch = Arc::new(Switch::default());
    let a = Node::new("engine-a", &switch, t0).await;
    let mut b = Node::new("engine-b", &switch, t0).await;
    b.ledger
        .names
        .insert(a.engine_id.clone(), "node-a".to_owned());
    link(&switch, &a.transport, &b.transport, true);

    // (a) Create a task on A -> appears on B with the same id, owner, and state.
    let created = a
        .ledger
        .create(
            new_task("replicated task", Owner::Agent("ops".into())),
            "user",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap();
    a.flush().await;

    wait_for("task appears on B", || async {
        b.store.get(&created.id).await.unwrap().is_some()
    })
    .await;
    let on_b = b.store.get(&created.id).await.unwrap().unwrap();
    assert_eq!(on_b.id, created.id);
    assert_eq!(on_b.owner, Owner::Agent("ops".into()));
    assert_eq!(on_b.state, TaskState::Todo);
    assert_eq!(on_b.home.as_deref(), Some("engine-a"));

    // (b) Move that task on B -> A sees the new state.
    b.set_time(t0 + 1_000);
    b.ledger
        .move_to(
            &created.id,
            TaskState::Backlog,
            None,
            None,
            None,
            "user",
            None,
        )
        .await
        .unwrap();
    b.flush().await;

    wait_for("A sees B's move to backlog", || async {
        a.store
            .get(&created.id)
            .await
            .unwrap()
            .is_some_and(|t| t.state == TaskState::Backlog)
    })
    .await;

    // Move back to todo so checkout is state-eligible, then test home refusal.
    b.set_time(t0 + 2_000);
    b.ledger
        .move_to(&created.id, TaskState::Todo, None, None, None, "user", None)
        .await
        .unwrap();
    b.flush().await;
    wait_for("A sees B's move back to todo", || async {
        a.store
            .get(&created.id)
            .await
            .unwrap()
            .is_some_and(|t| t.state == TaskState::Todo)
    })
    .await;

    // (c) B is refused a checkout of a task homed on A.
    let err = b
        .ledger
        .checkout(&created.id, "sess-b", "agent:ops")
        .await
        .unwrap_err();
    let short_id = &created.id.0[..8];
    assert_eq!(
        err,
        format!("task {short_id} lives on node-a — move it here first"),
        "unexpected checkout refusal: {err}"
    );

    // Home node A can check out the same task.
    a.set_time(t0 + 3_000);
    let checked = a
        .ledger
        .checkout(&created.id, "sess-a", "agent:ops")
        .await
        .unwrap();
    assert_eq!(checked.state, TaskState::Doing);
}

/// Case (d): partition, perform divergent moves and creates on both sides,
/// reconnect, and verify identical board rows with zero duplicates.
#[tokio::test]
async fn partition_divergent_moves_converge_without_duplicates() {
    let t0 = base_time_ms();
    let switch = Arc::new(Switch::default());
    let mut a = Node::new("engine-a", &switch, t0).await;
    let mut b = Node::new("engine-b", &switch, t0).await;
    link(&switch, &a.transport, &b.transport, true);

    let t1 = a
        .ledger
        .create(
            new_task("shared one", Owner::Agent("ops".into())),
            "user",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap();
    let t2 = a
        .ledger
        .create(
            new_task("shared two", Owner::User),
            "user",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap();
    a.flush().await;

    wait_for("initial tasks synced to B", || async {
        board_rows(&b.store).await == board_rows(&a.store).await
            && board_rows(&b.store).await.len() == 2
    })
    .await;

    // Partition the two nodes.
    link(&switch, &a.transport, &b.transport, false);
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Divergent moves and creates on A.
    a.set_time(t0 + 1_000);
    a.ledger
        .update(
            &t1.id,
            TaskPatch {
                state: Some(TaskState::Blocked),
                blockers: Some(vec!["person:alice".into()]),
                ..Default::default()
            },
            "user",
            None,
        )
        .await
        .unwrap();
    a.ledger
        .update(
            &t2.id,
            TaskPatch {
                title: Some("shared two (renamed on A)".into()),
                ..Default::default()
            },
            "user",
            None,
        )
        .await
        .unwrap();
    let t3 = a
        .ledger
        .create(
            new_task("created on A", Owner::User),
            "user",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap();
    a.flush().await;

    // Divergent moves and creates on B (with later timestamp on t1).
    b.set_time(t0 + 3_000);
    b.ledger
        .move_to(&t1.id, TaskState::Review, None, None, None, "user", None)
        .await
        .unwrap();
    b.ledger
        .move_to(&t2.id, TaskState::Backlog, None, None, None, "user", None)
        .await
        .unwrap();
    let t4 = b
        .ledger
        .create(
            new_task("created on B", Owner::User),
            "user",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap();
    b.flush().await;

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_ne!(
        board_rows(&a.store).await,
        board_rows(&b.store).await,
        "partitioned nodes should diverge before reconnect"
    );

    // Reconnect and wait for convergence.
    link(&switch, &a.transport, &b.transport, true);
    wait_for("nodes converge after partition", || async {
        let ra = board_rows(&a.store).await;
        let rb = board_rows(&b.store).await;
        ra.len() == 4 && ra == rb
    })
    .await;

    let rows_a = board_rows(&a.store).await;
    let rows_b = board_rows(&b.store).await;
    assert_eq!(rows_a, rows_b);
    assert_eq!(row_counts(&a.store).await, (4, 4));
    assert_eq!(row_counts(&b.store).await, (4, 4));

    // Verify per-column merge results across all four tasks.
    let by_id: HashMap<&str, &BoardRow> = rows_a.iter().map(|r| (r.id.as_str(), r)).collect();
    assert_eq!(by_id[t1.id.0.as_str()].state, "review");
    assert_eq!(by_id[t2.id.0.as_str()].state, "backlog");
    assert_eq!(by_id[t2.id.0.as_str()].title, "shared two (renamed on A)");
    assert_eq!(by_id[t3.id.0.as_str()].title, "created on A");
    assert_eq!(by_id[t4.id.0.as_str()].title, "created on B");
}

/// Case (e) — `done`:
/// Partition; user marks `done` on B; home node A writes `doing` with a LATER
/// timestamp/HLC; reconnect -> both converge to `done`. Then an explicit user
/// reopen out of `done` while connected propagates to both nodes.
#[tokio::test]
async fn terminal_done_wins_over_later_concurrent_doing_and_reopen_propagates() {
    let t0 = base_time_ms();
    let switch = Arc::new(Switch::default());
    let a = Node::new("engine-a", &switch, t0).await;
    let mut b = Node::new("engine-b", &switch, t0).await;
    link(&switch, &a.transport, &b.transport, true);

    let task = a
        .ledger
        .create(
            new_task("close vs doing", Owner::Agent("ops".into())),
            "user",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap();
    a.flush().await;

    wait_for("task synced to B", || async {
        b.store.get(&task.id).await.unwrap().is_some()
    })
    .await;

    // Partition.
    link(&switch, &a.transport, &b.transport, false);
    tokio::time::sleep(Duration::from_millis(50)).await;

    // B marks task `done` at t0 + 1s.
    b.set_time(t0 + 1_000);
    b.ledger
        .move_to(&task.id, TaskState::Done, None, None, None, "user", None)
        .await
        .unwrap();
    b.flush().await;

    // Home node A writes `doing` at t0 + 5s (strictly LATER timestamp/HLC).
    a.set_time(t0 + 5_000);
    a.ledger
        .checkout(&task.id, "sess-a", "agent:ops")
        .await
        .unwrap();
    a.flush().await;

    let hlc_a = a.state_hlc(&task.id).await.expect("A state clock");
    let hlc_b = b.state_hlc(&task.id).await.expect("B state clock");
    assert!(
        hlc_a > hlc_b,
        "home node A's doing HLC ({hlc_a}) must be strictly newer than B's done HLC ({hlc_b})"
    );

    // Reconnect: terminal `done` wins over concurrent later `doing`.
    link(&switch, &a.transport, &b.transport, true);
    wait_for("both converge to done", || async {
        let sa = a.store.get(&task.id).await.unwrap().map(|t| t.state);
        let sb = b.store.get(&task.id).await.unwrap().map(|t| t.state);
        sa == Some(TaskState::Done) && sb == Some(TaskState::Done)
    })
    .await;

    assert_eq!(a.state_hlc(&task.id).await, Some(hlc_b.clone()));
    assert_eq!(b.state_hlc(&task.id).await, Some(hlc_b));

    // Explicit reopen while connected: user moves `done -> todo` on B.
    b.set_time(t0 + 10_000);
    b.ledger
        .move_to(&task.id, TaskState::Todo, None, None, None, "user", None)
        .await
        .unwrap();
    b.flush().await;

    wait_for("explicit reopen propagates to A", || async {
        let sa = a.store.get(&task.id).await.unwrap().map(|t| t.state);
        let sb = b.store.get(&task.id).await.unwrap().map(|t| t.state);
        sa == Some(TaskState::Todo) && sb == Some(TaskState::Todo)
    })
    .await;
    assert_eq!(board_rows(&a.store).await, board_rows(&b.store).await);
}

/// Case (e) — `cancelled`:
/// Partition; user marks `cancelled` on B; home node A writes `doing` with a
/// LATER timestamp/HLC; reconnect -> both converge to `cancelled`. Then an
/// explicit reopen on A propagates to B, and a second partitioned close beats
/// a subsequent concurrent `doing`.
#[tokio::test]
async fn terminal_cancelled_wins_over_later_concurrent_doing_and_reopen_propagates() {
    let t0 = base_time_ms();
    let switch = Arc::new(Switch::default());
    let mut a = Node::new("engine-a", &switch, t0).await;
    let mut b = Node::new("engine-b", &switch, t0).await;
    link(&switch, &a.transport, &b.transport, true);

    let task = a
        .ledger
        .create(
            new_task("cancel vs doing", Owner::Agent("ops".into())),
            "user",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap();
    a.flush().await;

    wait_for("task synced to B", || async {
        b.store.get(&task.id).await.unwrap().is_some()
    })
    .await;

    // Partition.
    link(&switch, &a.transport, &b.transport, false);
    tokio::time::sleep(Duration::from_millis(50)).await;

    // B marks task `cancelled` at t0 + 1s.
    b.set_time(t0 + 1_000);
    b.ledger
        .move_to(
            &task.id,
            TaskState::Cancelled,
            None,
            None,
            None,
            "user",
            None,
        )
        .await
        .unwrap();
    b.flush().await;

    // Home node A writes `doing` at t0 + 5s (strictly LATER timestamp/HLC).
    a.set_time(t0 + 5_000);
    a.ledger
        .checkout(&task.id, "sess-a", "agent:ops")
        .await
        .unwrap();
    a.flush().await;

    let hlc_a = a.state_hlc(&task.id).await.expect("A state clock");
    let hlc_b = b.state_hlc(&task.id).await.expect("B state clock");
    assert!(
        hlc_a > hlc_b,
        "home node A's doing HLC ({hlc_a}) must be strictly newer than B's cancelled HLC ({hlc_b})"
    );

    // Reconnect: terminal `cancelled` wins over concurrent later `doing`.
    link(&switch, &a.transport, &b.transport, true);
    wait_for("both converge to cancelled", || async {
        let sa = a.store.get(&task.id).await.unwrap().map(|t| t.state);
        let sb = b.store.get(&task.id).await.unwrap().map(|t| t.state);
        sa == Some(TaskState::Cancelled) && sb == Some(TaskState::Cancelled)
    })
    .await;

    // Explicit reopen on home node A while connected propagates to B.
    a.set_time(t0 + 10_000);
    a.ledger
        .move_to(&task.id, TaskState::Todo, None, None, None, "user", None)
        .await
        .unwrap();
    a.flush().await;

    wait_for("explicit reopen from A propagates to B", || async {
        let sa = a.store.get(&task.id).await.unwrap().map(|t| t.state);
        let sb = b.store.get(&task.id).await.unwrap().map(|t| t.state);
        sa == Some(TaskState::Todo) && sb == Some(TaskState::Todo)
    })
    .await;

    // A second cycle after reopen: partition again, close on B, newer `doing` on A -> `done` wins.
    link(&switch, &a.transport, &b.transport, false);
    tokio::time::sleep(Duration::from_millis(50)).await;

    b.set_time(t0 + 12_000);
    b.ledger
        .move_to(&task.id, TaskState::Done, None, None, None, "user", None)
        .await
        .unwrap();
    b.flush().await;

    a.set_time(t0 + 16_000);
    a.ledger
        .checkout(&task.id, "sess-a-2", "agent:ops")
        .await
        .unwrap();
    a.flush().await;

    link(&switch, &a.transport, &b.transport, true);
    wait_for("second close beats later concurrent doing", || async {
        let sa = a.store.get(&task.id).await.unwrap().map(|t| t.state);
        let sb = b.store.get(&task.id).await.unwrap().map(|t| t.state);
        sa == Some(TaskState::Done) && sb == Some(TaskState::Done)
    })
    .await;
    assert_eq!(board_rows(&a.store).await, board_rows(&b.store).await);
}

#[derive(Debug, PartialEq, Eq)]
struct RawEventRow {
    id: String,
    hlc: String,
    origin: Option<String>,
    at_ms: i64,
    actor: String,
    field: String,
    before: Option<String>,
    after: Option<String>,
}

async fn raw_task_events(store: &Store, task: &TaskId) -> Vec<RawEventRow> {
    sqlx::query(
        "SELECT id, hlc, origin, at_ms, actor, field, before, after \
         FROM task_events WHERE task = ? ORDER BY hlc ASC, id ASC",
    )
    .bind(&task.0)
    .fetch_all(store.pool())
    .await
    .unwrap()
    .into_iter()
    .map(|r| RawEventRow {
        id: r.get(0),
        hlc: r.get(1),
        origin: r.get(2),
        at_ms: r.get(3),
        actor: r.get(4),
        field: r.get(5),
        before: r.get(6),
        after: r.get(7),
    })
    .collect()
}

async fn event_row_counts(store: &Store, task: &TaskId) -> (i64, i64) {
    let row = sqlx::query("SELECT COUNT(*), COUNT(DISTINCT id) FROM task_events WHERE task = ?")
        .bind(&task.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

/// `task_events` written on node A replicate to node B in HLC order with their
/// original actors preserved; interleaved writes across a partition converge
/// to the exact same ordered history on both nodes with zero duplicates, and
/// node B's local activity tail sees peer-arrived events once.
#[tokio::test]
async fn task_events_replicate_in_hlc_order_preserving_actors_across_partition() {
    let t0 = base_time_ms();
    let switch = Arc::new(Switch::default());
    let mut a = Node::new("engine-a", &switch, t0).await;
    let b = Node::new("engine-b", &switch, t0).await;
    link(&switch, &a.transport, &b.transport, true);

    // Initialize B's activity cursor before any events arrive so peer events are tailed.
    assert!(
        tasks::activity::tail_once(b.store.pool())
            .await
            .unwrap()
            .is_empty()
    );

    // Node A creates a task, posts a comment, and moves its state under `agent:alice`.
    let task = a
        .ledger
        .create(
            new_task("replicated thread history", Owner::User),
            "agent:alice",
            Some("sess-a-1"),
            WakeReason::Assigned,
        )
        .await
        .unwrap();
    a.set_time(t0 + 1_000);
    a.ledger
        .comment(
            &task.id,
            "alpha initial comment",
            false,
            "agent:alice",
            Some("sess-a-1"),
        )
        .await
        .unwrap();
    a.set_time(t0 + 2_000);
    a.ledger
        .move_to(
            &task.id,
            TaskState::Backlog,
            None,
            None,
            None,
            "agent:alice",
            Some("sess-a-1"),
        )
        .await
        .unwrap();
    a.flush().await;

    let expected_initial = a.ledger.events(&task.id).await.unwrap();
    assert_eq!(expected_initial.len(), 3);
    wait_for("B receives A's initial events", || async {
        b.ledger.events(&task.id).await.unwrap().len() == expected_initial.len()
    })
    .await;

    assert_eq!(b.ledger.events(&task.id).await.unwrap(), expected_initial);
    let initial_raw_b = raw_task_events(&b.store, &task.id).await;
    assert_eq!(raw_task_events(&a.store, &task.id).await, initial_raw_b);
    for row in &initial_raw_b {
        assert_eq!(
            row.actor, "agent:alice",
            "actor must stay as written on A, never rewritten to receiving node"
        );
        assert_eq!(row.origin.as_deref(), Some("engine-a"));
        assert!(
            replica::Hlc::parse(&row.hlc).is_some(),
            "hlc must parse: {}",
            row.hlc
        );
    }

    // B's local activity tail sees A's peer-arrived events once with original actors.
    let tailed_b = tasks::activity::tail_once(b.store.pool()).await.unwrap();
    assert_eq!(
        tailed_b
            .iter()
            .map(|e| (e.kind, e.actor.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (tasks::activity::ActivityKind::TaskCreated, "agent:alice"),
            (tasks::activity::ActivityKind::TaskCommented, "agent:alice"),
            (tasks::activity::ActivityKind::TaskMoved, "agent:alice"),
        ]
    );
    assert!(
        tasks::activity::tail_once(b.store.pool())
            .await
            .unwrap()
            .is_empty(),
        "peer-arrived events must not be tailed twice"
    );

    // Connected interleaved writes from B (`agent:bob`) and A (`agent:alice`).
    b.set_time(t0 + 3_000);
    b.ledger
        .comment(
            &task.id,
            "beta connected reply",
            false,
            "agent:bob",
            Some("sess-b-1"),
        )
        .await
        .unwrap();
    b.flush().await;
    wait_for("A receives B's connected comment", || async {
        a.ledger.events(&task.id).await.unwrap().len() == 4
    })
    .await;

    a.set_time(t0 + 4_000);
    a.ledger
        .move_to(
            &task.id,
            TaskState::Todo,
            None,
            None,
            None,
            "agent:alice",
            Some("sess-a-2"),
        )
        .await
        .unwrap();
    a.flush().await;
    wait_for("B receives A's connected move", || async {
        b.ledger.events(&task.id).await.unwrap().len() == 5
    })
    .await;
    // Drain B's cursor before the partition so we can check post-partition peer tailing too.
    let _ = tasks::activity::tail_once(b.store.pool()).await.unwrap();

    // Partition and write interleaved events on both nodes at distinct set_time values.
    link(&switch, &a.transport, &b.transport, false);
    tokio::time::sleep(Duration::from_millis(50)).await;

    a.set_time(t0 + 5_000);
    a.ledger
        .comment(
            &task.id,
            "partition A early",
            false,
            "agent:alice",
            Some("sess-a-3"),
        )
        .await
        .unwrap();

    b.set_time(t0 + 6_000);
    b.ledger
        .comment(
            &task.id,
            "partition B middle",
            false,
            "agent:bob",
            Some("sess-b-2"),
        )
        .await
        .unwrap();

    a.set_time(t0 + 7_000);
    a.ledger
        .move_to(
            &task.id,
            TaskState::Backlog,
            None,
            None,
            None,
            "agent:alice",
            Some("sess-a-3"),
        )
        .await
        .unwrap();

    b.set_time(t0 + 8_000);
    b.ledger
        .comment(
            &task.id,
            "partition B late",
            false,
            "agent:bob",
            Some("sess-b-2"),
        )
        .await
        .unwrap();

    a.flush().await;
    b.flush().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_ne!(
        a.ledger.events(&task.id).await.unwrap(),
        b.ledger.events(&task.id).await.unwrap(),
        "partitioned nodes should hold divergent event logs before reconnect"
    );

    // Reconnect and verify identical HLC-ordered event logs with zero duplicates.
    link(&switch, &a.transport, &b.transport, true);
    wait_for("both nodes converge to all 9 events", || async {
        let ea = raw_task_events(&a.store, &task.id).await;
        let eb = raw_task_events(&b.store, &task.id).await;
        ea.len() == 9 && ea == eb
    })
    .await;

    let raw_a = raw_task_events(&a.store, &task.id).await;
    let raw_b = raw_task_events(&b.store, &task.id).await;
    assert_eq!(raw_a, raw_b);
    assert_eq!(event_row_counts(&a.store, &task.id).await, (9, 9));
    assert_eq!(event_row_counts(&b.store, &task.id).await, (9, 9));

    // Strictly ascending HLC order across the entire history.
    for pair in raw_a.windows(2) {
        assert!(
            pair[0].hlc < pair[1].hlc,
            "events must be in strictly ascending HLC order: {} vs {}",
            pair[0].hlc,
            pair[1].hlc
        );
    }

    // Both `Ledger::events` and `Ledger::events_visible` (`task_events` tool) agree.
    let events_a = a.ledger.events(&task.id).await.unwrap();
    let events_b = b.ledger.events(&task.id).await.unwrap();
    assert_eq!(events_a, events_b);

    let query = tasks::ledger::TaskEventsQuery {
        task: Some(task.id.clone()),
        project: None,
        since_ms: None,
        kinds: None,
        limit: 100,
    };
    let page_a = a.ledger.events_visible(&query, "user").await.unwrap();
    let page_b = b.ledger.events_visible(&query, "user").await.unwrap();
    assert_eq!(page_a.events.len(), 9);
    assert_eq!(page_b.events.len(), 9);
    fn summary(rows: &[tasks::ledger::TaskEventRow]) -> Vec<(u64, &str, &str, &str)> {
        rows.iter()
            .map(|r| (r.at_ms, r.actor.as_str(), r.kind.as_str(), r.text.as_str()))
            .collect()
    }
    assert_eq!(summary(&page_a.events), summary(&page_b.events));

    // Check exact interleaved order and preserved actors for the 4 partitioned events.
    let tail_four: Vec<(&str, &str, Option<&str>, Option<&str>)> = raw_b[5..]
        .iter()
        .map(|r| {
            (
                r.actor.as_str(),
                r.field.as_str(),
                r.after.as_deref(),
                r.origin.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        tail_four,
        vec![
            (
                "agent:alice",
                "comment",
                Some("partition A early"),
                Some("engine-a")
            ),
            (
                "agent:bob",
                "comment",
                Some("partition B middle"),
                Some("engine-b")
            ),
            ("agent:alice", "state", Some("backlog"), Some("engine-a")),
            (
                "agent:bob",
                "comment",
                Some("partition B late"),
                Some("engine-b")
            ),
        ]
    );

    // After partition heal, B's local activity tail sees A's late-arriving events once.
    let healed_tail = tasks::activity::tail_once(b.store.pool()).await.unwrap();
    let alice_healed: Vec<_> = healed_tail
        .iter()
        .filter(|e| e.actor == "agent:alice")
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        alice_healed,
        vec![
            tasks::activity::ActivityKind::TaskCommented,
            tasks::activity::ActivityKind::TaskMoved,
        ]
    );
    assert!(
        tasks::activity::tail_once(b.store.pool())
            .await
            .unwrap()
            .is_empty()
    );
}

/// Two partitioned replicas creating Upkeep (and tasks in Upkeep) for the same
/// project — including a non-ASCII UTF-8 project — converge to ONE Upkeep item
/// after sync, with tasks from both peers attached.
#[tokio::test]
async fn two_replicas_creating_upkeep_converge_to_one() {
    use tasks::types::{ItemFilter, ItemId};

    let t0 = base_time_ms();
    let switch = Arc::new(Switch::default());
    let a = Node::new("engine-a", &switch, t0).await;
    let b = Node::new("engine-b", &switch, t0).await;
    // Start partitioned: neither node has seen the other.
    link(&switch, &a.transport, &b.transport, false);

    let proj = "プロジェクト-α";
    let mut ta_in = new_task("upkeep task from A", Owner::User);
    ta_in.project = Some(proj.to_owned());
    ta_in.item = Some("Upkeep".to_owned());
    let ta = a
        .ledger
        .create(ta_in, "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    a.flush().await;

    b.set_time(t0 + 1_000);
    let mut tb_in = new_task("upkeep task from B", Owner::User);
    tb_in.project = Some(format!("  {proj}  "));
    tb_in.item = Some("upkeep".to_owned());
    let tb = b
        .ledger
        .create(tb_in, "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    b.flush().await;

    let expected_id = ItemId::upkeep_for(Some(proj));
    assert_eq!(ta.item.as_ref(), Some(&expected_id));
    assert_eq!(tb.item.as_ref(), Some(&expected_id));

    // Reconnect and wait for both nodes to hold both tasks under one Upkeep item.
    link(&switch, &a.transport, &b.transport, true);
    wait_for(
        "both replicas see both tasks in converged Upkeep",
        || async {
            let a_ok = a
                .ledger
                .get_item(&expected_id)
                .await
                .is_ok_and(|it| it.tasks.len() == 2);
            let b_ok = b
                .ledger
                .get_item(&expected_id)
                .await
                .is_ok_and(|it| it.tasks.len() == 2);
            a_ok && b_ok
        },
    )
    .await;

    let filter = ItemFilter {
        project: Some(proj.to_owned()),
        ..Default::default()
    };
    let items_a = a.ledger.list_items(&filter).await.unwrap();
    let items_b = b.ledger.list_items(&filter).await.unwrap();
    assert_eq!(
        items_a.iter().filter(|i| i.is_upkeep).count(),
        1,
        "node A must have exactly one Upkeep item: {items_a:?}"
    );
    assert_eq!(
        items_b.iter().filter(|i| i.is_upkeep).count(),
        1,
        "node B must have exactly one Upkeep item: {items_b:?}"
    );
    assert_eq!(items_a[0].id, expected_id);
    assert_eq!(items_b[0].id, expected_id);

    let a_task_ids: Vec<&TaskId> = items_a[0].tasks.iter().map(|t| &t.id).collect();
    let b_task_ids: Vec<&TaskId> = items_b[0].tasks.iter().map(|t| &t.id).collect();
    assert!(a_task_ids.contains(&&ta.id) && a_task_ids.contains(&&tb.id));
    assert!(b_task_ids.contains(&&ta.id) && b_task_ids.contains(&&tb.id));
}

/// Legacy pre-fix scenario: two partitioned replicas each created a DIFFERENT
/// random-id `is_upkeep = 1` row for the same project before upgrading, each
/// with a task pointing to its own Upkeep id. After sync, replica merge must
/// converge both nodes to ONE Upkeep row (the oldest) with BOTH tasks re-pointed.
#[tokio::test]
async fn two_replicas_legacy_random_upkeep_rows_converge_and_repoint_tasks() {
    use tasks::store::StoredItem;
    use tasks::types::{ItemFilter, ItemId};

    let t0 = base_time_ms();
    let switch = Arc::new(Switch::default());
    let a = Node::new("engine-a", &switch, t0).await;
    let b = Node::new("engine-b", &switch, t0).await;
    link(&switch, &a.transport, &b.transport, false);

    let proj = "legacy-sync";
    // Simulate pre-fix random-id Upkeep created on A (older) and on B (newer).
    let legacy_a_id = ItemId::new();
    let legacy_b_id = ItemId::new();
    assert_ne!(legacy_a_id, legacy_b_id);

    a.store
        .put_item(&StoredItem {
            id: legacy_a_id.clone(),
            key: None,
            project: Some(proj.to_owned()),
            name: tasks::items::UPKEEP_NAME.to_owned(),
            outcome: tasks::items::UPKEEP_OUTCOME.to_owned(),
            owner: Owner::User,
            is_upkeep: true,
            task_order: Vec::new(),
            created_ms: t0,
            closed_ms: None,
            updated_ms: t0,
        })
        .await
        .unwrap();
    let mut ta_in = new_task("legacy task on A", Owner::User);
    ta_in.project = Some(proj.to_owned());
    ta_in.item = Some(legacy_a_id.0.clone());
    let ta = a
        .ledger
        .create(ta_in, "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    a.flush().await;

    b.set_time(t0 + 1_000);
    b.store
        .put_item(&StoredItem {
            id: legacy_b_id.clone(),
            key: None,
            project: Some(proj.to_owned()),
            name: tasks::items::UPKEEP_NAME.to_owned(),
            outcome: tasks::items::UPKEEP_OUTCOME.to_owned(),
            owner: Owner::User,
            is_upkeep: true,
            task_order: Vec::new(),
            created_ms: t0 + 1_000,
            closed_ms: None,
            updated_ms: t0 + 1_000,
        })
        .await
        .unwrap();
    let mut tb_in = new_task("legacy task on B", Owner::User);
    tb_in.project = Some(proj.to_owned());
    tb_in.item = Some(legacy_b_id.0.clone());
    let tb = b
        .ledger
        .create(tb_in, "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    b.flush().await;

    // Reconnect: replica merge + watch_upkeep_dedup collapses legacy_b_id into legacy_a_id.
    link(&switch, &a.transport, &b.transport, true);
    let filter = ItemFilter {
        project: Some(proj.to_owned()),
        ..Default::default()
    };
    wait_for(
        "both replicas converge legacy random Upkeeps to one with both tasks",
        || async {
            let ia = a.ledger.list_items(&filter).await.unwrap();
            let ib = b.ledger.list_items(&filter).await.unwrap();
            let ua: Vec<_> = ia.iter().filter(|i| i.is_upkeep).collect();
            let ub: Vec<_> = ib.iter().filter(|i| i.is_upkeep).collect();
            ua.len() == 1
                && ub.len() == 1
                && ua[0].id == legacy_a_id
                && ub[0].id == legacy_a_id
                && ua[0].tasks.len() == 2
                && ub[0].tasks.len() == 2
        },
    )
    .await;

    // Both tasks resolve to the surviving oldest Upkeep id on both peers.
    for store in [&a.store, &b.store] {
        let ga = store.get(&ta.id).await.unwrap().unwrap();
        let gb = store.get(&tb.id).await.unwrap().unwrap();
        assert_eq!(ga.item.as_ref(), Some(&legacy_a_id));
        assert_eq!(gb.item.as_ref(), Some(&legacy_a_id));
        assert!(store.get_item(&legacy_b_id).await.unwrap().is_none());
    }
}

/// B1 + B2 two-node convergence regression:
/// Peer A upgrades from a pre-0017 DB (with replica triggers already installed)
/// holding an OLDER legacy random-id Upkeep `L` and a NEWER canonical Upkeep
/// `C = ItemId::upkeep_for(project)` (each with a task), going through
/// `Store::open`. Peer B has already run `dedup_upkeep_items` on the same pair.
///
/// After sync, both peers must converge on `C` alive with both tasks pointing
/// to `C`, and a SECOND dedup + flush/sync round must be completely quiet (no
/// new batches, unchanged `col_clock` and row HLCs).
#[tokio::test]
async fn two_replicas_open_upgrade_and_replica_dedup_converge_and_quiesce() {
    use tasks::store::StoredItem;
    use tasks::types::ItemId;

    let t0 = base_time_ms();
    let switch = Arc::new(Switch::default());
    let proj = "upgrade-sync-b1";

    let legacy_id = ItemId::new();
    let canon_id = ItemId::upkeep_for(Some(proj));
    assert_ne!(legacy_id, canon_id);

    let t_legacy = TaskId::new();
    let t_canon = TaskId::new();

    // --- Peer A pre-upgrade state (migrations 1..=16 + replica triggers installed) ---
    let dir_a = tempfile::tempdir().unwrap();
    let tasks_a_path = dir_a.path().join("tasks.sqlite");
    let replica_a_path = dir_a.path().join("replica.sqlite");
    {
        let raw_pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&tasks_a_path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS _sqlx_migrations (
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
            )",
        )
        .execute(&raw_pool)
        .await
        .unwrap();
        let migrator = sqlx::migrate!("./migrations");
        for m in migrator.iter().filter(|m| m.version < 17) {
            sqlx::raw_sql(m.sql.clone())
                .execute(&raw_pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
                 VALUES (?, ?, 1, ?, 0)",
            )
            .bind(m.version)
            .bind(&*m.description)
            .bind(&*m.checksum)
            .execute(&raw_pool)
            .await
            .unwrap();
        }

        // Attach replica BEFORE upgrade so `_replica_ad_items` / `_replica_au_tasks`
        // triggers exist in Peer A's DB when `Store::open` upgrades it.
        // Only tables that existed before migration 17 are present here (e.g.
        // `graph_versions` is introduced in migration 18).
        const PRE_V17_REPLICATED_TABLES: &[&str] = &[
            "tasks",
            "wakes",
            "answered",
            "packets",
            "task_events",
            "items",
            "item_events",
        ];
        let engine_pre = Engine::open(&replica_a_path).await.unwrap();
        let handle_pre = engine_pre
            .attach(&raw_pool, PRE_V17_REPLICATED_TABLES)
            .await
            .unwrap();

        let hlc_legacy = Hlc {
            wall_ms: t0,
            counter: 0,
            origin: PeerId("engine-a".into()),
        }
        .to_text();
        let hlc_canon = Hlc {
            wall_ms: t0 + 1_000,
            counter: 0,
            origin: PeerId("engine-b".into()),
        }
        .to_text();

        for (id, created_ms, order_json, hlc_val) in [
            (
                &legacy_id.0,
                t0 as i64,
                serde_json::to_string(&vec![&t_legacy]).unwrap(),
                &hlc_legacy,
            ),
            (
                &canon_id.0,
                (t0 + 1_000) as i64,
                serde_json::to_string(&vec![&t_canon]).unwrap(),
                &hlc_canon,
            ),
        ] {
            sqlx::query(
                "INSERT INTO items (id, project, name, outcome, owner, is_upkeep, task_order_json, \
                 created_ms, closed_ms, updated_ms, hlc) \
                 VALUES (?1, ?2, 'Upkeep', '', 'user', 1, ?3, ?4, NULL, ?4, ?5)",
            )
            .bind(id)
            .bind(proj)
            .bind(order_json)
            .bind(created_ms)
            .bind(hlc_val)
            .execute(&raw_pool)
            .await
            .unwrap();
        }
        for (tid, item_id, hlc_val) in [
            (&t_legacy.0, &legacy_id.0, &hlc_legacy),
            (&t_canon.0, &canon_id.0, &hlc_canon),
        ] {
            sqlx::query(
                "INSERT INTO tasks (id, title, brief, owner, state, blockers_json, project, \
                 external_json, created_by, created_ms, updated_ms, item, hlc) \
                 VALUES (?1, 'upkeep task', '', 'user', 'todo', '[]', ?2, '[]', 'user', ?3, ?3, ?4, ?5)",
            )
            .bind(tid)
            .bind(proj)
            .bind(t0 as i64)
            .bind(item_id)
            .bind(hlc_val)
            .execute(&raw_pool)
            .await
            .unwrap();
        }

        // Capture baseline pre-upgrade rows so `_replica_log` is clean prior to upgrade.
        handle_pre.flush().await.unwrap();
        drop(handle_pre);
        drop(engine_pre);
        raw_pool.close().await;
    }

    // --- Peer B: upgraded node that has already run `dedup_upkeep_items` ---
    let b = Node::new("engine-b", &switch, t0).await;
    for (id, created_ms, order) in [
        (&legacy_id, t0, vec![t_legacy.clone()]),
        (&canon_id, t0 + 1_000, vec![t_canon.clone()]),
    ] {
        b.store
            .put_item(&StoredItem {
                id: id.clone(),
                key: None,
                project: Some(proj.to_owned()),
                name: tasks::items::UPKEEP_NAME.to_owned(),
                outcome: tasks::items::UPKEEP_OUTCOME.to_owned(),
                owner: Owner::User,
                is_upkeep: true,
                task_order: order,
                created_ms,
                closed_ms: None,
                updated_ms: created_ms,
            })
            .await
            .unwrap();
    }
    for (tid, item_id, ts) in [
        (&t_legacy, &legacy_id, t0),
        (&t_canon, &canon_id, t0 + 1_000),
    ] {
        sqlx::query(
            "INSERT INTO tasks (id, title, brief, owner, state, blockers_json, project, \
             external_json, created_by, created_ms, updated_ms, item, hlc) \
             VALUES (?1, 'upkeep task', '', 'user', 'todo', '[]', ?2, '[]', 'user', ?3, ?3, ?4, ?5)",
        )
        .bind(&tid.0)
        .bind(proj)
        .bind(ts as i64)
        .bind(&item_id.0)
        .bind(
            Hlc {
                wall_ms: ts,
                counter: 0,
                origin: PeerId("engine-b".into()),
            }
            .to_text(),
        )
        .execute(b.store.pool())
        .await
        .unwrap();
    }
    // `attach_replica` spawned a background `watch_upkeep_dedup` whose first
    // `run_once` races with the inserts above; whichever of it and this explicit
    // call wins `BEGIN IMMEDIATE` does the collapse and the other returns 0. So
    // the return value is not the contract: poll the observable state instead
    // (L gone, C alive, both tasks on C, redirect row L -> C present).
    b.store.dedup_upkeep_items(t0 + 2_000).await.unwrap();
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let l_gone = b.store.get_item(&legacy_id).await.unwrap().is_none();
            let c_alive = b.store.get_item(&canon_id).await.unwrap().is_some();
            let t1 = b.store.get(&t_legacy).await.unwrap().and_then(|t| t.item);
            let t2 = b.store.get(&t_canon).await.unwrap().and_then(|t| t.item);
            let redirect: Option<String> =
                sqlx::query_scalar("SELECT new_id FROM upkeep_redirects WHERE old_id = ?1")
                    .bind(&legacy_id.0)
                    .fetch_optional(b.store.pool())
                    .await
                    .unwrap();
            let done = l_gone
                && c_alive
                && t1.as_ref() == Some(&canon_id)
                && t2.as_ref() == Some(&canon_id)
                && redirect.as_deref() == Some(canon_id.0.as_str());
            if done {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "peer B must collapse L -> C; last state: l_gone={l_gone} c_alive={c_alive} \
                 t_legacy.item={t1:?} t_canon.item={t2:?} redirect(L)={redirect:?}"
            );
            // Re-drive the upkeep in case the watcher raced a half-inserted state.
            b.store.dedup_upkeep_items(t0 + 2_000).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    b.flush().await;

    // --- Peer A upgrades via `Store::open` (migration 0017 + startup dedup) ---
    let store_a = Store::open(&tasks_a_path)
        .await
        .unwrap()
        .with_hlc_origin("engine-a");
    let engine_a = Engine::open(&replica_a_path).await.unwrap();
    let handle_a = tasks::attach_replica(&engine_a, &store_a).await.unwrap();
    let transport_a = Loop::new("engine-a", &switch);
    engine_a.register_transport(transport_a.clone());
    // Flush whatever the upgrade path logged into `_replica_log`.
    handle_a.flush().await.unwrap();

    // Connect Peer A and Peer B and sync.
    link(&switch, &transport_a, &b.transport, true);
    wait_for(
        "both peers converge with C alive and both tasks on C",
        || async {
            let a_c = store_a.get_item(&canon_id).await.unwrap().is_some();
            let b_c = b.store.get_item(&canon_id).await.unwrap().is_some();
            let a_l = store_a.get_item(&legacy_id).await.unwrap().is_none();
            let b_l = b.store.get_item(&legacy_id).await.unwrap().is_none();
            let a_t1 = store_a
                .get(&t_legacy)
                .await
                .unwrap()
                .and_then(|t| t.item)
                .as_ref()
                == Some(&canon_id);
            let a_t2 = store_a
                .get(&t_canon)
                .await
                .unwrap()
                .and_then(|t| t.item)
                .as_ref()
                == Some(&canon_id);
            let b_t1 = b
                .store
                .get(&t_legacy)
                .await
                .unwrap()
                .and_then(|t| t.item)
                .as_ref()
                == Some(&canon_id);
            let b_t2 = b
                .store
                .get(&t_canon)
                .await
                .unwrap()
                .and_then(|t| t.item)
                .as_ref()
                == Some(&canon_id);
            a_c && b_c && a_l && b_l && a_t1 && a_t2 && b_t1 && b_t2
        },
    )
    .await;

    // Drain any remaining round-1 replication / watcher flushes, then verify state.
    let _ = handle_a.flush().await.unwrap();
    let _ = b.handle.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let _ = handle_a.flush().await.unwrap();
    let _ = b.handle.flush().await.unwrap();

    // After full sync, C must STILL be alive on both peers with both tasks on C,
    // and neither peer may have `old_id = C` or any self-redirect.
    for (label, store) in [("peer A", &store_a), ("peer B", &b.store)] {
        let upkeeps: Vec<_> = store
            .list_items(Some(proj), None)
            .await
            .unwrap()
            .into_iter()
            .filter(|i| i.is_upkeep)
            .collect();
        assert_eq!(
            upkeeps.len(),
            1,
            "{label}: expected 1 upkeep, got {upkeeps:?}"
        );
        assert_eq!(upkeeps[0].id, canon_id, "{label}: C must survive");
        assert!(store.get_item(&legacy_id).await.unwrap().is_none());
        assert_eq!(
            store.get(&t_legacy).await.unwrap().unwrap().item.as_ref(),
            Some(&canon_id)
        );
        assert_eq!(
            store.get(&t_canon).await.unwrap().unwrap().item.as_ref(),
            Some(&canon_id)
        );
        let redirects: Vec<(String, String)> =
            sqlx::query_as("SELECT old_id, new_id FROM upkeep_redirects")
                .fetch_all(store.pool())
                .await
                .unwrap();
        assert_eq!(
            redirects,
            vec![(legacy_id.0.clone(), canon_id.0.clone())],
            "{label}: unexpected redirects {redirects:?}"
        );
    }

    // Snapshot col_clock + row HLCs on both peers, then run a SECOND dedup + flush
    // round and assert complete quiescence (no new batches, unchanged clocks).
    async fn snapshot_col_clock(
        replica_path: &std::path::Path,
    ) -> Vec<(String, String, String, String)> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(replica_path))
            .await
            .unwrap();
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT table_name, pk, column_name, hlc FROM col_clock \
             ORDER BY table_name, pk, column_name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        pool.close().await;
        rows
    }
    async fn snapshot_row_hlcs(
        store: &Store,
    ) -> (Vec<(String, Option<String>)>, Vec<(String, Option<String>)>) {
        let tasks_hlc: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT id, hlc FROM tasks ORDER BY id")
                .fetch_all(store.pool())
                .await
                .unwrap();
        let items_hlc: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT id, hlc FROM items ORDER BY id")
                .fetch_all(store.pool())
                .await
                .unwrap();
        (tasks_hlc, items_hlc)
    }

    let replica_b_path = b._dir.path().join("replica.sqlite");
    let cc_a_before = snapshot_col_clock(&replica_a_path).await;
    let cc_b_before = snapshot_col_clock(&replica_b_path).await;
    let hlcs_a_before = snapshot_row_hlcs(&store_a).await;
    let hlcs_b_before = snapshot_row_hlcs(&b.store).await;

    // Second round: dedup + flush on both peers must write nothing.
    assert_eq!(
        store_a.dedup_upkeep_items(t0 + 10_000).await.unwrap(),
        0,
        "peer A second dedup must be a no-op"
    );
    assert_eq!(
        b.store.dedup_upkeep_items(t0 + 10_000).await.unwrap(),
        0,
        "peer B second dedup must be a no-op"
    );
    assert!(
        handle_a.flush().await.unwrap().is_none(),
        "peer A second flush must emit no batch"
    );
    assert!(
        b.handle.flush().await.unwrap().is_none(),
        "peer B second flush must emit no batch"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        handle_a.flush().await.unwrap().is_none(),
        "peer A must remain quiet after settle"
    );
    assert!(
        b.handle.flush().await.unwrap().is_none(),
        "peer B must remain quiet after settle"
    );

    assert_eq!(
        snapshot_col_clock(&replica_a_path).await,
        cc_a_before,
        "peer A col_clock must not advance on second round"
    );
    assert_eq!(
        snapshot_col_clock(&replica_b_path).await,
        cc_b_before,
        "peer B col_clock must not advance on second round"
    );
    assert_eq!(
        snapshot_row_hlcs(&store_a).await,
        hlcs_a_before,
        "peer A row HLCs must not change on second round"
    );
    assert_eq!(
        snapshot_row_hlcs(&b.store).await,
        hlcs_b_before,
        "peer B row HLCs must not change on second round"
    );
}

/// 243 §3 Mesh check:
/// - `graph`, `stage`, `state`, and `rounds` converge across two mesh nodes;
/// - only the home engine runs mechanical actions (`recover_actions` on non-home peer queues 0);
/// - a peer lacking a custom `graph_versions` row still displays the task (`get`/`list`)
///   and refuses to act on it.
#[tokio::test]
async fn graph_stage_state_rounds_converge_home_only_actions_and_missing_version_refused() {
    use std::collections::BTreeMap;
    use tasks::graph::runner::ActionResult;
    use tasks::graph::store::GraphStore;
    use tasks::types::StageVerdict;

    let switch = Arc::new(Switch::default());
    let t0 = base_time_ms();
    let mut a = Node::new("node-a", &switch, t0).await;
    let mut b = Node::new("node-b", &switch, t0).await;
    link(&switch, &a.transport, &b.transport, true);

    // 1. Create a `software-fix` task on home node A; starts at mechanical action `prepare`.
    let mut tc = new_task("Mesh fix", Owner::User);
    tc.done_when = Some("passes gate".into());
    tc.graph = Some("software-fix".into());
    tc.params = BTreeMap::from([("repo".into(), "/tmp/mesh-repo".into())]);
    let created = a
        .ledger
        .create(tc, "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    assert_eq!(created.stage.as_deref(), Some("prepare"));
    assert_eq!(created.state, TaskState::Doing);
    assert_eq!(a.ledger.take_pending_actions().len(), 1);
    a.flush().await;

    // Wait for node B to replicate the task in `prepare` / `doing`.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(tb) = b.ledger.get(&created.id).await
            && tb.stage.as_deref() == Some("prepare")
        {
            assert_eq!(tb.graph.as_deref(), Some("software-fix@0"));
            assert_eq!(tb.state, TaskState::Doing);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for prepare sync"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Only the home engine runs actions: non-home peer B must queue 0 actions on recovery.
    assert_eq!(b.ledger.recover_actions().await.unwrap(), 0);
    assert!(b.ledger.take_pending_actions().is_empty());

    // Advance on A with a back-edge round (`gate>build` = 1) and verify convergence on B.
    let tree_dir = a._dir.path().join("trees").join(&created.id.0);
    std::fs::create_dir_all(&tree_dir).unwrap();
    let tree = tasks::types::StageTree {
        engine: "node-a".into(),
        path: tree_dir.to_string_lossy().into_owned(),
        branch: None,
        head: Some("112233".into()),
    };
    a.set_time(t0 + 2_000);
    a.ledger
        .complete_action(
            &created.id,
            "prepare",
            ActionResult {
                exit_code: Some(0),
                failed: false,
                output_tail: String::new(),
                tree: Some(tree),
                cleared_tree: false,
            },
        )
        .await
        .unwrap();
    a.set_time(t0 + 4_000);
    a.ledger
        .complete_stage_done(&created.id, None, "user", None)
        .await
        .unwrap();
    let _ = a.ledger.take_pending_actions();
    a.set_time(t0 + 6_000);
    a.ledger
        .complete_action(
            &created.id,
            "gate",
            ActionResult {
                exit_code: Some(1),
                failed: true,
                output_tail: "test failed".into(),
                tree: None,
                cleared_tree: false,
            },
        )
        .await
        .unwrap();
    a.flush().await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(tb) = b.ledger.get(&created.id).await
            && tb.stage.as_deref() == Some("build")
            && tb.rounds.get("gate>build") == Some(&1)
        {
            assert_eq!(tb.state, TaskState::Todo);
            assert!(tb.tree.is_some());
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for rounds sync"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 2. Peer without a `graph_versions` row shows the task and refuses to act on it.
    let custom_md = r#"---
title: Custom Peer Graph
status: approved
requires: [done_when]
start: review
stages:
  review:
    role: user
    verdict: true
    next:
      - { when: accept, to: end }
---
"#;
    let gstore_a = GraphStore::new(a.store.clone());
    let sha = tasks::graph::file::sha256_hex(custom_md);
    gstore_a
        .record_approval("peer-only", &sha, custom_md, "user", t0 + 8_000)
        .await
        .unwrap();
    let mut tc2 = new_task("Custom version task", Owner::User);
    tc2.done_when = Some("checked".into());
    tc2.graph = Some("peer-only".into());
    a.set_time(t0 + 9_000);
    let t2 = a
        .ledger
        .create(tc2, "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    assert_eq!(t2.graph.as_deref(), Some("peer-only@1"));
    a.flush().await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(tb) = b.ledger.get(&t2.id).await
            && tb.graph.as_deref() == Some("peer-only@1")
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for custom graph task sync"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Remove the `graph_versions` row on peer B to simulate a peer without that version row.
    sqlx::query("DELETE FROM graph_versions WHERE id = 'peer-only@1'")
        .execute(b.store.pool())
        .await
        .unwrap();

    // Peer B still shows the task cleanly...
    let shown = b.ledger.get(&t2.id).await.unwrap();
    assert_eq!(shown.graph.as_deref(), Some("peer-only@1"));
    assert_eq!(shown.stage.as_deref(), Some("review"));

    // ...and refuses to act on it!
    let err = b
        .ledger
        .submit_verdict(&t2.id, StageVerdict::Accept, None, "user", None)
        .await
        .unwrap_err();
    assert!(
        err.contains("graph version 'peer-only@1' not found"),
        "expected missing graph version refusal, got: {err}"
    );
}

#[tokio::test]
async fn concurrent_two_node_creates_converge_to_distinct_keys() {
    let switch = Arc::new(Switch::default());
    let t0 = base_time_ms();
    let a = Node::new("node-a", &switch, t0).await;
    let b = Node::new("node-b", &switch, t0 + 100).await;

    // Partitioned: both nodes create tasks in project "Theuth" concurrently while offline.
    // Creating the first task in "Theuth" auto-creates Upkeep (T-1) on each node, so the two
    // tasks on each node locally mint T-2 and T-3.
    let tc = |title: &str| {
        let mut t = new_task(title, Owner::User);
        t.project = Some("Theuth".into());
        t
    };
    a.set_time(t0 + 1_000);
    let a1 = a
        .ledger
        .create(tc("node-a first"), "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    a.set_time(t0 + 1_200);
    let a2 = a
        .ledger
        .create(tc("node-a second"), "user", None, WakeReason::Assigned)
        .await
        .unwrap();

    b.set_time(t0 + 1_100);
    let b1 = b
        .ledger
        .create(tc("node-b first"), "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    b.set_time(t0 + 1_300);
    let b2 = b
        .ledger
        .create(tc("node-b second"), "user", None, WakeReason::Assigned)
        .await
        .unwrap();

    assert_eq!(a1.key.as_deref(), Some("T-2"));
    assert_eq!(b1.key.as_deref(), Some("T-2"));
    assert_eq!(a2.key.as_deref(), Some("T-3"));
    assert_eq!(b2.key.as_deref(), Some("T-3"));

    // Heal partition and sync; reconcile_keys must converge both nodes to 4 distinct keys.
    link(&switch, &a.transport, &b.transport, true);
    a.flush().await;
    b.flush().await;

    let ids = [a1.id.clone(), a2.id.clone(), b1.id.clone(), b2.id.clone()];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let (keys_a, keys_b);
    loop {
        let mut ka = Vec::new();
        let mut kb = Vec::new();
        for id in &ids {
            if let (Ok(ta), Ok(tb)) = (a.ledger.get(id).await, b.ledger.get(id).await) {
                ka.push(ta.key);
                kb.push(tb.key);
            }
        }
        let all_present = ka.len() == 4 && kb.len() == 4 && ka.iter().all(Option::is_some);
        let distinct_a = {
            let set: std::collections::HashSet<_> = ka.iter().flatten().collect();
            set.len() == 4
        };
        if all_present && distinct_a && ka == kb {
            keys_a = ka;
            keys_b = kb;
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for distinct key convergence: a={ka:?}, b={kb:?}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_eq!(keys_a, keys_b);
    let unique: std::collections::HashSet<_> = keys_a.iter().flatten().collect();
    assert_eq!(
        unique.len(),
        4,
        "all 4 tasks must have distinct keys: {keys_a:?}"
    );

    // Every converged key resolves on both nodes.
    for (id, key) in ids.iter().zip(keys_a.iter()) {
        let k = key.as_deref().unwrap();
        assert_eq!(a.ledger.get(&TaskId(k.to_owned())).await.unwrap().id, *id);
        assert_eq!(b.ledger.get(&TaskId(k.to_owned())).await.unwrap().id, *id);
    }

    // Subsequent create on node B gets T-6 (Upkeep is T-1, tasks are T-2..T-5).
    b.set_time(t0 + 2_000);
    let b3 = b
        .ledger
        .create(tc("post-sync"), "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    assert_eq!(b3.key.as_deref(), Some("T-6"));
}

#[tokio::test]
async fn concurrent_two_node_task_and_item_converge_to_distinct_keys() {
    use tasks::types::{ItemCreate, ItemId};

    let switch = Arc::new(Switch::default());
    let t0 = base_time_ms();
    let a = Node::new("node-a", &switch, t0).await;
    let b = Node::new("node-b", &switch, t0 + 100).await;

    // Partitioned: node A creates a task (detached from Upkeep so it directly gets T-1),
    // while node B concurrently creates an item in the same project "Theuth" (also T-1).
    let mut ta_in = new_task("concurrent task on A", Owner::User);
    ta_in.project = Some("Theuth".into());
    ta_in.item = Some("none".into());
    a.set_time(t0 + 1_000);
    let ta = a
        .ledger
        .create(ta_in, "user", None, WakeReason::Assigned)
        .await
        .unwrap();

    b.set_time(t0 + 1_100);
    let ib = b
        .ledger
        .create_item(
            ItemCreate {
                name: "concurrent item on B".into(),
                outcome: "ship it".into(),
                project: Some("Theuth".into()),
                owner: Owner::User,
            },
            "user",
        )
        .await
        .unwrap();

    assert_eq!(ta.key.as_deref(), Some("T-1"));
    assert_eq!(ib.key.as_deref(), Some("T-1"));

    // Heal partition and sync; both nodes must converge to distinct LETTERS-NUMBER keys.
    link(&switch, &a.transport, &b.transport, true);
    a.flush().await;
    b.flush().await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let (task_key, item_key);
    loop {
        let ta_a = a.ledger.get(&ta.id).await.ok().and_then(|t| t.key);
        let ta_b = b.ledger.get(&ta.id).await.ok().and_then(|t| t.key);
        let ib_a = a.ledger.get_item(&ib.id).await.ok().and_then(|i| i.key);
        let ib_b = b.ledger.get_item(&ib.id).await.ok().and_then(|i| i.key);
        if let (Some(ka), Some(kb), Some(ia), Some(ibk)) = (ta_a, ta_b, ib_a, ib_b)
            && ka == kb
            && ia == ibk
            && ka != ia
        {
            task_key = ka;
            item_key = ia;
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "timed out waiting for task+item key convergence: a_task={:?}, b_task={:?}, a_item={:?}, b_item={:?}",
                a.ledger.get(&ta.id).await.ok().and_then(|t| t.key),
                b.ledger.get(&ta.id).await.ok().and_then(|t| t.key),
                a.ledger.get_item(&ib.id).await.ok().and_then(|i| i.key),
                b.ledger.get_item(&ib.id).await.ok().and_then(|i| i.key),
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_ne!(task_key, item_key);
    assert_eq!(task_key, "T-1");
    assert_eq!(item_key, "T-2");

    // Both keys resolve on both nodes, and kind-mismatch returns clear errors.
    assert_eq!(
        a.ledger.get(&TaskId(task_key.clone())).await.unwrap().id,
        ta.id
    );
    assert_eq!(
        b.ledger.get(&TaskId(task_key.clone())).await.unwrap().id,
        ta.id
    );
    assert_eq!(
        a.ledger
            .get_item(&ItemId(item_key.clone()))
            .await
            .unwrap()
            .id,
        ib.id
    );
    assert_eq!(
        b.ledger
            .get_item(&ItemId(item_key.clone()))
            .await
            .unwrap()
            .id,
        ib.id
    );

    let err = a.ledger.get(&TaskId(item_key.clone())).await.unwrap_err();
    assert!(
        err.contains(&format!("{item_key} is an item")),
        "got: {err}"
    );
    let err = b
        .ledger
        .get_item(&ItemId(task_key.clone()))
        .await
        .unwrap_err();
    assert!(err.contains(&format!("{task_key} is a task")), "got: {err}");

    // Subsequent task on B gets T-3 (no collision with T-1 or T-2).
    let mut tb_in = new_task("post-sync task on B", Owner::User);
    tb_in.project = Some("Theuth".into());
    tb_in.item = Some("none".into());
    b.set_time(t0 + 2_000);
    let tb = b
        .ledger
        .create(tb_in, "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    assert_eq!(tb.key.as_deref(), Some("T-3"));
}

/// 254 P5: the plugin attaches deferred. A peer's task whose key duplicates a
/// local one arrives before the attach (parked); the settle applies it, and the
/// key-reconcile watcher — whose first pass waits for the settle, and which sees
/// the settle's batches on the feed — renumbers the duplicate.
#[tokio::test]
async fn a_parked_duplicate_key_is_reconciled_after_a_deferred_attach_settles() {
    let t0 = base_time_ms();
    let switch = Arc::new(Switch::default());
    let a = Node::new("node-a", &switch, t0).await;
    let tc = |title: &str| {
        let mut t = new_task(title, Owner::User);
        t.project = Some("Theuth".into());
        t
    };
    a.set_time(t0 + 1_000);
    let a1 = a
        .ledger
        .create(tc("node-a task"), "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    assert_eq!(a1.key.as_deref(), Some("T-2"));
    let mut a_batches = Vec::new();
    while let Some(batch) = a.handle.flush().await.unwrap() {
        a_batches.push(batch);
    }
    assert!(!a_batches.is_empty());

    // Node B: its tasks tables not attached yet (the plugin has not started).
    let dir = tempfile::tempdir().unwrap();
    let engine_b = Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    let store_b = Store::open(&dir.path().join("tasks.sqlite"))
        .await
        .unwrap()
        .with_hlc_origin("node-b");
    // A's changes arrive first and park.
    for batch in &a_batches {
        engine_b.apply(batch).await.unwrap();
    }
    let clock_b = Arc::new(AtomicU64::new(t0 + 2_000));
    let clk = clock_b.clone();
    let mut ledger_b = Ledger::new(
        store_b.clone(),
        TasksConfig::default(),
        Arc::new(NoopThread),
        Arc::new(move || clk.load(Ordering::SeqCst)),
        "node-b".to_owned(),
    );
    ledger_b.homed = true;
    ledger_b.synced = Arc::new(|| true);
    ledger_b.lease = Arc::new(|| false);
    let b1 = ledger_b
        .create(tc("node-b task"), "user", None, WakeReason::Assigned)
        .await
        .unwrap();
    assert_eq!(
        b1.key.as_deref(),
        Some("T-2"),
        "the same key, minted offline"
    );

    let handle_b = tasks::attach_replica_deferred(&engine_b, &store_b)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), handle_b.settled())
        .await
        .expect("never settled");

    wait_for("B renumbers the duplicate key", || async {
        let (Ok(x), Ok(y)) = (ledger_b.get(&a1.id).await, ledger_b.get(&b1.id).await) else {
            return false;
        };
        x.key.is_some() && y.key.is_some() && x.key != y.key
    })
    .await;
}
