//! Tests for `theuth/records/2` range-based set reconciliation, repair apply,
//! mixed-version fallback to `theuth/records/1`, and records/2 outbox capping.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use sqlx::Row as _;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use tokio::sync::{broadcast, mpsc};

use crate::engine::{Engine, ReplicaHandle, Stats, now_ms};
use crate::sync::{run_stream_v1, run_stream_v2};
use crate::types::{ByteStream, PeerEvent, PeerId, Transport};
use crate::{ALPN_RECORDS, ALPN_RECORDS2};

const TASKS_SCHEMA: &str =
    "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT NOT NULL, state TEXT, hlc TEXT)";

struct Node {
    engine: Arc<Engine>,
    pool: SqlitePool,
    handle: ReplicaHandle,
    _dir: tempfile::TempDir,
}

async fn make_node(schema: &str, tables: &[&str]) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    let opts = SqliteConnectOptions::new()
        .filename(dir.path().join("data.sqlite"))
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(opts)
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(schema.to_owned()))
        .execute(&pool)
        .await
        .unwrap();
    let handle = engine.attach(&pool, tables).await.unwrap();
    Node {
        engine,
        pool,
        handle,
        _dir: dir,
    }
}

async fn task_rows(pool: &SqlitePool) -> Vec<(String, String, Option<String>)> {
    sqlx::query("SELECT id, title, state FROM tasks ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

fn spawn_v2_pair(
    a: &Arc<Engine>,
    b: &Arc<Engine>,
    buf_bytes: usize,
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let (sa, sb) = tokio::io::duplex(buf_bytes);
    let ea = a.clone();
    let eb = b.clone();
    let link_b = PeerId(b.origin().0.clone());
    let link_a = PeerId(a.origin().0.clone());
    let ta = tokio::spawn(async move {
        let _ = run_stream_v2(&ea, Box::new(sa), &link_b, true).await;
    });
    let tb = tokio::spawn(async move {
        let _ = run_stream_v2(&eb, Box::new(sb), &link_a, false).await;
    });
    (ta, tb)
}

/// Seed `count` identical rows into both `a` and `b` directly (data table +
/// `col_clock`), leaving `_replica_log` empty so setup of 20k rows takes <1 s.
async fn seed_identical_rows(a: &Node, b: &Node, count: usize) {
    let base_hlc = a.engine.stamp(1_700_000_000_000);
    let hlc_text = base_hlc.to_text();
    for node in [a, b] {
        let mut dtx = node.pool.begin().await.unwrap();
        let mut btx = node.engine.store.pool().begin().await.unwrap();
        for i in 0..count {
            let id = format!("row-{i:05}");
            let title = format!("title-{i:05}");
            sqlx::query("INSERT INTO tasks (id, title, state, hlc) VALUES (?, ?, 'open', ?)")
                .bind(&id)
                .bind(&title)
                .bind(&hlc_text)
                .execute(&mut *dtx)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO col_clock (table_name, pk, column_name, hlc) VALUES \
                 ('tasks', ?1, 'title', ?2), ('tasks', ?1, 'state', ?2)",
            )
            .bind(&id)
            .bind(&hlc_text)
            .execute(&mut *btx)
            .await
            .unwrap();
        }
        sqlx::query("DELETE FROM _replica_log")
            .execute(&mut *dtx)
            .await
            .unwrap();
        dtx.commit().await.unwrap();
        btx.commit().await.unwrap();
        node.engine.clock.observe(&base_hlc);
    }
}

/// Two engines with 20,000 identical rows and 10 different rows: Negentropy
/// must transfer only ~10 items (verified via `reconciled_sent` / `reconciled_received`)
/// and both sides must converge, then stay live for subsequent writes.
#[tokio::test]
async fn reconcile_20k_identical_10_different_transfers_only_diff() {
    let a = make_node(TASKS_SCHEMA, &["tasks"]).await;
    let b = make_node(TASKS_SCHEMA, &["tasks"]).await;

    seed_identical_rows(&a, &b, 20_000).await;

    // Modify 10 rows on A (1 column changed per row).
    for i in 0..10 {
        let id = format!("row-{:05}", i * 1_999);
        sqlx::query("UPDATE tasks SET state = 'done' WHERE id = ?")
            .bind(&id)
            .execute(&a.pool)
            .await
            .unwrap();
    }
    while a.handle.flush().await.unwrap().is_some() {}

    let (ta, tb) = spawn_v2_pair(&a.engine, &b.engine, 1 << 20);

    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let done_on_b: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE state = 'done'")
                    .fetch_one(&b.pool)
                    .await
                    .unwrap();
            if done_on_b == 10 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("B did not receive the 10 differing rows");

    let sa = a.engine.stats().await.unwrap();
    let sb = b.engine.stats().await.unwrap();
    assert!(
        sa.reconciled_sent >= 10 && sa.reconciled_sent <= 20,
        "expected ~10 items sent by A, got {sa:?}"
    );
    assert_eq!(
        sb.reconciled_received, sa.reconciled_sent,
        "B received must match A sent: sa={sa:?} sb={sb:?}"
    );
    assert!(
        sb.reconciled_sent <= 20,
        "B should transfer at most ~10 old versions, got {sb:?}"
    );

    // Stream is now live: a new write on B reaches A without re-reconciling.
    sqlx::query("INSERT INTO tasks (id, title, state) VALUES ('live-1', 'live row', 'new')")
        .execute(&b.pool)
        .await
        .unwrap();
    while b.handle.flush().await.unwrap().is_some() {}
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let found: Option<String> =
                sqlx::query_scalar("SELECT title FROM tasks WHERE id = 'live-1'")
                    .fetch_optional(&a.pool)
                    .await
                    .unwrap();
            if found.as_deref() == Some("live row") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("live batch did not reach A after reconciliation");

    ta.abort();
    tb.abort();
}

/// An engine that was "away" past its peer's pruned outbox converges over
/// `theuth/records/2` without invoking `snapshot_batch` (A's outbox seq does
/// not advance with a snapshot batch), including tables with NOT NULL columns.
#[tokio::test]
async fn away_peer_past_pruned_outbox_converges_without_snapshot_batch() {
    let a = make_node(TASKS_SCHEMA, &["tasks"]).await;
    let c = make_node(TASKS_SCHEMA, &["tasks"]).await;

    for i in 0..8 {
        sqlx::query("INSERT INTO tasks (id, title, state) VALUES (?, ?, 'todo')")
            .bind(format!("t{i}"))
            .bind(format!("Task {i}"))
            .execute(&a.pool)
            .await
            .unwrap();
        a.handle.flush().await.unwrap();
    }
    // Update one row so its insert batch is strictly older than MAX(seq).
    sqlx::query("UPDATE tasks SET state = 'done' WHERE id = 't0'")
        .execute(&a.pool)
        .await
        .unwrap();
    a.handle.flush().await.unwrap();

    // Aggressively prune A's outbox to 1 row (only MAX(seq) remains; all INSERT batches gone).
    let pruned = a
        .engine
        .prune_outbox_with_limits(now_ms(), 1_000, 1, 32 * 1024 * 1024)
        .await
        .unwrap();
    assert!(
        pruned >= 8,
        "expected at least 8 outbox rows pruned, got {pruned}"
    );
    let oldest = a
        .engine
        .store
        .oldest_seq(a.engine.origin())
        .await
        .unwrap()
        .unwrap();
    assert!(
        oldest > 1,
        "oldest_seq must be > 1 after prune, got {oldest}"
    );
    let seq_before = a.engine.store.version_vector().await.unwrap()[a.engine.origin()];

    // C joins from scratch (seq=0, behind A's pruned outbox) over records/2.
    let (ta, tc) = spawn_v2_pair(&a.engine, &c.engine, 1 << 20);
    let want = task_rows(&a.pool).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if task_rows(&c.pool).await == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("C did not converge past pruned outbox");

    // Verify no snapshot_batch was emitted into A's outbox.
    let seq_after = a.engine.store.version_vector().await.unwrap()[a.engine.origin()];
    assert_eq!(
        seq_after, seq_before,
        "records/2 must not emit a snapshot_batch into the outbox"
    );
    let sa = a.engine.stats().await.unwrap();
    let sc = c.engine.stats().await.unwrap();
    assert!(
        sa.reconciled_sent >= 16,
        "expected 8 rows * 2 cols sent: {sa:?}"
    );
    assert_eq!(sc.reconciled_received, sa.reconciled_sent);

    ta.abort();
    tc.abort();
}

/// Concurrent deletes on one side and updates on the other converge cleanly
/// under `theuth/records/2` (newer delete wins; newer update resurrects the
/// whole row including NOT NULL columns; disjoint column updates both survive).
#[tokio::test]
async fn deletes_on_one_side_and_updates_on_the_other_converge() {
    let a = make_node(TASKS_SCHEMA, &["tasks"]).await;
    let b = make_node(TASKS_SCHEMA, &["tasks"]).await;

    for (id, title, state) in [
        ("t1", "delete-wins", "todo"),
        ("t2", "update-wins", "todo"),
        ("t3", "merge-cols", "todo"),
    ] {
        sqlx::query("INSERT INTO tasks (id, title, state) VALUES (?, ?, ?)")
            .bind(id)
            .bind(title)
            .bind(state)
            .execute(&a.pool)
            .await
            .unwrap();
    }
    let init = a.handle.flush().await.unwrap().unwrap();
    b.engine.apply(&init).await.unwrap();

    // t1: B updates first, then A deletes later -> deleted on both.
    sqlx::query("UPDATE tasks SET state = 'doing' WHERE id = 't1'")
        .execute(&b.pool)
        .await
        .unwrap();
    b.handle.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    sqlx::query("DELETE FROM tasks WHERE id = 't1'")
        .execute(&a.pool)
        .await
        .unwrap();
    a.handle.flush().await.unwrap();

    // t2: A deletes first, then B updates later -> resurrected on both with NOT NULL title intact.
    sqlx::query("DELETE FROM tasks WHERE id = 't2'")
        .execute(&a.pool)
        .await
        .unwrap();
    a.handle.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    sqlx::query("UPDATE tasks SET state = 'resurrected' WHERE id = 't2'")
        .execute(&b.pool)
        .await
        .unwrap();
    b.handle.flush().await.unwrap();

    // t3: disjoint columns updated concurrently -> both survive.
    sqlx::query("UPDATE tasks SET title = 'renamed-on-a' WHERE id = 't3'")
        .execute(&a.pool)
        .await
        .unwrap();
    a.handle.flush().await.unwrap();
    sqlx::query("UPDATE tasks SET state = 'edited-on-b' WHERE id = 't3'")
        .execute(&b.pool)
        .await
        .unwrap();
    b.handle.flush().await.unwrap();

    let (ta, tb) = spawn_v2_pair(&a.engine, &b.engine, 1 << 20);
    let want = vec![
        (
            "t2".to_owned(),
            "update-wins".to_owned(),
            Some("resurrected".to_owned()),
        ),
        (
            "t3".to_owned(),
            "renamed-on-a".to_owned(),
            Some("edited-on-b".to_owned()),
        ),
    ];

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if task_rows(&a.pool).await == want && task_rows(&b.pool).await == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("deletes + updates did not converge over records/2");

    // Verify t1 tombstone exists on both sides.
    for node in [&a, &b] {
        let mut conn = node.engine.store.pool().acquire().await.unwrap();
        assert!(
            crate::store::tombstone(&mut conn, "tasks", "t1")
                .await
                .unwrap()
                .is_some(),
            "t1 tombstone must exist on both engines"
        );
        assert!(
            crate::store::tombstone(&mut conn, "tasks", "t2")
                .await
                .unwrap()
                .is_none(),
            "t2 tombstone must be cleared after resurrection"
        );
    }

    ta.abort();
    tb.abort();
}

/// Bidirectional `theuth/records/2` repair over a 4 KiB duplex window must
/// complete cleanly without deadlocking.
#[tokio::test]
async fn bidirectional_reconcile_v2_does_not_deadlock_on_small_window() {
    let a = make_node(TASKS_SCHEMA, &["tasks"]).await;
    let b = make_node(TASKS_SCHEMA, &["tasks"]).await;

    let payload = "y".repeat(4096);
    for i in 0..40 {
        sqlx::query("INSERT INTO tasks (id, title, state) VALUES (?, ?, 'a')")
            .bind(format!("a-{i:02}"))
            .bind(&payload)
            .execute(&a.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO tasks (id, title, state) VALUES (?, ?, 'b')")
            .bind(format!("b-{i:02}"))
            .bind(&payload)
            .execute(&b.pool)
            .await
            .unwrap();
    }
    while a.handle.flush().await.unwrap().is_some() {}
    while b.handle.flush().await.unwrap().is_some() {}

    let (ta, tb) = spawn_v2_pair(&a.engine, &b.engine, 4096);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let ca: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
                .fetch_one(&a.pool)
                .await
                .unwrap();
            let cb: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
                .fetch_one(&b.pool)
                .await
                .unwrap();
            if ca == 80 && cb == 80 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("bidirectional records/2 repair deadlocked on small window");

    ta.abort();
    tb.abort();
}

/// ALPN-aware mock transport used to test mixed-version fallback to `records/1`.
#[derive(Clone, Copy)]
enum Records2RejectMode {
    /// `open(peer, ALPN_RECORDS2)` returns an error immediately (unknown ALPN).
    RejectOpen,
    /// `open(peer, ALPN_RECORDS2)` succeeds, then peer closes stream before Hello.
    CloseBeforeHello,
}

type InboundStream = (PeerId, Box<dyn ByteStream>);

struct AlpnSwitch {
    inboxes: Mutex<HashMap<(PeerId, String), mpsc::UnboundedSender<InboundStream>>>,
    supported: Mutex<HashMap<PeerId, HashSet<String>>>,
    reject_mode: Records2RejectMode,
}

impl AlpnSwitch {
    fn new(reject_mode: Records2RejectMode) -> Arc<Self> {
        Arc::new(Self {
            inboxes: Mutex::new(HashMap::new()),
            supported: Mutex::new(HashMap::new()),
            reject_mode,
        })
    }
}

struct AlpnTransport {
    me: PeerId,
    peer: PeerId,
    switch: Arc<AlpnSwitch>,
    rxs: Mutex<HashMap<String, Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<InboundStream>>>>>,
    events: broadcast::Sender<PeerEvent>,
}

impl AlpnTransport {
    fn new(me: &str, peer: &str, alpns: &[&str], switch: &Arc<AlpnSwitch>) -> Arc<Self> {
        let me_id = PeerId(me.to_owned());
        let peer_id = PeerId(peer.to_owned());
        let mut rxs = HashMap::new();
        let mut sup = HashSet::new();
        for &alpn in alpns {
            let (tx, rx) = mpsc::unbounded_channel();
            switch
                .inboxes
                .lock()
                .insert((me_id.clone(), alpn.to_owned()), tx);
            rxs.insert(alpn.to_owned(), Arc::new(tokio::sync::Mutex::new(rx)));
            sup.insert(alpn.to_owned());
        }
        switch.supported.lock().insert(me_id.clone(), sup);
        Arc::new(Self {
            me: me_id,
            peer: peer_id,
            switch: switch.clone(),
            rxs: Mutex::new(rxs),
            events: broadcast::channel(16).0,
        })
    }
}

#[async_trait::async_trait]
impl Transport for AlpnTransport {
    fn peers(&self) -> Vec<PeerId> {
        vec![self.peer.clone()]
    }

    async fn open(&self, peer: &PeerId, alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
        let supports = self
            .switch
            .supported
            .lock()
            .get(peer)
            .is_some_and(|s| s.contains(alpn));
        if !supports {
            match self.switch.reject_mode {
                Records2RejectMode::RejectOpen => anyhow::bail!("unknown ALPN {alpn}"),
                Records2RejectMode::CloseBeforeHello => {
                    let (mine, theirs) = tokio::io::duplex(1024);
                    drop(theirs);
                    return Ok(Box::new(mine));
                }
            }
        }
        let (mine, theirs) = tokio::io::duplex(1 << 20);
        let tx = self
            .switch
            .inboxes
            .lock()
            .get(&(peer.clone(), alpn.to_owned()))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no inbox for {peer} {alpn}"))?;
        tx.send((self.me.clone(), Box::new(theirs)))
            .map_err(|_| anyhow::anyhow!("peer closed"))?;
        Ok(Box::new(mine))
    }

    async fn accept(&self, alpn: &str) -> anyhow::Result<InboundStream> {
        let rx = self
            .rxs
            .lock()
            .get(alpn)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unsupported alpn {alpn}"))?;
        rx.lock()
            .await
            .recv()
            .await
            .ok_or_else(|| anyhow::anyhow!("channel closed"))
    }

    fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
        self.events.subscribe()
    }
}

async fn run_records1_fallback_scenario(mode: Records2RejectMode) {
    let switch = AlpnSwitch::new(mode);
    let a = make_node(TASKS_SCHEMA, &["tasks"]).await;
    let b = make_node(TASKS_SCHEMA, &["tasks"]).await;

    sqlx::query("INSERT INTO tasks (id, title, state) VALUES ('a1', 'from v2', 'open')")
        .execute(&a.pool)
        .await
        .unwrap();
    a.handle.flush().await.unwrap();
    sqlx::query("INSERT INTO tasks (id, title, state) VALUES ('b1', 'from v1', 'open')")
        .execute(&b.pool)
        .await
        .unwrap();
    b.handle.flush().await.unwrap();

    // A speaks both records/2 and records/1; B ONLY speaks records/1.
    let ta = AlpnTransport::new("A", "B", &[ALPN_RECORDS2, ALPN_RECORDS], &switch);
    let tb = AlpnTransport::new("B", "A", &[ALPN_RECORDS], &switch);

    // Register A normally (dials records/2 first, falls back to records/1).
    a.engine.register_transport(ta);

    // Drive B as a pure legacy records/1 peer (accepts only ALPN_RECORDS).
    let b_accept = tokio::spawn({
        let eb = b.engine.clone();
        let tb = tb.clone();
        async move {
            while let Ok((peer, stream)) = tb.accept(ALPN_RECORDS).await {
                let eb = eb.clone();
                tokio::spawn(async move {
                    let _ = run_stream_v1(&eb, stream, &peer, false).await;
                });
            }
        }
    });

    let want = vec![
        (
            "a1".to_owned(),
            "from v2".to_owned(),
            Some("open".to_owned()),
        ),
        (
            "b1".to_owned(),
            "from v1".to_owned(),
            Some("open".to_owned()),
        ),
    ];
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if task_rows(&a.pool).await == want && task_rows(&b.pool).await == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("mixed-version records/2 -> records/1 fallback did not converge");

    // Verify no records/2 reconciliation ran against the records/1-only peer.
    let sa = a.engine.stats().await.unwrap();
    assert_eq!(sa.reconciled_sent, 0, "expected records/1 fallback: {sa:?}");
    assert_eq!(sa.reconciled_received, 0);
    // And verify A knows not all known peers speak records/2.
    assert!(!a.engine.all_known_peers_records2());

    b_accept.abort();
}

/// A `records/1`-only peer whose transport rejects `theuth/records/2` on open
/// still converges cleanly via fallback to `theuth/records/1`.
#[tokio::test]
async fn records1_only_peer_converges_on_open_reject() {
    run_records1_fallback_scenario(Records2RejectMode::RejectOpen).await;
}

/// A `records/1`-only peer that closes `theuth/records/2` before Hello still
/// converges cleanly via fallback to `theuth/records/1`.
#[tokio::test]
async fn records1_only_peer_converges_on_close_before_hello() {
    run_records1_fallback_scenario(Records2RejectMode::CloseBeforeHello).await;
}

/// When every connected peer speaks `theuth/records/2`, `prune_outbox` caps the
/// outbox small and drops batches older than 24 h while preserving `MAX(seq)`
/// and never touching `col_clock` or `tombstone`.
#[tokio::test]
async fn outbox_pruned_by_age_and_small_cap_on_records2_keeps_clocks() {
    let a = make_node(TASKS_SCHEMA, &["tasks"]).await;
    let b = make_node(TASKS_SCHEMA, &["tasks"]).await;

    // Emit 3 old batches (48 h ago) and 1 fresh batch (now).
    let old_ms = now_ms().saturating_sub(48 * 3600 * 1000);
    for i in 0..3 {
        let c = crate::Change {
            table: "tasks".into(),
            pk: format!("old-{i}"),
            column: Some("title".into()),
            value: crate::value::Val::Text(format!("old {i}")).encode(),
            hlc: crate::Hlc {
                wall_ms: old_ms + i,
                counter: 0,
                origin: a.engine.origin().clone(),
            },
            deleted: false,
        };
        a.engine.emit_locked(vec![c]).await.unwrap();
    }
    let del = crate::Change {
        table: "tasks".into(),
        pk: "dead-1".into(),
        column: None,
        value: None,
        hlc: crate::Hlc {
            wall_ms: old_ms + 10,
            counter: 0,
            origin: a.engine.origin().clone(),
        },
        deleted: true,
    };
    a.engine.emit_locked(vec![del]).await.unwrap();
    let fresh = crate::Change {
        table: "tasks".into(),
        pk: "fresh-1".into(),
        column: Some("title".into()),
        value: crate::value::Val::Text("fresh".into()).encode(),
        hlc: a.engine.stamp(now_ms()),
        deleted: false,
    };
    a.engine.emit_locked(vec![fresh]).await.unwrap();

    // Connect A and B on records/2 so `all_known_peers_records2()` is true.
    let (ta, tb) = spawn_v2_pair(&a.engine, &b.engine, 1 << 20);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !a.engine.all_known_peers_records2() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("records/2 stream did not become active");

    let pruned = a.engine.prune_outbox().await.unwrap();
    assert_eq!(pruned, 4, "4 old batches (>24h) should be pruned");
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM outbox WHERE origin = ?")
        .bind(&a.engine.origin().0)
        .fetch_one(a.engine.store.pool())
        .await
        .unwrap();
    assert_eq!(remaining, 1, "MAX(seq) stays in outbox");

    // col_clock and tombstone data must never be deleted by outbox pruning.
    let col_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM col_clock")
        .fetch_one(a.engine.store.pool())
        .await
        .unwrap();
    let tomb_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tombstone")
        .fetch_one(a.engine.store.pool())
        .await
        .unwrap();
    assert!(col_count >= 4, "col_clock rows must survive outbox pruning");
    assert_eq!(tomb_count, 1, "tombstone rows must survive outbox pruning");

    ta.abort();
    tb.abort();
}

/// Legacy `Stats` JSON without `reconciled_sent`/`reconciled_received`
/// deserializes cleanly with both fields defaulting to 0.
#[test]
fn stats_serde_defaults_reconciled_fields() {
    let legacy = r#"{"captured":5,"applied":3,"relayed":1,"echo":0,"outbox_rows":2}"#;
    let parsed: Stats = serde_json::from_str(legacy).unwrap();
    assert_eq!(parsed.captured, 5);
    assert_eq!(parsed.applied, 3);
    assert_eq!(parsed.relayed, 1);
    assert_eq!(parsed.echo, 0);
    assert_eq!(parsed.outbox_rows, 2);
    assert_eq!(parsed.reconciled_sent, 0);
    assert_eq!(parsed.reconciled_received, 0);
}

/// Parked repair batches use a per-Engine counter seeded from SQLite so a
/// restart never collides on `(origin='__repair__', seq)` and silently drops
/// new parked batches under `INSERT OR IGNORE`.
#[tokio::test]
async fn repair_park_seq_persists_across_restart_without_dropping_batches() {
    let dir = tempfile::tempdir().unwrap();
    let replica_path = dir.path().join("replica.sqlite");
    let data_path = dir.path().join("data.sqlite");
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&data_path)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .busy_timeout(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    sqlx::query(TASKS_SCHEMA).execute(&pool).await.unwrap();

    let origin = PeerId("peer-a".into());
    let mk_row = |pk: &str, title: &str, wall_ms: u64| {
        vec![
            crate::Change {
                table: "tasks".into(),
                pk: pk.into(),
                column: Some("title".into()),
                value: crate::value::Val::Text(title.into()).encode(),
                hlc: crate::Hlc {
                    wall_ms,
                    counter: 0,
                    origin: origin.clone(),
                },
                deleted: false,
            },
            crate::Change {
                table: "tasks".into(),
                pk: pk.into(),
                column: Some("state".into()),
                value: crate::value::Val::Text("todo".into()).encode(),
                hlc: crate::Hlc {
                    wall_ms,
                    counter: 0,
                    origin: origin.clone(),
                },
                deleted: false,
            },
        ]
    };

    // First process: `tasks` is not attached yet -> repair batch parks under seq 1.
    let e1 = Engine::open(&replica_path).await.unwrap();
    let now = now_ms();
    e1.apply_repair(&mk_row("t1", "before restart", now))
        .await
        .unwrap();
    let seqs1: Vec<i64> =
        sqlx::query_scalar("SELECT seq FROM parked WHERE origin = '__repair__' ORDER BY seq")
            .fetch_all(e1.store.pool())
            .await
            .unwrap();
    assert_eq!(seqs1, vec![1]);
    drop(e1);

    // Simulated restart: new Engine opens the same replica.sqlite and parks a second repair batch.
    let e2 = Engine::open(&replica_path).await.unwrap();
    e2.apply_repair(&mk_row("t2", "after restart", now + 1))
        .await
        .unwrap();
    let seqs2: Vec<i64> =
        sqlx::query_scalar("SELECT seq FROM parked WHERE origin = '__repair__' ORDER BY seq")
            .fetch_all(e2.store.pool())
            .await
            .unwrap();
    assert_eq!(
        seqs2,
        vec![1, 2],
        "second parked repair batch must get seq=2, not collide on seq=1"
    );

    // Once `tasks` attaches, both parked batches land.
    e2.attach(&pool, &["tasks"]).await.unwrap();
    assert_eq!(
        task_rows(&pool).await,
        vec![
            ("t1".into(), "before restart".into(), Some("todo".into())),
            ("t2".into(), "after restart".into(), Some("todo".into())),
        ]
    );
}

/// `apply_repair` enforces the `MAX_SKEW` gate: in-bounds changes apply and
/// advance the clock, while far-future changes are partitioned into `skewed`
/// (incrementing `Stats.skewed`) and apply once local time catches up without
/// polluting `outbox` with a synthetic `'__repair__'` origin.
#[tokio::test]
async fn apply_repair_partitions_future_skewed_and_applies_in_bounds_only() {
    let b = make_node(TASKS_SCHEMA, &["tasks"]).await;
    let peer = PeerId("peer-skewed".into());
    let now = now_ms();
    let future_wall = now + 3_600_000;

    let changes = vec![
        crate::Change {
            table: "tasks".into(),
            pk: "ok-1".into(),
            column: Some("title".into()),
            value: crate::value::Val::Text("in bounds".into()).encode(),
            hlc: crate::Hlc {
                wall_ms: now,
                counter: 1,
                origin: peer.clone(),
            },
            deleted: false,
        },
        crate::Change {
            table: "tasks".into(),
            pk: "ok-1".into(),
            column: Some("state".into()),
            value: crate::value::Val::Text("open".into()).encode(),
            hlc: crate::Hlc {
                wall_ms: now,
                counter: 1,
                origin: peer.clone(),
            },
            deleted: false,
        },
        crate::Change {
            table: "tasks".into(),
            pk: "future-1".into(),
            column: Some("title".into()),
            value: crate::value::Val::Text("from future".into()).encode(),
            hlc: crate::Hlc {
                wall_ms: future_wall,
                counter: 0,
                origin: peer.clone(),
            },
            deleted: false,
        },
        crate::Change {
            table: "tasks".into(),
            pk: "future-1".into(),
            column: Some("state".into()),
            value: crate::value::Val::Text("pinned".into()).encode(),
            hlc: crate::Hlc {
                wall_ms: future_wall,
                counter: 0,
                origin: peer.clone(),
            },
            deleted: false,
        },
    ];

    b.engine.apply_repair(&changes).await.unwrap();

    // Only the in-bounds row landed; the future-skewed row is parked in `skewed`.
    assert_eq!(
        task_rows(&b.pool).await,
        vec![("ok-1".into(), "in bounds".into(), Some("open".into()))]
    );
    assert!(
        b.engine.clock.snapshot().0 < future_wall,
        "local clock must not observe future-skewed repair HLC"
    );
    assert!(
        b.engine.clock.snapshot().0 >= now,
        "local clock must observe in-bounds repair HLC"
    );
    assert_eq!(b.engine.stats().await.unwrap().skewed, 1);
    let skewed_rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT origin, seq FROM skewed ORDER BY seq")
            .fetch_all(b.engine.store.pool())
            .await
            .unwrap();
    assert_eq!(skewed_rows, vec![("__repair__".to_owned(), 1)]);

    // Advance local time by 1 hour: retry_skewed applies the parked repair changes
    // without inserting a synthetic `'__repair__'` origin into `outbox`.
    b.engine.advance_now(Duration::from_secs(3600));
    assert_eq!(b.engine.retry_skewed().await.unwrap(), 1);
    assert_eq!(
        task_rows(&b.pool).await,
        vec![
            (
                "future-1".into(),
                "from future".into(),
                Some("pinned".into())
            ),
            ("ok-1".into(), "in bounds".into(), Some("open".into())),
        ]
    );
    assert!(b.engine.clock.snapshot().0 >= future_wall);
    let repair_outbox: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM outbox WHERE origin = '__repair__'")
            .fetch_one(b.engine.store.pool())
            .await
            .unwrap();
    assert_eq!(
        repair_outbox, 0,
        "retrying skewed repair must not pollute outbox with '__repair__'"
    );
}

/// Finding D: `build_state` omits `col_clock` / `tombstone` rows belonging to
/// unattached tables, and `Engine::attach` pushes the newly attached table's
/// state to already-connected `theuth/records/2` peers so late-attaching
/// plugins converge without reconnecting.
#[tokio::test]
async fn build_state_omits_unattached_tables_and_late_attach_pushes_repair() {
    let dir_a = tempfile::tempdir().unwrap();
    let replica_a = dir_a.path().join("replica.sqlite");
    let data_a = dir_a.path().join("data.sqlite");
    let pool_a = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&data_a)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .busy_timeout(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    sqlx::query(TASKS_SCHEMA).execute(&pool_a).await.unwrap();

    let b = make_node(TASKS_SCHEMA, &["tasks"]).await;
    // B has its own row `b1` and an older version of `t2`.
    sqlx::query(
        "INSERT INTO tasks (id, title, state) VALUES ('b1', 'from B', 'open'), ('t2', 'stale', 'open')",
    )
    .execute(&b.pool)
    .await
    .unwrap();
    b.handle.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;

    // A writes `t1` and deletes `t2` (newer tombstone than B's `t2`), then restarts without attaching `tasks`.
    {
        let e1 = Engine::open(&replica_a).await.unwrap();
        let h1 = e1.attach(&pool_a, &["tasks"]).await.unwrap();
        sqlx::query(
            "INSERT INTO tasks (id, title, state) VALUES ('t1', 'from A', 'done'), ('t2', 'temp', 'open')",
        )
        .execute(&pool_a)
        .await
        .unwrap();
        h1.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        sqlx::query("DELETE FROM tasks WHERE id = 't2'")
            .execute(&pool_a)
            .await
            .unwrap();
        h1.flush().await.unwrap();
    }

    // Reopen A without attaching `tasks`: `build_state` must NOT advertise `tasks`.
    let a = Engine::open(&replica_a).await.unwrap();
    let st = crate::reconcile::build_state(&a).await.unwrap();
    assert!(
        st.items.is_empty(),
        "unattached table rows/tombstones must not be advertised in build_state: {:?}",
        st.items
    );

    // Connect A (unattached) and B (attached) over records/2.
    let (ta, tb) = spawn_v2_pair(&a, &b.engine, 1 << 20);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let parked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM parked WHERE tbl = 'tasks'")
                .fetch_one(a.store.pool())
                .await
                .unwrap();
            if a.has_connected_v2_peers() && parked >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("B's tasks repair did not park on unattached A");

    // Late-attach `tasks` on A while the v2 stream is already live:
    // A retries parked rows from B and pushes A's `t1` + `t2` tombstone to B.
    let _ha = a.attach(&pool_a, &["tasks"]).await.unwrap();
    let want = vec![
        (
            "b1".to_owned(),
            "from B".to_owned(),
            Some("open".to_owned()),
        ),
        (
            "t1".to_owned(),
            "from A".to_owned(),
            Some("done".to_owned()),
        ),
    ];
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if task_rows(&pool_a).await == want && task_rows(&b.pool).await == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("late attach did not push repair to connected v2 peer B");

    ta.abort();
    tb.abort();
}

/// Finding F: an offline non-stale `records/1` peer (persisted in `peer_proto`)
/// prevents aggressive `records/2` outbox pruning even when every currently
/// connected peer speaks `records/2` and across engine restarts; once that peer
/// upgrades to `records/2` (or ages past `PEER_RETENTION`), aggressive pruning
/// engages.
#[tokio::test]
async fn offline_records1_peer_prevents_aggressive_outbox_prune_across_restart() {
    let dir_a = tempfile::tempdir().unwrap();
    let replica_a = dir_a.path().join("replica.sqlite");
    let a = Engine::open(&replica_a).await.unwrap();
    let b = make_node(TASKS_SCHEMA, &["tasks"]).await;
    let c = make_node(TASKS_SCHEMA, &["tasks"]).await;

    // Emit 3 old batches (48 h ago) and 1 fresh batch (now).
    let old_ms = now_ms().saturating_sub(48 * 3600 * 1000);
    for i in 0..3 {
        let ch = crate::Change {
            table: "tasks".into(),
            pk: format!("old-{i}"),
            column: Some("title".into()),
            value: crate::value::Val::Text(format!("old {i}")).encode(),
            hlc: crate::Hlc {
                wall_ms: old_ms + i,
                counter: 0,
                origin: a.origin().clone(),
            },
            deleted: false,
        };
        a.emit_locked(vec![ch]).await.unwrap();
    }
    let fresh = crate::Change {
        table: "tasks".into(),
        pk: "fresh-1".into(),
        column: Some("title".into()),
        value: crate::value::Val::Text("fresh".into()).encode(),
        hlc: a.stamp(now_ms()),
        deleted: false,
    };
    a.emit_locked(vec![fresh]).await.unwrap();

    // Connect A to C over `records/1`, then disconnect C.
    {
        let (sa, sc) = tokio::io::duplex(1 << 20);
        let ea = a.clone();
        let ec = c.engine.clone();
        let link_c = c.engine.origin().clone();
        let link_a = a.origin().clone();
        let ta = tokio::spawn(async move {
            let _ = run_stream_v1(&ea, Box::new(sa), &link_c, true).await;
        });
        let tc = tokio::spawn(async move {
            let _ = run_stream_v1(&ec, Box::new(sc), &link_a, false).await;
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let protos = a.store.load_peer_protos().await.unwrap();
                if protos.get(c.engine.origin()) == Some(&1) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("C records/1 protocol was not persisted");
        ta.abort();
        tc.abort();
    }
    // Reset C's persisted ack to seq=0 so peer-acked floor won't drop batches;
    // only aggressive >24h pruning could drop them.
    let zero_vv = HashMap::new();
    let seen = now_ms();
    a.learn_at(c.engine.origin(), &zero_vv, seen);
    a.store
        .save_peer_vv(c.engine.origin(), &zero_vv, seen)
        .await
        .unwrap();

    // Connect A to B over `records/2` while C is offline.
    let (ta_b, tb_a) = spawn_v2_pair(&a, &b.engine, 1 << 20);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let protos = a.store.load_peer_protos().await.unwrap();
            if protos.get(b.engine.origin()) == Some(&2) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B records/2 protocol was not persisted");

    assert!(
        !a.all_known_peers_records2(),
        "offline non-stale records/1 peer C must block aggressive pruning"
    );
    assert_eq!(a.prune_outbox().await.unwrap(), 0);
    ta_b.abort();
    tb_a.abort();
    drop(a);

    // Simulated restart: reopen A and reconnect only B (v2). Persisted `peer_proto`
    // must still remember offline C as records/1 and refuse aggressive pruning.
    let a2 = Engine::open(&replica_a).await.unwrap();
    let (ta_b2, tb_a2) = spawn_v2_pair(&a2, &b.engine, 1 << 20);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !a2.has_connected_v2_peers() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B did not reconnect to restarted A");
    assert!(!a2.all_known_peers_records2());
    assert_eq!(a2.prune_outbox().await.unwrap(), 0);

    // Now C upgrades and connects on `records/2`: highest protocol advances 1 -> 2,
    // and aggressive pruning drops the 3 batches older than 24 h.
    let (ta_c2, tc_a2) = spawn_v2_pair(&a2, &c.engine, 1 << 20);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !a2.all_known_peers_records2() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("upgraded C did not unlock records/2 pruning");
    let pruned = a2.prune_outbox().await.unwrap();
    assert_eq!(
        pruned, 3,
        "3 batches older than 24 h should be pruned once all non-stale peers prove records/2"
    );

    ta_b2.abort();
    tb_a2.abort();
    ta_c2.abort();
    tc_a2.abort();
}

/// Finding G: live rows that predate `attach` (on plugins that do not call
/// `announce_unstamped`) get backfilled idempotently into `col_clock` with
/// `Hlc::stand_in()` so they enter the `records/2` Negentropy set and replicate
/// to peers without overwriting real shadow clocks on subsequent re-attaches.
#[tokio::test]
async fn attach_backfills_missing_col_clocks_for_pre_existing_rows_idempotently() {
    let dir_a = tempfile::tempdir().unwrap();
    let replica_a = dir_a.path().join("replica.sqlite");
    let data_a = dir_a.path().join("data.sqlite");
    let pool_a = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&data_a)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .busy_timeout(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    sqlx::query(TASKS_SCHEMA).execute(&pool_a).await.unwrap();
    // Insert rows BEFORE attach (no triggers, no announce_unstamped).
    sqlx::query(
        "INSERT INTO tasks (id, title, state) VALUES ('pre1', 'before attach', 'open'), ('pre2', 'also before', NULL)",
    )
    .execute(&pool_a)
    .await
    .unwrap();

    let stand_in = crate::Hlc::stand_in().to_text();
    let a1 = Engine::open(&replica_a).await.unwrap();
    let h1 = a1.attach(&pool_a, &["tasks"]).await.unwrap();

    let clocks_after_first: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT pk, column_name, hlc FROM col_clock WHERE table_name = 'tasks' ORDER BY pk, column_name",
    )
    .fetch_all(a1.store.pool())
    .await
    .unwrap();
    assert_eq!(
        clocks_after_first,
        vec![
            ("pre1".into(), "state".into(), stand_in.clone()),
            ("pre1".into(), "title".into(), stand_in.clone()),
            ("pre2".into(), "state".into(), stand_in.clone()),
            ("pre2".into(), "title".into(), stand_in.clone()),
        ]
    );

    // Update one column with a real write, then restart & re-attach:
    // the real clock must survive and missing clocks stay idempotent.
    sqlx::query("UPDATE tasks SET state = 'done' WHERE id = 'pre1'")
        .execute(&pool_a)
        .await
        .unwrap();
    h1.flush().await.unwrap();
    let real_state_hlc: String = sqlx::query_scalar(
        "SELECT hlc FROM col_clock WHERE table_name = 'tasks' AND pk = 'pre1' AND column_name = 'state'",
    )
    .fetch_one(a1.store.pool())
    .await
    .unwrap();
    assert_ne!(real_state_hlc, stand_in);
    drop(h1);
    drop(a1);

    let a2 = Engine::open(&replica_a).await.unwrap();
    let _h2 = a2.attach(&pool_a, &["tasks"]).await.unwrap();
    let state_hlc_after_reattach: String = sqlx::query_scalar(
        "SELECT hlc FROM col_clock WHERE table_name = 'tasks' AND pk = 'pre1' AND column_name = 'state'",
    )
    .fetch_one(a2.store.pool())
    .await
    .unwrap();
    assert_eq!(
        state_hlc_after_reattach, real_state_hlc,
        "idempotent backfill must not clobber real col_clock entries"
    );

    // Connect A to fresh B over `theuth/records/2` (without ever calling `announce_unstamped`):
    // both pre-existing rows must replicate via Negentropy reconciliation.
    let b = make_node(TASKS_SCHEMA, &["tasks"]).await;
    let (ta, tb) = spawn_v2_pair(&a2, &b.engine, 1 << 20);
    let want = vec![
        ("pre1".into(), "before attach".into(), Some("done".into())),
        ("pre2".into(), "also before".into(), None),
    ];
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if task_rows(&b.pool).await == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("pre-existing rows did not replicate to B via records/2 reconciliation");

    ta.abort();
    tb.abort();
}
