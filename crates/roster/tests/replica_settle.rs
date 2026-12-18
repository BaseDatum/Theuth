//! 254 P5: the roster plugin attaches its replicated tables deferred. Its start returns while the
//! reconciliation waits; changes a peer made while this engine was down park until it settles, then
//! land, and the two replicas converge.

#![cfg(not(target_os = "ios"))]

use std::time::Duration;

use runtime::{Plugin as _, Runtime};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool};

const TABLES: [&str; 4] = ["agents", "budget", "handoffs", "engine_agents"];

async fn open_ro(path: &std::path::Path) -> SqlitePool {
    SqlitePool::connect_with(SqliteConnectOptions::new().filename(path).read_only(true))
        .await
        .unwrap()
}

/// The replicated rows (data columns, not `hlc`) of one roster store.
async fn rows(path: &std::path::Path) -> Vec<String> {
    let pool = open_ro(path).await;
    let mut out = Vec::new();
    for (t, sql) in [
        (
            "agents",
            "SELECT name || '|' || front_matter_json || '|' || body FROM agents ORDER BY name",
        ),
        (
            "budget",
            "SELECT id || '|' || spent || '|' || currency FROM budget ORDER BY id",
        ),
        (
            "handoffs",
            "SELECT id || '|' || engine || '|' || reason FROM handoffs ORDER BY id",
        ),
        (
            "engine_agents",
            "SELECT id || '|' || file_json FROM engine_agents ORDER BY id",
        ),
    ] {
        let r: Vec<String> = sqlx::query_scalar(sql).fetch_all(&pool).await.unwrap();
        out.extend(r.into_iter().map(|s| format!("{t}: {s}")));
    }
    pool.close().await;
    out
}

/// The shadow clocks of the roster tables in one `replica.sqlite`.
async fn clocks(path: &std::path::Path) -> Vec<(String, String, String, String)> {
    let pool = open_ro(path).await;
    let r = sqlx::query_as(
        "SELECT table_name, pk, column_name, hlc FROM col_clock \
         WHERE table_name IN ('agents', 'budget', 'handoffs', 'engine_agents') \
         ORDER BY table_name, pk, column_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    pool.close().await;
    r
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roster_starts_before_its_tables_settle_and_lands_a_peers_parked_changes() {
    // The peer: its own roster store and replica, an agent file that differs from ours,
    // a budget row, a handoff and its per-engine roster.
    let peer = tempfile::tempdir().unwrap();
    let peer_agents = peer.path().join("agents");
    std::fs::create_dir_all(&peer_agents).unwrap();
    std::fs::write(peer_agents.join("hans.md"), "Peer notes.\n").unwrap();
    let peer_replica = replica::Engine::open(&peer.path().join("replica.sqlite"))
        .await
        .unwrap();
    let peer_store = roster::store::Store::open(&peer.path().join(roster::DB))
        .await
        .unwrap();
    let peer_handle = peer_replica
        .attach(peer_store.pool(), &TABLES)
        .await
        .unwrap();
    let (_, hans) = roster::file::load_dir(&peer_agents)
        .into_iter()
        .find(|(n, _)| n == "hans")
        .unwrap();
    let hans = hans.unwrap();
    peer_store.upsert_agent(&hans, 1_000).await.unwrap();
    peer_store
        .add_spent("hans", "2026-12", "peer-engine", 4.5, "USD", 1_000)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO handoffs (id, engine, session, agent, reason, url, created_ms) \
         VALUES ('h1', 'peer-engine', 's1', 'hans', 'log in to GitHub', NULL, 1000)",
    )
    .execute(peer_store.pool())
    .await
    .unwrap();
    peer_store
        .put_engine_agents("peer-engine", std::slice::from_ref(&hans))
        .await
        .unwrap();
    let mut peer_batches = Vec::new();
    while let Some(b) = peer_handle.flush().await.unwrap() {
        peer_batches.push(b);
    }
    assert!(!peer_batches.is_empty());

    // Here: our own agents/hans.md differs from the peer's.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("agents")).unwrap();
    std::fs::write(dir.path().join("agents").join("hans.md"), "Our notes.\n").unwrap();
    let rt = Runtime::new(Default::default(), dir.path().to_path_buf());
    Box::new(replica::ReplicaPlugin).start(&rt).await.unwrap();
    let engine = replica::engine().await.expect("replica engine");
    // The peer's changes arrive before the roster attaches: they park.
    for b in &peer_batches {
        engine.apply(b).await.unwrap();
    }
    let mut feed = engine.subscribe();

    // The reconciliation cannot start while we hold the write lock; the start must not wait for it.
    let guard = engine.hold_writes().await;
    tokio::time::timeout(
        Duration::from_secs(20),
        Box::new(roster::RosterPlugin).start(&rt),
    )
    .await
    .expect("the roster start waited for the reconciliation")
    .unwrap();
    let settling: Vec<String> = engine
        .settling_tables()
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    assert_eq!(
        settling,
        ["agents", "budget", "engine_agents", "handoffs"],
        "registered, not settled"
    );
    drop(guard);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !engine.settling_tables().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "never settled");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Ship what this engine captured to the peer until both hold the same.
    let ours = dir.path().join(roster::DB);
    let theirs = peer.path().join(roster::DB);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        tokio::time::sleep(Duration::from_millis(400)).await;
        loop {
            match feed.try_recv() {
                Ok(b) if b.origin == *engine.origin() && b.seq > 0 => {
                    peer_replica.apply(&b).await.unwrap();
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        let (a, b) = (rows(&ours).await, rows(&theirs).await);
        let common = |v: &[String]| -> Vec<String> {
            v.iter()
                .filter(|r| !r.starts_with("engine_agents") || r.contains("peer-engine"))
                .cloned()
                .collect()
        };
        if common(&a) == common(&b) && a.iter().any(|r| r.starts_with("handoffs: h1")) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "replicas did not converge:\nours   {a:#?}\ntheirs {b:#?}"
        );
    }

    // The peer's budget, handoff and per-engine roster landed and read back here.
    let store = roster::store::Store::open(&ours).await.unwrap();
    assert_eq!(store.spent_month("hans", "2026-12").await.unwrap(), 4.5);
    assert!(
        store
            .engine_agents()
            .await
            .unwrap()
            .iter()
            .any(|(e, f)| e == "peer-engine" && f.name.as_str() == "hans")
    );
    let handoff: Option<String> = sqlx::query_scalar("SELECT reason FROM handoffs WHERE id = 'h1'")
        .fetch_optional(store.pool())
        .await
        .unwrap();
    assert_eq!(handoff.as_deref(), Some("log in to GitHub"));
    // Our file wins the `agents` row on both sides (a write here after the peer's).
    let body: String = sqlx::query_scalar("SELECT body FROM agents WHERE name = 'hans'")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert!(body.contains("Our notes."), "{body}");

    // Same shadow clocks for every row both replicas hold.
    let (ca, cb) = (
        clocks(&dir.path().join(replica::DB)).await,
        clocks(&peer.path().join("replica.sqlite")).await,
    );
    let shared = |c: &[(String, String, String, String)],
                  other: &[(String, String, String, String)]| {
        c.iter()
            .filter(|x| other.iter().any(|y| y.0 == x.0 && y.1 == x.1))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(shared(&ca, &cb), shared(&cb, &ca), "col_clocks differ");
}
