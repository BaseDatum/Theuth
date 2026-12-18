//! Two in-process replicas on temp files; batches are handed over directly
//! (the transport is `tests/`' business).

use std::sync::Arc;
use std::time::Duration;

use sqlx::Row as _;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

use crate::engine::{Engine, ReplicaHandle, now_ms};

const SCHEMA: &str =
    "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT, state TEXT, n INTEGER, hlc TEXT)";

pub(crate) struct Side {
    pub(crate) engine: Arc<Engine>,
    pub(crate) pool: SqlitePool,
    pub(crate) handle: ReplicaHandle,
    pub(crate) dir: tempfile::TempDir,
}

pub(crate) async fn open_pool(path: &std::path::Path) -> SqlitePool {
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(opts)
        .await
        .unwrap()
}

pub(crate) async fn side_with(schema: &str, tables: &[&str]) -> Side {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    let pool = open_pool(&dir.path().join("data.sqlite")).await;
    sqlx::query(sqlx::AssertSqlSafe(schema.to_owned()))
        .execute(&pool)
        .await
        .unwrap();
    let handle = engine.attach(&pool, tables).await.unwrap();
    Side {
        engine,
        pool,
        handle,
        dir,
    }
}

async fn side() -> Side {
    side_with(SCHEMA, &["tasks"]).await
}

/// Ship everything pending on `from` to `to`.
async fn pump(from: &Side, to: &Side) {
    while let Some(batch) = from.handle.flush().await.unwrap() {
        to.engine.apply(&batch).await.unwrap();
    }
    // Re-announcements and other emitted batches are on the feed, not in the log:
    // replay whatever `from` holds that `to` lacks.
    let have = to.engine.store.version_vector().await.unwrap();
    for (origin, seq) in from.engine.store.version_vector().await.unwrap() {
        let after = have.get(&origin).copied().unwrap_or(0);
        if seq > after {
            for bytes in from
                .engine
                .store
                .batches_after(&origin, after)
                .await
                .unwrap()
            {
                let batch: crate::ChangeBatch = postcard::from_bytes(&bytes).unwrap();
                to.engine.apply(&batch).await.unwrap();
            }
        }
    }
}

async fn exchange(a: &Side, b: &Side) {
    pump(a, b).await;
    pump(b, a).await;
}

type Row = (String, Option<String>, Option<String>, Option<i64>);

async fn rows(pool: &SqlitePool) -> Vec<Row> {
    sqlx::query("SELECT id, title, state, n FROM tasks ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

async fn exec(pool: &SqlitePool, sql: &str) {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn insert_on_a_appears_on_b() {
    let (a, b) = (side().await, side().await);
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, state, n) VALUES ('t1', 'write it', 'todo', 3)",
    )
    .await;
    pump(&a, &b).await;
    assert_eq!(
        rows(&b.pool).await,
        vec![(
            "t1".into(),
            Some("write it".into()),
            Some("todo".into()),
            Some(3)
        )]
    );
    // The row's hlc on B is the stamp A gave the insert.
    let hlc: String = sqlx::query("SELECT hlc FROM tasks WHERE id = 't1'")
        .fetch_one(&b.pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(crate::Hlc::parse(&hlc).unwrap().origin, *a.engine.origin());
    // Nothing echoes back: the applied rows are not B's writes.
    assert!(b.handle.flush().await.unwrap().is_none());
}

#[tokio::test]
async fn different_columns_both_survive() {
    let (a, b) = (side().await, side().await);
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, state, n) VALUES ('t1', 'one', 'todo', 1)",
    )
    .await;
    exchange(&a, &b).await;

    exec(
        &a.pool,
        "UPDATE tasks SET title = 'renamed' WHERE id = 't1'",
    )
    .await;
    exec(&b.pool, "UPDATE tasks SET state = 'doing' WHERE id = 't1'").await;
    exchange(&a, &b).await;

    let want = vec![(
        "t1".into(),
        Some("renamed".into()),
        Some("doing".into()),
        Some(1),
    )];
    assert_eq!(rows(&a.pool).await, want);
    assert_eq!(rows(&b.pool).await, want);
}

#[tokio::test]
async fn same_column_higher_hlc_wins_on_both() {
    let (a, b) = (side().await, side().await);
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title) VALUES ('t1', 'one')",
    )
    .await;
    exchange(&a, &b).await;

    // B's write carries an explicit stamp a minute ahead; A's gets the clock's now.
    exec(&a.pool, "UPDATE tasks SET title = 'from A' WHERE id = 't1'").await;
    let later = b.handle.stamp(now_ms() + 60_000).to_text();
    sqlx::query("UPDATE tasks SET title = 'from B', hlc = ? WHERE id = 't1'")
        .bind(&later)
        .execute(&b.pool)
        .await
        .unwrap();
    // Whichever direction applies first, the outcome is the same.
    pump(&b, &a).await;
    pump(&a, &b).await;

    let want = vec![("t1".into(), Some("from B".into()), None, None)];
    assert_eq!(rows(&a.pool).await, want);
    assert_eq!(rows(&b.pool).await, want);
}

#[tokio::test]
async fn newer_delete_beats_update_older_update_loses_to_row() {
    let (a, b) = (side().await, side().await);
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, state) VALUES ('t1', 'one', 'todo')",
    )
    .await;
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, state) VALUES ('t2', 'two', 'todo')",
    )
    .await;
    exchange(&a, &b).await;

    // t1: B updates, then A deletes later → gone on both.
    exec(&b.pool, "UPDATE tasks SET state = 'doing' WHERE id = 't1'").await;
    b.handle.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(2)).await;
    exec(&a.pool, "DELETE FROM tasks WHERE id = 't1'").await;

    // t2: A deletes, then B updates later → the update voids the delete; both keep the full row.
    exec(&a.pool, "DELETE FROM tasks WHERE id = 't2'").await;
    a.handle.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(2)).await;
    exec(&b.pool, "UPDATE tasks SET state = 'review' WHERE id = 't2'").await;

    exchange(&a, &b).await;
    exchange(&a, &b).await; // the re-announced row

    let want = vec![("t2".into(), Some("two".into()), Some("review".into()), None)];
    assert_eq!(
        rows(&a.pool).await,
        want,
        "A: t1 gone, t2 back with every column"
    );
    assert_eq!(rows(&b.pool).await, want, "B: t1 gone, t2 kept");
}

#[tokio::test]
async fn reapply_is_idempotent_and_seq_survives_restart() {
    let (a, b) = (side().await, side().await);
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, n) VALUES ('t1', 'one', 1)",
    )
    .await;
    let batch = a.handle.flush().await.unwrap().unwrap();
    assert!(b.engine.apply(&batch).await.unwrap());
    assert!(
        !b.engine.apply(&batch).await.unwrap(),
        "second apply is a no-op"
    );
    exec(&b.pool, "UPDATE tasks SET n = 2 WHERE id = 't1'").await;
    pump(&b, &a).await;
    assert!(!b.engine.apply(&batch).await.unwrap());
    let want = vec![("t1".into(), Some("one".into()), None, Some(2))];
    assert_eq!(rows(&a.pool).await, want);
    assert_eq!(
        rows(&b.pool).await,
        want,
        "replaying the old insert does not undo the newer n"
    );

    // A reopened bookkeeping file keeps the origin and the feed position.
    let origin = a.engine.origin().clone();
    let reopened = Engine::open(&a.dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    assert_eq!(*reopened.origin(), origin);
    let vv = reopened.store.version_vector().await.unwrap();
    assert!(vv[&origin] >= batch.seq);
    let next = reopened.emit_locked(Vec::new()).await.unwrap();
    assert!(
        next.seq > vv[&origin],
        "seq continues above what the file holds"
    );
}

#[tokio::test]
async fn attach_rejects_bad_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    let pool = open_pool(&dir.path().join("data.sqlite")).await;
    exec(&pool, "CREATE TABLE no_hlc (id TEXT PRIMARY KEY, a TEXT)").await;
    exec(&pool, "CREATE TABLE no_pk (a TEXT, hlc TEXT)").await;
    exec(
        &pool,
        "CREATE TABLE ok (id INTEGER PRIMARY KEY, a TEXT, hlc TEXT)",
    )
    .await;
    let e = engine
        .attach(&pool, &["no_hlc"])
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("no_hlc") && e.contains("hlc"), "{e}");
    let e = engine
        .attach(&pool, &["no_pk"])
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("no_pk") && e.contains("primary key"), "{e}");
    let e = engine
        .attach(&pool, &["missing"])
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("missing"), "{e}");
    engine.attach(&pool, &["ok"]).await.unwrap();
    let e = engine.attach(&pool, &["ok"]).await.unwrap_err().to_string();
    assert!(e.contains("already attached"), "{e}");
}

/// Rows of `origin` in `a`'s outbox.
async fn outbox_rows(a: &Side, origin: &str) -> u64 {
    let vv = a
        .engine
        .store
        .batches_after(&crate::PeerId(origin.into()), 0)
        .await
        .unwrap();
    vv.len() as u64
}

/// 69 audit: the outbox pruned only this engine's own batches; every relayed
/// origin grew forever. Now each origin is pruned below what every known peer
/// holds of it, always keeping the newest batch, and nothing is pruned while
/// a known peer has not said hello since start.
#[tokio::test]
async fn prunes_every_origin_below_what_all_peers_hold() {
    let a = side().await;
    let batch = |origin: &str, seq: u64| crate::ChangeBatch {
        origin: crate::PeerId(origin.into()),
        seq,
        changes: Vec::new(),
    };
    // Own feed: seq 1..=3. Relayed: B 1..=3, C 1..=2, D 1.
    for _ in 0..3 {
        a.engine.emit_locked(Vec::new()).await.unwrap();
    }
    for (origin, n) in [("B", 3), ("C", 2), ("D", 1)] {
        for seq in 1..=n {
            assert!(a.engine.apply(&batch(origin, seq)).await.unwrap());
        }
    }
    let me = a.engine.origin().0.clone();
    let vv = |pairs: &[(&str, u64)]| -> std::collections::HashMap<crate::PeerId, u64> {
        pairs
            .iter()
            .map(|(o, s)| (crate::PeerId((*o).to_owned()), *s))
            .collect()
    };
    let (b, c, d) = (
        crate::PeerId("B".into()),
        crate::PeerId("C".into()),
        crate::PeerId("D".into()),
    );

    // B and C said hello; D (a known origin) has not: nothing goes.
    a.engine
        .learn(&b, &vv(&[(&me, 3), ("B", 3), ("C", 2), ("D", 1)]));
    a.engine.learn(&c, &vv(&[(&me, 2), ("B", 2), ("C", 2)]));
    assert_eq!(a.engine.prune_outbox().await.unwrap(), 0);
    assert_eq!(
        (outbox_rows(&a, &me).await, outbox_rows(&a, "B").await),
        (3, 3)
    );

    // D says hello: every origin drops below the minimum any peer holds.
    // me: min(3, 2, 1) = 1 → nothing below 1. B: min(3, 2, 0) = 0. C: min(2, 2, 2) = 2 → #1 goes.
    a.engine.learn(&d, &vv(&[(&me, 1), ("C", 2), ("D", 1)]));
    assert_eq!(a.engine.prune_outbox().await.unwrap(), 1);
    assert_eq!(outbox_rows(&a, "C").await, 1);
    // B holds everything: me → floor 3 keeps only #3, B → floor 3, C already at #2, D floor 1 keeps #1.
    a.engine
        .learn(&c, &vv(&[(&me, 3), ("B", 3), ("C", 2), ("D", 1)]));
    a.engine
        .learn(&d, &vv(&[(&me, 3), ("B", 3), ("C", 2), ("D", 1)]));
    assert_eq!(a.engine.prune_outbox().await.unwrap(), 4);
    for origin in [me.as_str(), "B", "C", "D"] {
        assert_eq!(
            outbox_rows(&a, origin).await,
            1,
            "{origin}: the newest batch always stays"
        );
    }
    // The version vector (what `Hello` advertises) is untouched by pruning.
    let held = a.engine.store.version_vector().await.unwrap();
    assert_eq!(held[&crate::PeerId(me)], 3);
    assert_eq!(held[&b], 3);
}

/// 69 audit: `captured`/`applied`/`echo` count column changes; a local write
/// that repeats an applied `(table, pk, column, value)` within 500 ms is an
/// echo, an ordinary edit is not. Before: no counter existed.
#[tokio::test]
async fn counters_see_captures_applies_and_echoes() {
    let (a, b) = (side().await, side().await);
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, n) VALUES ('t1', 'one', 1)",
    )
    .await;
    pump(&a, &b).await;
    let (sa, sb) = (
        a.engine.stats().await.unwrap(),
        b.engine.stats().await.unwrap(),
    );
    assert_eq!(
        (sa.captured, sa.applied, sa.echo, sa.outbox_rows),
        (3, 0, 0, 1),
        "{sa:?}"
    );
    assert_eq!(
        (sb.captured, sb.applied, sb.echo, sb.outbox_rows),
        (0, 3, 0, 1),
        "{sb:?}"
    );

    // B writes the row back as it stands (a mirror re-scanning its own projection would):
    // the same-value update logs nothing, so drop and re-insert to force the capture.
    exec(&b.pool, "DELETE FROM tasks WHERE id = 't1'").await;
    exec(
        &b.pool,
        "INSERT INTO tasks (id, title, n) VALUES ('t1', 'one', 1)",
    )
    .await;
    b.handle.flush().await.unwrap();
    let sb = b.engine.stats().await.unwrap();
    assert_eq!(
        (sb.captured, sb.echo),
        (4, 3),
        "delete + three echoed columns: {sb:?}"
    );

    // A real edit on B is not an echo.
    exec(&b.pool, "UPDATE tasks SET n = 2 WHERE id = 't1'").await;
    b.handle.flush().await.unwrap();
    let sb = b.engine.stats().await.unwrap();
    assert_eq!((sb.captured, sb.echo), (5, 3), "{sb:?}");
}

/// 180 D1b: one table of a batch that cannot be written here (B's `agents`
/// has a UNIQUE A's lacks, and a local row holds the value) no longer aborts
/// the batch: `cost_owners`, behind it alphabetically, lands; the failed
/// table's rows and shadow clocks roll back and its changes are parked, not
/// dropped. Once the local row is gone, the next batch touching `agents`
/// retries them and they land.
#[tokio::test]
async fn apply_with_one_failing_table_still_lands_cost_owners() {
    async fn side_of(agents: &str) -> Side {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let pool = open_pool(&dir.path().join("data.sqlite")).await;
        exec(&pool, agents).await;
        exec(
            &pool,
            "CREATE TABLE cost_owners (id TEXT PRIMARY KEY, root_id TEXT NOT NULL, hlc TEXT)",
        )
        .await;
        let handle = engine
            .attach(&pool, &["agents", "cost_owners"])
            .await
            .unwrap();
        Side {
            engine,
            pool,
            handle,
            dir,
        }
    }
    async fn n_of(pool: &SqlitePool, id: &str) -> Option<i64> {
        sqlx::query_scalar("SELECT n FROM agents WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await
            .unwrap()
    }
    async fn parked(side: &Side) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM parked")
            .fetch_one(side.engine.store.pool())
            .await
            .unwrap()
    }
    let a = side_of("CREATE TABLE agents (id TEXT PRIMARY KEY, n INTEGER, hlc TEXT)").await;
    let b = side_of("CREATE TABLE agents (id TEXT PRIMARY KEY, n INTEGER UNIQUE, hlc TEXT)").await;
    exec(
        &b.pool,
        "INSERT INTO agents (id, n) VALUES ('x', 1), ('y', -1)",
    )
    .await;
    b.handle.flush().await.unwrap();
    exec(&a.pool, "INSERT INTO agents (id, n) VALUES ('x', -1)").await;
    exec(
        &a.pool,
        "INSERT INTO cost_owners (id, root_id) VALUES ('s', 's')",
    )
    .await;
    let batch = a.handle.flush().await.unwrap().unwrap();
    let tables: std::collections::BTreeSet<&str> =
        batch.changes.iter().map(|c| c.table.as_str()).collect();
    assert_eq!(tables.len(), 2, "one batch carries both tables");

    assert!(b.engine.apply(&batch).await.unwrap());
    let owner: Option<String> =
        sqlx::query_scalar("SELECT root_id FROM cost_owners WHERE id = 's'")
            .fetch_optional(&b.pool)
            .await
            .unwrap();
    assert_eq!(owner.as_deref(), Some("s"));
    assert_eq!(
        n_of(&b.pool, "x").await,
        Some(1),
        "the failing table rolled back"
    );
    let mut conn = b.engine.store.pool().acquire().await.unwrap();
    let clocks = crate::store::col_clocks(&mut conn, "agents", "x")
        .await
        .unwrap();
    assert!(
        clocks
            .get("n")
            .is_none_or(|h| h.origin == *b.engine.origin()),
        "A's clock for the unwritten column was rolled back"
    );
    drop(conn);
    assert_eq!(parked(&b).await, 1, "kept for retry, not dropped");
    assert!(
        !b.engine.apply(&batch).await.unwrap(),
        "the batch is recorded"
    );

    // What blocked it goes away; A's next `agents` change triggers the retry.
    exec(&b.pool, "DELETE FROM agents WHERE id = 'y'").await;
    b.handle.flush().await.unwrap();
    exec(&a.pool, "INSERT INTO agents (id, n) VALUES ('z', 5)").await;
    let next = a.handle.flush().await.unwrap().unwrap();
    assert!(b.engine.apply(&next).await.unwrap());
    assert_eq!(
        n_of(&b.pool, "x").await,
        Some(-1),
        "the parked change landed"
    );
    assert_eq!(n_of(&b.pool, "z").await, Some(5));
    assert_eq!(parked(&b).await, 0);
}

/// A side whose data file runs `schema` (one statement each) and attaches `tables`.
async fn side_of_schema(schema: &[&str], tables: &[&str]) -> Side {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    let pool = open_pool(&dir.path().join("data.sqlite")).await;
    for stmt in schema {
        exec(&pool, stmt).await;
    }
    let handle = engine.attach(&pool, tables).await.unwrap();
    Side {
        engine,
        pool,
        handle,
        dir,
    }
}

async fn parked_count(side: &Side) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM parked")
        .fetch_one(side.engine.store.pool())
        .await
        .unwrap()
}

/// 180 follow-up 1 (three origins): B applies X's child before its parent,
/// so B's trigger writes a stand-in parent; Y's partial update of the parent
/// then raises the stand-in row's `hlc` to a real stamp on B. B's snapshot
/// must ship the stand-in's placeholder columns under the stand-in stamp —
/// not under Y's — or they overwrite the parent's real row on X.
#[tokio::test]
async fn trigger_stand_in_never_ships_placeholder_columns_under_a_real_stamp() {
    const SCHEMA: [&str; 2] = [
        "CREATE TABLE owners (id TEXT PRIMARY KEY, parent TEXT REFERENCES owners(id), \
         kind TEXT NOT NULL, note TEXT, hlc TEXT)",
        "CREATE TRIGGER owners_stand_in BEFORE INSERT ON owners \
         WHEN NEW.parent IS NOT NULL AND NOT EXISTS (SELECT 1 FROM owners WHERE id = NEW.parent) \
         BEGIN INSERT OR IGNORE INTO owners (id, parent, kind, hlc) \
         VALUES (NEW.parent, NULL, 'stand-in', '0000000000000000-00000000-0'); END",
    ];
    let (x, y, b) = (
        side_of_schema(&SCHEMA, &["owners"]).await,
        side_of_schema(&SCHEMA, &["owners"]).await,
        side_of_schema(&SCHEMA, &["owners"]).await,
    );
    exec(
        &x.pool,
        "INSERT INTO owners (id, parent, kind) VALUES ('g', NULL, 'real'), ('p', 'g', 'real')",
    )
    .await;
    let parents = x.handle.flush().await.unwrap().unwrap();
    exec(
        &x.pool,
        "INSERT INTO owners (id, parent, kind) VALUES ('c', 'p', 'real')",
    )
    .await;
    let child = x.handle.flush().await.unwrap().unwrap();

    // Y holds the parents and edits P's note: a partial update.
    assert!(y.engine.apply(&parents).await.unwrap());
    exec(&y.pool, "UPDATE owners SET note = 'from y' WHERE id = 'p'").await;
    let note = y.handle.flush().await.unwrap().unwrap();

    // B gets the child first (stand-in P), then Y's note.
    assert!(b.engine.apply(&child).await.unwrap());
    assert!(b.engine.apply(&note).await.unwrap());
    let (kind, hlc): (String, String) =
        sqlx::query_as("SELECT kind, hlc FROM owners WHERE id = 'p'")
            .fetch_one(&b.pool)
            .await
            .unwrap();
    assert_eq!(kind, "stand-in");
    assert_ne!(
        hlc,
        crate::Hlc::stand_in().to_text(),
        "the row hlc is real now"
    );

    let snapshot = b.engine.snapshot_batch().await.unwrap().unwrap();
    for col in ["parent", "kind"] {
        let c = snapshot
            .changes
            .iter()
            .find(|c| c.pk == "p" && c.column.as_deref() == Some(col))
            .unwrap();
        assert_eq!(c.hlc, crate::Hlc::stand_in(), "{col}");
    }
    assert!(x.engine.apply(&snapshot).await.unwrap());
    let real: (Option<String>, String) =
        sqlx::query_as("SELECT parent, kind FROM owners WHERE id = 'p'")
            .fetch_one(&x.pool)
            .await
            .unwrap();
    assert_eq!(real, (Some("g".to_owned()), "real".to_owned()));
}

/// 180 follow-up 2: a parked entry that cannot be retried (here: unreadable)
/// is that entry's problem — the batch that triggered the retry still
/// applies and `apply` returns `Ok`, so the stream does not end.
#[tokio::test]
async fn parked_retry_error_does_not_end_the_stream() {
    let (a, b) = (side().await, side().await);
    sqlx::query(
        "INSERT INTO parked (origin, seq, tbl, changes, parked_at) VALUES ('z', 1, 'tasks', x'ff', ?)",
    )
    .bind(i64::try_from(now_ms()).unwrap())
    .execute(b.engine.store.pool())
    .await
    .unwrap();
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, state, n) VALUES ('t1', 'x', 'todo', 1)",
    )
    .await;
    let batch = a.handle.flush().await.unwrap().unwrap();
    assert!(b.engine.apply(&batch).await.unwrap());
    assert_eq!(rows(&b.pool).await.len(), 1);
    assert_eq!(parked_count(&b).await, 0, "the unreadable entry is dropped");
}

/// 180 follow-up 3: a table that fails for good parks every batch it gets;
/// at most 256 per `(origin, table)` are kept (oldest dropped), and entries
/// older than 7 days expire.
#[tokio::test]
async fn parked_is_bounded_and_ages_out() {
    let a = side_of_schema(
        &["CREATE TABLE agents (id TEXT PRIMARY KEY, n INTEGER, hlc TEXT)"],
        &["agents"],
    )
    .await;
    let b = side_of_schema(
        &["CREATE TABLE agents (id TEXT PRIMARY KEY, n INTEGER CHECK (n >= 0), hlc TEXT)"],
        &["agents"],
    )
    .await;
    exec(&b.pool, "INSERT INTO agents (id, n) VALUES ('x', 1)").await;
    b.handle.flush().await.unwrap();
    // Every batch A emits (by flush or by its own poll) reaches B.
    let mut feed = a.engine.subscribe();
    async fn ship(
        a: &Side,
        b: &Side,
        feed: &mut tokio::sync::broadcast::Receiver<crate::ChangeBatch>,
    ) {
        a.handle.flush().await.unwrap();
        while let Ok(batch) = feed.try_recv() {
            assert!(b.engine.apply(&batch).await.unwrap());
        }
    }
    for i in 1..=260 {
        exec(
            &a.pool,
            &format!(
                "INSERT INTO agents (id, n) VALUES ('x', -{i}) ON CONFLICT(id) DO UPDATE SET n = -{i}"
            ),
        )
        .await;
        ship(&a, &b, &mut feed).await;
    }
    assert_eq!(parked_count(&b).await, 256);
    let oldest: i64 = sqlx::query_scalar("SELECT MIN(seq) FROM parked")
        .fetch_one(b.engine.store.pool())
        .await
        .unwrap();
    assert_eq!(oldest, 5, "the four oldest went");

    sqlx::query("UPDATE parked SET parked_at = 0")
        .execute(b.engine.store.pool())
        .await
        .unwrap();
    exec(&a.pool, "UPDATE agents SET n = -999 WHERE id = 'x'").await;
    ship(&a, &b, &mut feed).await;
    assert_eq!(
        parked_count(&b).await,
        1,
        "only the new one is younger than 7 days"
    );
}

/// 182 M1: B ran an older schema when A wrote `home`; B skipped the column
/// and recorded the batch. After B's migration and re-attach nothing ships
/// it again — until A re-announces its rows, under their own clocks.
#[tokio::test]
async fn a_column_a_peer_attached_late_arrives_on_reannounce() {
    let a = side_with(
        "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT, home TEXT, hlc TEXT)",
        &["tasks"],
    )
    .await;
    let b = side_with(
        "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT, hlc TEXT)",
        &["tasks"],
    )
    .await;
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, home) VALUES ('t1', 'x', 'eng-a'), ('t2', 'y', 'eng-c')",
    )
    .await;
    exchange(&a, &b).await;
    // Simulate a peer from an older build (before stash) or expired stash so
    // `reannounce` is exercised as the fallback path.
    sqlx::query("DELETE FROM stash")
        .execute(b.engine.store.pool())
        .await
        .unwrap();
    // B upgrades and restarts: the column appears, the fresh attach picks it up.
    exec(&b.pool, "ALTER TABLE tasks ADD COLUMN home TEXT").await;
    let Side { pool, dir, .. } = b;
    let engine = Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    let handle = engine.attach(&pool, &["tasks"]).await.unwrap();
    let b = Side {
        engine,
        pool,
        handle,
        dir,
    };
    exchange(&a, &b).await;
    let home = |pool: SqlitePool, id: &'static str| async move {
        sqlx::query_scalar::<_, Option<String>>("SELECT home FROM tasks WHERE id = ?")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(
        home(b.pool.clone(), "t1").await,
        None,
        "the batch counted as applied"
    );
    // A re-announces the rows homed on it — `home` only, under its clock.
    assert_eq!(
        a.handle
            .reannounce("tasks", "home = ?", "eng-a", Some(&["home"]))
            .await
            .unwrap(),
        1
    );
    exchange(&a, &b).await;
    assert_eq!(home(b.pool.clone(), "t1").await.as_deref(), Some("eng-a"));
    assert_eq!(
        home(b.pool.clone(), "t2").await,
        None,
        "only the filtered rows"
    );
    // A newer write on B wins over a re-announce of the old value.
    exec(
        &b.pool,
        "UPDATE tasks SET home = 'eng-b', hlc = NULL WHERE id = 't1'",
    )
    .await;
    while b.handle.flush().await.unwrap().is_some() {}
    exchange(&a, &b).await;
    a.handle
        .reannounce("tasks", "id = ?", "t1", Some(&["home"]))
        .await
        .unwrap();
    exchange(&a, &b).await;
    assert_eq!(home(a.pool.clone(), "t1").await.as_deref(), Some("eng-b"));
    assert_eq!(home(b.pool.clone(), "t1").await.as_deref(), Some("eng-b"));
}

/// B ran an older schema when A wrote `os_name`, skipped it and recorded the
/// batch. A restamping its own unchanged stats row ships every column under a
/// fresh clock, so B converges.
#[tokio::test]
async fn a_restamped_row_reaches_a_peer_that_dropped_its_columns() {
    let a = side_with(
        "CREATE TABLE engine_stats (id TEXT PRIMARY KEY, os TEXT, os_name TEXT, hlc TEXT)",
        &["engine_stats"],
    )
    .await;
    let b = side_with(
        "CREATE TABLE engine_stats (id TEXT PRIMARY KEY, os TEXT, hlc TEXT)",
        &["engine_stats"],
    )
    .await;
    exec(
        &a.pool,
        "INSERT INTO engine_stats (id, os, os_name) VALUES ('me', 'linux', 'Arch Linux')",
    )
    .await;
    exchange(&a, &b).await;
    // Simulate a peer from an older build (before stash) or expired stash so
    // `restamp_own_stats` is exercised as the fallback path.
    sqlx::query("DELETE FROM stash")
        .execute(b.engine.store.pool())
        .await
        .unwrap();
    exec(&b.pool, "ALTER TABLE engine_stats ADD COLUMN os_name TEXT").await;
    let Side { pool, dir, .. } = b;
    let engine = Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    let handle = engine.attach(&pool, &["engine_stats"]).await.unwrap();
    let b = Side {
        engine,
        pool,
        handle,
        dir,
    };
    // An unchanged rewrite logs nothing: B stays empty.
    exec(
        &a.pool,
        "UPDATE engine_stats SET os_name = 'Arch Linux' WHERE id = 'me'",
    )
    .await;
    exchange(&a, &b).await;
    let row = |pool: SqlitePool| async move {
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "SELECT os, os_name FROM engine_stats WHERE id = 'me'",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    assert_eq!(row(b.pool.clone()).await, (Some("linux".into()), None));

    let mut feed = a.handle.subscribe();
    assert!(a.handle.restamp_own_stats("me").await.unwrap());
    let batch = feed.recv().await.unwrap();
    let stamp: String = sqlx::query_scalar("SELECT hlc FROM engine_stats WHERE id = 'me'")
        .fetch_one(&a.pool)
        .await
        .unwrap();
    let mut cols: Vec<_> = batch
        .changes
        .iter()
        .map(|c| {
            assert_eq!(c.hlc.to_text(), stamp, "one fresh stamp, also the row's");
            c.column.clone().unwrap()
        })
        .collect();
    cols.sort();
    assert_eq!(cols, ["os", "os_name"], "every column, changed or not");
    exchange(&a, &b).await;
    assert_eq!(
        row(b.pool.clone()).await,
        (Some("linux".into()), Some("Arch Linux".into()))
    );
    assert!(!a.handle.restamp_own_stats("nobody").await.unwrap());
}

/// Restamping gives a local copy a fresh clock over every column: on a
/// multi-writer table a stale engine would clobber newer writes, so any
/// table but `engine_stats` is refused and nothing is emitted.
#[tokio::test]
async fn restamp_refuses_a_multi_writer_table() {
    let a = side().await;
    exec(&a.pool, "INSERT INTO tasks (id, title) VALUES ('t1', 'x')").await;
    while a.handle.flush().await.unwrap().is_some() {}
    let mut feed = a.handle.subscribe();
    let err = a.handle.restamp("tasks", "t1").await.unwrap_err();
    assert!(err.to_string().contains("engine_stats"), "{err:#}");
    assert!(feed.try_recv().is_err(), "nothing emitted");
}

/// 182: batches that arrive before a table's plugin attached (tasks attaches
/// after the replica at boot) are parked, not skipped: at `attach` the row,
/// its later state change and the wake all land, in order.
#[tokio::test]
async fn batch_for_an_unattached_table_applies_after_attach() {
    const TABLES: &str = "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT NOT NULL, state TEXT, n INTEGER, hlc TEXT); \
         CREATE TABLE wakes (id TEXT PRIMARY KEY, task TEXT, hlc TEXT)";
    let a = side_with(TABLES, &["tasks", "wakes"]).await;
    let b = side_with(
        &format!("{TABLES}; CREATE TABLE agents (id TEXT PRIMARY KEY, n INTEGER, hlc TEXT)"),
        &["agents"],
    )
    .await;
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, state) VALUES ('t1', 'x', 'todo')",
    )
    .await;
    exec(&a.pool, "INSERT INTO wakes (id, task) VALUES ('w1', 't1')").await;
    pump(&a, &b).await;
    exec(&a.pool, "UPDATE tasks SET state = 'doing' WHERE id = 't1'").await;
    pump(&a, &b).await;
    let count = |sql: &'static str| {
        let pool = b.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM tasks").await,
        0,
        "nothing lands before attach"
    );
    assert!(parked_count(&b).await >= 2, "parked, not skipped");
    b.engine.attach(&b.pool, &["tasks", "wakes"]).await.unwrap();
    let state: Option<String> = sqlx::query_scalar("SELECT state FROM tasks WHERE id = 't1'")
        .fetch_one(&b.pool)
        .await
        .unwrap();
    assert_eq!(
        state.as_deref(),
        Some("doing"),
        "the row and its later state change"
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM wakes WHERE task = 't1'").await,
        1
    );
    assert_eq!(parked_count(&b).await, 0, "the parked entries applied");
}

/// Incident (333 renamed to "P50"): a row written before the attach has no
/// shadow clock. A peer's wall-zero stamp (a stand-in re-announce, a
/// `mesh_meta` default) must not replace its value — it only fills a column
/// that is NULL here. A real stamp still wins as before.
#[tokio::test]
async fn a_wall_zero_change_only_fills_an_unclocked_null_column() {
    let b = side_of_schema(
        &[
            "CREATE TABLE mesh_meta (key TEXT PRIMARY KEY, value TEXT, note TEXT, hlc TEXT)",
            "INSERT INTO mesh_meta (key, value, note, hlc) \
             VALUES ('name', 'home', NULL, '000001a000000000-00000000-me')",
        ],
        &["mesh_meta"],
    )
    .await;
    let change = |column: &str, value: &str, hlc: &crate::Hlc| crate::Change {
        table: "mesh_meta".into(),
        pk: "name".into(),
        column: Some(column.into()),
        value: crate::value::Val::Text(value.into()).encode(),
        hlc: hlc.clone(),
        deleted: false,
    };
    let zero = crate::Hlc {
        wall_ms: 0,
        counter: 0x9539_530e,
        origin: crate::PeerId("p50".into()),
    };
    let stand_in = crate::Hlc::stand_in();
    let batch = crate::ChangeBatch {
        origin: crate::PeerId("p50".into()),
        seq: 1,
        changes: vec![
            change("value", "P50", &zero),
            change("value", "P50", &stand_in),
            change("note", "filled", &stand_in),
        ],
    };
    assert!(b.engine.apply(&batch).await.unwrap());
    let row = || async {
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "SELECT value, note FROM mesh_meta WHERE key = 'name'",
        )
        .fetch_one(&b.pool)
        .await
        .unwrap()
    };
    assert_eq!(
        row().await,
        (Some("home".into()), Some("filled".into())),
        "local value kept, NULL column filled"
    );

    let real = crate::Hlc {
        wall_ms: now_ms(),
        counter: 0,
        origin: crate::PeerId("p50".into()),
    };
    let batch = crate::ChangeBatch {
        origin: crate::PeerId("p50".into()),
        seq: 2,
        changes: vec![change("value", "renamed", &real)],
    };
    assert!(b.engine.apply(&batch).await.unwrap());
    assert_eq!(
        row().await.0.as_deref(),
        Some("renamed"),
        "a real write wins"
    );
}

/// Regression: two engines writing non-stand-in wall-zero defaults (e.g.
/// `mesh_meta` defaults ranked by `counter = u32::MAX - first_seen_s`) must
/// still compare by HLC so the higher counter (older engine's default) wins in
/// both delivery orders and within a single batch, while a real write still
/// beats both.
#[tokio::test]
async fn higher_wall_zero_default_hlc_wins_tie_in_both_orders() {
    const SCHEMA: [&str; 1] =
        ["CREATE TABLE mesh_meta (key TEXT PRIMARY KEY, value TEXT, hlc TEXT)"];
    let older_hlc = crate::Hlc {
        wall_ms: 0,
        counter: u32::MAX - 1_700_000_000,
        origin: crate::PeerId("a-host".into()),
    };
    let newer_hlc = crate::Hlc {
        wall_ms: 0,
        counter: u32::MAX - 1_700_000_100,
        origin: crate::PeerId("z-vm".into()),
    };
    assert!(older_hlc > newer_hlc);

    for older_first in [true, false] {
        let host = side_of_schema(&SCHEMA, &["mesh_meta"]).await;
        let vm = side_of_schema(&SCHEMA, &["mesh_meta"]).await;
        let mut host_feed = host.handle.subscribe();
        let mut vm_feed = vm.handle.subscribe();

        sqlx::query("INSERT INTO mesh_meta (key, value, hlc) VALUES ('name', 'smoke-host', ?)")
            .bind(older_hlc.to_text())
            .execute(&host.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO mesh_meta (key, value, hlc) VALUES ('name', 'lab', ?)")
            .bind(newer_hlc.to_text())
            .execute(&vm.pool)
            .await
            .unwrap();

        let host_to_vm = async {
            host.handle.flush().await.unwrap();
            while let Ok(batch) = host_feed.try_recv() {
                vm.engine.apply(&batch).await.unwrap();
            }
        };
        let vm_to_host = async {
            vm.handle.flush().await.unwrap();
            while let Ok(batch) = vm_feed.try_recv() {
                host.engine.apply(&batch).await.unwrap();
            }
        };
        if older_first {
            host_to_vm.await;
            vm_to_host.await;
        } else {
            vm_to_host.await;
            host_to_vm.await;
        }

        for (label, s) in [("host", &host), ("vm", &vm)] {
            let val: String = sqlx::query_scalar("SELECT value FROM mesh_meta WHERE key = 'name'")
                .fetch_one(&s.pool)
                .await
                .unwrap();
            assert_eq!(val, "smoke-host", "older_first={older_first} side={label}");
        }
    }

    // Also when both defaults arrive in a single batch onto a fresh peer, in
    // either change order.
    let mk = |value: &str, hlc: &crate::Hlc| crate::Change {
        table: "mesh_meta".into(),
        pk: "name".into(),
        column: Some("value".into()),
        value: crate::value::Val::Text(value.into()).encode(),
        hlc: hlc.clone(),
        deleted: false,
    };
    for (seq, changes) in [
        (1, vec![mk("lab", &newer_hlc), mk("smoke-host", &older_hlc)]),
        (2, vec![mk("smoke-host", &older_hlc), mk("lab", &newer_hlc)]),
    ] {
        let fresh = side_of_schema(&SCHEMA, &["mesh_meta"]).await;
        let batch = crate::ChangeBatch {
            origin: crate::PeerId("relay".into()),
            seq,
            changes,
        };
        assert!(fresh.engine.apply(&batch).await.unwrap());
        let val: String = sqlx::query_scalar("SELECT value FROM mesh_meta WHERE key = 'name'")
            .fetch_one(&fresh.pool)
            .await
            .unwrap();
        assert_eq!(val, "smoke-host", "single-batch seq={seq}");
    }
}

async fn skewed_count(side: &Side) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM skewed")
        .fetch_one(side.engine.store.pool())
        .await
        .unwrap()
}

async fn stash_count(side: &Side) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM stash")
        .fetch_one(side.engine.store.pool())
        .await
        .unwrap()
}

/// Lane E (a): a batch carrying an HLC 1 hour in the future is parked in
/// `skewed`, not applied, not recorded as applied (`has_batch`), and does not
/// advance the receiver's clock; once local time catches up it applies cleanly.
#[tokio::test]
async fn future_skewed_batch_is_parked_and_applied_when_clock_catches_up() {
    let (a, b) = (side().await, side().await);
    let clock_before = b.engine.clock.snapshot();

    // A's wall clock is 1 hour ahead of B's.
    let future_wall = now_ms() + 3_600_000;
    let future_hlc = crate::Hlc {
        wall_ms: future_wall,
        counter: 0,
        origin: a.engine.origin().clone(),
    };
    let batch = crate::ChangeBatch {
        origin: a.engine.origin().clone(),
        seq: 1,
        changes: vec![
            crate::Change {
                table: "tasks".into(),
                pk: "t1".into(),
                column: Some("title".into()),
                value: crate::value::Val::Text("from-future".into()).encode(),
                hlc: future_hlc.clone(),
                deleted: false,
            },
            crate::Change {
                table: "tasks".into(),
                pk: "t1".into(),
                column: Some("state".into()),
                value: crate::value::Val::Text("todo".into()).encode(),
                hlc: future_hlc.clone(),
                deleted: false,
            },
        ],
    };

    // Defence in depth: direct `Clock::observe` refuses to move past `now + MAX_SKEW`.
    b.engine.clock.observe(&future_hlc);
    assert_eq!(
        b.engine.clock.snapshot(),
        clock_before,
        "Clock::observe must refuse a stamp beyond now + MAX_SKEW"
    );

    // `apply` parks the batch without applying, observing, or recording in outbox.
    assert!(
        !b.engine.apply(&batch).await.unwrap(),
        "skewed batch must not apply"
    );
    assert!(rows(&b.pool).await.is_empty(), "no rows written");
    assert!(
        !b.engine
            .store
            .has_batch(&batch.origin, batch.seq)
            .await
            .unwrap(),
        "must not be recorded as applied while parked"
    );
    assert_eq!(
        b.engine.clock.snapshot(),
        clock_before,
        "local clock must not move"
    );
    assert_eq!(skewed_count(&b).await, 1, "parked in skewed");
    assert_eq!(
        b.engine.stats().await.unwrap().skewed,
        1,
        "counted in Stats"
    );
    assert_eq!(
        b.engine.retry_skewed().await.unwrap(),
        0,
        "still too far ahead before time advances"
    );

    // Advance B's clock by 1 hour: retry_skewed applies the parked batch.
    b.engine.advance_now(Duration::from_secs(3600));
    assert_eq!(
        b.engine.retry_skewed().await.unwrap(),
        1,
        "parked batch applies once local time catches up"
    );
    assert_eq!(
        rows(&b.pool).await,
        vec![(
            "t1".into(),
            Some("from-future".into()),
            Some("todo".into()),
            None
        )]
    );
    assert!(
        b.engine
            .store
            .has_batch(&batch.origin, batch.seq)
            .await
            .unwrap(),
        "recorded in outbox once applied"
    );
    assert_eq!(skewed_count(&b).await, 0, "cleared from skewed");
    assert!(
        b.engine.clock.snapshot().0 >= future_wall,
        "clock observed once within MAX_SKEW"
    );
}

/// Lane E (a2): `max_skew` is overridable in tests, skewed batches retry on
/// the `apply` path (not only `retry_skewed`), expire after 7 days, and
/// `Stats.skewed` defaults to 0 for older JSON payloads.
#[tokio::test]
async fn skewed_batch_retries_on_apply_path_and_stats_serde_default() {
    let (a, b) = (side().await, side().await);
    b.engine.set_max_skew(Duration::from_secs(10));

    let future_hlc = crate::Hlc {
        wall_ms: now_ms() + 30_000,
        counter: 0,
        origin: a.engine.origin().clone(),
    };
    let skewed_batch = crate::ChangeBatch {
        origin: a.engine.origin().clone(),
        seq: 1,
        changes: vec![crate::Change {
            table: "tasks".into(),
            pk: "t1".into(),
            column: Some("title".into()),
            value: crate::value::Val::Text("first".into()).encode(),
            hlc: future_hlc,
            deleted: false,
        }],
    };
    assert!(!b.engine.apply(&skewed_batch).await.unwrap());
    assert_eq!(skewed_count(&b).await, 1);

    // Advance B's clock by 25s (now within 10s skew) and deliver a second batch
    // on the normal `apply` path: both batches land, with the parked one first.
    b.engine.advance_now(Duration::from_secs(25));
    let normal_batch = crate::ChangeBatch {
        origin: a.engine.origin().clone(),
        seq: 2,
        changes: vec![crate::Change {
            table: "tasks".into(),
            pk: "t1".into(),
            column: Some("state".into()),
            value: crate::value::Val::Text("doing".into()).encode(),
            hlc: crate::Hlc {
                wall_ms: b.engine.now_ms(),
                counter: 0,
                origin: a.engine.origin().clone(),
            },
            deleted: false,
        }],
    };
    assert!(b.engine.apply(&normal_batch).await.unwrap());
    assert_eq!(skewed_count(&b).await, 0);
    assert_eq!(
        rows(&b.pool).await,
        vec![(
            "t1".into(),
            Some("first".into()),
            Some("doing".into()),
            None
        )]
    );

    // Expired skewed rows (> 7 days old) are dropped on retry.
    sqlx::query(
        "INSERT INTO skewed (origin, seq, max_wall_ms, batch, parked_at) VALUES ('old', 1, 9999999999999, x'00', 0)",
    )
    .execute(b.engine.store.pool())
    .await
    .unwrap();
    b.engine
        .has_skewed
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(b.engine.retry_skewed().await.unwrap(), 0);
    assert_eq!(skewed_count(&b).await, 0, "expired skewed entry dropped");

    // Backward-compatible Stats deserialization without `skewed`.
    let old_json = r#"{"captured":1,"applied":2,"relayed":3,"echo":4,"outbox_rows":5}"#;
    let parsed: crate::Stats = serde_json::from_str(old_json).unwrap();
    assert_eq!(parsed.skewed, 0);
}

/// Lane E (b): column skew — B lacks columns `c` and `d`, A writes them, B
/// stashes them without recording a `col_clock`; when B's table gains `c`
/// (ALTER + re-attach), `c` appears while `d` stays stashed; a later local
/// write on B to `c` is not overwritten by an older stash entry.
#[tokio::test]
async fn unknown_column_stashed_replayed_on_attach_and_newer_local_write_wins() {
    let a = side_with(
        "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT, c TEXT, d TEXT, hlc TEXT)",
        &["tasks"],
    )
    .await;
    let b = side_with(
        "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT, hlc TEXT)",
        &["tasks"],
    )
    .await;

    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, c, d) VALUES ('t1', 'one', 'from-a', 'extra-d'), ('t2', 'two', 'from-a-2', NULL)",
    )
    .await;
    pump(&a, &b).await;

    // Known columns landed; unknown columns `c` and `d` were stashed with no col_clock.
    let title: String = sqlx::query_scalar("SELECT title FROM tasks WHERE id = 't1'")
        .fetch_one(&b.pool)
        .await
        .unwrap();
    assert_eq!(title, "one");
    assert_eq!(stash_count(&b).await, 4, "t1.(c,d) and t2.(c,d) stashed");
    {
        let mut conn = b.engine.store.pool().acquire().await.unwrap();
        let clocks = crate::store::col_clocks(&mut conn, "tasks", "t1")
            .await
            .unwrap();
        assert!(clocks.contains_key("title"));
        assert!(
            !clocks.contains_key("c"),
            "no col_clock recorded for skipped column c"
        );
        assert!(
            !clocks.contains_key("d"),
            "no col_clock recorded for skipped column d"
        );
    }

    // Grab the stashed HLC for t1.c before replay so we can verify LWW later.
    let stashed_c_hlc: String = sqlx::query_scalar(
        "SELECT hlc FROM stash WHERE table_name = 'tasks' AND pk = 't1' AND column_name = 'c'",
    )
    .fetch_one(b.engine.store.pool())
    .await
    .unwrap();

    // B's schema gains `c` (but not `d` yet), then re-opens and re-attaches.
    exec(&b.pool, "ALTER TABLE tasks ADD COLUMN c TEXT").await;
    let Side { pool, dir, .. } = b;
    let engine = Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    let handle = engine.attach(&pool, &["tasks"]).await.unwrap();
    let b = Side {
        engine,
        pool,
        handle,
        dir,
    };

    let c_val = |pool: SqlitePool, id: &'static str| async move {
        sqlx::query_scalar::<_, Option<String>>("SELECT c FROM tasks WHERE id = ?")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(
        c_val(b.pool.clone(), "t1").await.as_deref(),
        Some("from-a"),
        "stashed column c appeared on attach"
    );
    assert_eq!(
        c_val(b.pool.clone(), "t2").await.as_deref(),
        Some("from-a-2")
    );
    // `c` entries deleted from stash; `d` entries remain until `d` exists.
    assert_eq!(stash_count(&b).await, 2, "only column d remains stashed");

    // A later local write on B to `c` must NOT be overwritten by an older stash entry.
    tokio::time::sleep(Duration::from_millis(2)).await;
    exec(
        &b.pool,
        "UPDATE tasks SET c = 'local-b', hlc = NULL WHERE id = 't1'",
    )
    .await;
    b.handle.flush().await.unwrap();
    // Also test an unflushed local write sitting in `_replica_log` for t2.
    exec(
        &b.pool,
        "UPDATE tasks SET c = 'local-b-2', hlc = NULL WHERE id = 't2'",
    )
    .await;

    // Re-insert the older stashed values for t1.c and t2.c and re-attach.
    let old_hlc = crate::Hlc::parse(&stashed_c_hlc).unwrap();
    {
        let mut conn = b.engine.store.pool().acquire().await.unwrap();
        crate::store::stash_put(
            &mut conn,
            "tasks",
            "t1",
            "c",
            &old_hlc,
            crate::value::Val::Text("stale-a".into())
                .encode()
                .as_deref(),
            now_ms(),
        )
        .await
        .unwrap();
        crate::store::stash_put(
            &mut conn,
            "tasks",
            "t2",
            "c",
            &old_hlc,
            crate::value::Val::Text("stale-a-2".into())
                .encode()
                .as_deref(),
            now_ms(),
        )
        .await
        .unwrap();
    }
    exec(&b.pool, "ALTER TABLE tasks ADD COLUMN d TEXT").await;
    let Side { pool, dir, .. } = b;
    let engine = Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    let handle = engine.attach(&pool, &["tasks"]).await.unwrap();
    let b = Side {
        engine,
        pool,
        handle,
        dir,
    };

    assert_eq!(
        c_val(b.pool.clone(), "t1").await.as_deref(),
        Some("local-b"),
        "later flushed local write on B is not overwritten by older stash"
    );
    assert_eq!(
        c_val(b.pool.clone(), "t2").await.as_deref(),
        Some("local-b-2"),
        "later unflushed local write on B is not overwritten by older stash"
    );
    let d_val: Option<String> = sqlx::query_scalar("SELECT d FROM tasks WHERE id = 't1'")
        .fetch_one(&b.pool)
        .await
        .unwrap();
    assert_eq!(
        d_val.as_deref(),
        Some("extra-d"),
        "column d landed on second upgrade"
    );
    assert_eq!(stash_count(&b).await, 0, "all stashed entries cleared");
}

/// Lane E (b2): stash keeps the highest HLC per `(table, pk, column)` and
/// bounds both age (TTL) and row count (dropping oldest).
#[tokio::test]
async fn stash_keeps_highest_hlc_and_enforces_bounds() {
    let b = side().await;
    let mut conn = b.engine.store.pool().acquire().await.unwrap();
    let h1 = crate::Hlc {
        wall_ms: 1_000,
        counter: 0,
        origin: crate::PeerId("a".into()),
    };
    let h2 = crate::Hlc {
        wall_ms: 2_000,
        counter: 0,
        origin: crate::PeerId("a".into()),
    };
    // Newer replaces older; older does not replace newer.
    crate::store::stash_put(
        &mut conn,
        "tasks",
        "k1",
        "extra",
        &h2,
        crate::value::Val::Text("newer".into()).encode().as_deref(),
        5_000,
    )
    .await
    .unwrap();
    crate::store::stash_put(
        &mut conn,
        "tasks",
        "k1",
        "extra",
        &h1,
        crate::value::Val::Text("older".into()).encode().as_deref(),
        6_000,
    )
    .await
    .unwrap();
    drop(conn);
    let rows = crate::store::stash_for_table(b.engine.store.pool(), "tasks")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].hlc, h2.to_text());

    // Insert 4 more rows with increasing stashed_at, then bound to max_rows = 3.
    let mut conn = b.engine.store.pool().acquire().await.unwrap();
    for i in 2..=5u64 {
        let h = crate::Hlc {
            wall_ms: i * 1_000,
            counter: 0,
            origin: crate::PeerId("a".into()),
        };
        crate::store::stash_put(
            &mut conn,
            "tasks",
            &format!("k{i}"),
            "extra",
            &h,
            None,
            i * 10_000,
        )
        .await
        .unwrap();
    }
    let (expired, over) = crate::store::bound_stash(&mut conn, 60_000, 1_000_000, 3)
        .await
        .unwrap();
    assert_eq!((expired, over), (0, 2));
    // Now expire entries older than 25_000 ms at now = 60_000 (cutoff = 35_000).
    let (expired, over) = crate::store::bound_stash(&mut conn, 60_000, 25_000, 100)
        .await
        .unwrap();
    assert_eq!((expired, over), (1, 0), "k3 (30_000) expired; k4, k5 stay");
    drop(conn);
    assert_eq!(stash_count(&b).await, 2);
}

/// 254 P5: `attach_deferred` returns before the reconciliation; until it is
/// done a batch for the table parks exactly as for an unattached one, and the
/// reconciliation then applies both the parks from before the attach and the
/// ones made while it waited (182's order: the insert lands before its update).
#[tokio::test]
async fn a_deferred_attach_parks_until_settled_then_applies_in_order() {
    const TABLES: &str = "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT NOT NULL, state TEXT, n INTEGER, hlc TEXT); \
         CREATE TABLE wakes (id TEXT PRIMARY KEY, task TEXT, hlc TEXT)";
    let a = side_with(TABLES, &["tasks", "wakes"]).await;
    let b = side_with(
        &format!("{TABLES}; CREATE TABLE agents (id TEXT PRIMARY KEY, n INTEGER, hlc TEXT)"),
        &["agents"],
    )
    .await;
    // Before the attach: the insert parks (unattached).
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, state) VALUES ('t1', 'x', 'todo')",
    )
    .await;
    pump(&a, &b).await;
    assert!(parked_count(&b).await >= 1, "parked before the attach");

    // The reconciliation cannot start while the test holds `write_lock`.
    let guard = b.engine.write_lock.lock().await;
    let handle = b
        .engine
        .attach_deferred(&b.pool, &["tasks", "wakes"])
        .await
        .unwrap();
    assert!(b.engine.tables.lock().contains_key("tasks"), "registered");
    assert!(b.engine.settled("tasks").is_none(), "not settled yet");

    // While it waits, a partial update arrives: it must park, not apply (it
    // would land ahead of its row's insert and fail NOT NULL).
    exec(&a.pool, "UPDATE tasks SET state = 'doing' WHERE id = 't1'").await;
    let update = a.handle.flush().await.unwrap().expect("the update's batch");
    b.engine.apply_locked(&update).await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
        .fetch_one(&b.pool)
        .await
        .unwrap();
    assert_eq!(rows, 0, "nothing applies to a settling table");
    drop(guard);

    // The background reconciliation settles the table and applies both parks.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while b.engine.settled("tasks").is_none() {
        assert!(std::time::Instant::now() < deadline, "never settled");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let state: Option<String> = sqlx::query_scalar("SELECT state FROM tasks WHERE id = 't1'")
        .fetch_one(&b.pool)
        .await
        .unwrap();
    assert_eq!(
        state.as_deref(),
        Some("doing"),
        "the insert, then its update"
    );
    assert_eq!(parked_count(&b).await, 0, "every park applied");

    // Settled: later batches apply directly, and local writes are captured.
    exec(&a.pool, "UPDATE tasks SET n = 7 WHERE id = 't1'").await;
    pump(&a, &b).await;
    let n: Option<i64> = sqlx::query_scalar("SELECT n FROM tasks WHERE id = 't1'")
        .fetch_one(&b.pool)
        .await
        .unwrap();
    assert_eq!(n, Some(7));
    exec(&b.pool, "INSERT INTO wakes (id, task) VALUES ('w9', 't1')").await;
    assert!(
        handle.flush().await.unwrap().is_some(),
        "local writes captured"
    );
}

/// 254 P5: a second deferred attach of a table already attached fails, as `attach` does.
#[tokio::test]
async fn a_deferred_attach_of_an_attached_table_fails() {
    let a = side_with(
        "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT, hlc TEXT)",
        &["tasks"],
    )
    .await;
    let err = a
        .engine
        .attach_deferred(&a.pool, &["tasks"])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("already attached"), "{err:#}");
}

/// Two sides for the settle tests: `a` replicates `tasks`; `b` has the same
/// table unattached (it attaches it deferred in the test) and replicates `agents`.
async fn settle_sides() -> (Side, Side) {
    const T: &str =
        "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT, state TEXT, n INTEGER, hlc TEXT)";
    let a = side_with(T, &["tasks"]).await;
    let b = side_with(
        &format!("{T}; CREATE TABLE agents (id TEXT PRIMARY KEY, n INTEGER, hlc TEXT)"),
        &["agents"],
    )
    .await;
    (a, b)
}

/// Wait (at most 10 s) for a deferred attach's reconciliation.
async fn wait_settled(h: &ReplicaHandle) {
    tokio::time::timeout(Duration::from_secs(10), h.settled())
        .await
        .expect("never settled");
}

/// Everything `h` has pending, captured, then both ways.
async fn converge(a: &Side, b: &Side, hb: &ReplicaHandle) {
    while hb.flush().await.unwrap().is_some() {}
    exchange(a, b).await;
    exchange(a, b).await;
}

async fn clock_of(side: &Side, table: &str, pk: &str, col: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT hlc FROM col_clock WHERE table_name = ? AND pk = ? AND column_name = ?",
    )
    .bind(table)
    .bind(pk)
    .bind(col)
    .fetch_optional(side.engine.store.pool())
    .await
    .unwrap()
}

/// 254 P5 F1: a local write logged while the table settled (a plugin's start
/// writing its rows) is captured before the parked changes are retried. Else a
/// stale shadow clock let an older parked change win, and the old log row,
/// captured after, shipped a value this replica no longer held: the two
/// replicas diverged for good.
#[tokio::test]
async fn settle_captures_local_writes_before_retrying_parks() {
    let (a, b) = settle_sides().await;
    // `b` holds the row from before replication: no shadow clocks.
    exec(
        &b.pool,
        "INSERT INTO tasks (id, title, state) VALUES ('t1', 'x', 'b0')",
    )
    .await;
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, state) VALUES ('t1', 'x', 'a1')",
    )
    .await;
    pump(&a, &b).await;
    assert!(parked_count(&b).await >= 1, "parked before the attach");

    let guard = b.engine.write_lock.lock().await;
    let hb = b.engine.attach_deferred(&b.pool, &["tasks"]).await.unwrap();
    // Written after `a`'s change, while the table settles: logged, not yet captured.
    exec(&b.pool, "UPDATE tasks SET state = 'b2' WHERE id = 't1'").await;
    drop(guard);
    wait_settled(&hb).await;

    converge(&a, &b, &hb).await;
    assert_eq!(rows(&a.pool).await, rows(&b.pool).await, "converged");
    assert_eq!(
        rows(&b.pool).await[0].2.as_deref(),
        Some("b2"),
        "the newer local write wins"
    );
    assert_eq!(
        clock_of(&a, "tasks", "t1", "state").await,
        clock_of(&b, "tasks", "t1", "state").await,
        "same clock both sides"
    );
}

/// 254 P5 F2: a skewed batch for a settling table that becomes ready is
/// applied by the settle (the table is settled before the skew retry), not
/// parked again where nothing retries it until another batch touches the table.
#[tokio::test]
async fn a_skewed_change_for_a_settling_table_lands_in_its_settle() {
    let (a, b) = settle_sides().await;
    a.engine.advance_now(Duration::from_secs(10 * 60));
    let guard = b.engine.write_lock.lock().await;
    let hb = b.engine.attach_deferred(&b.pool, &["tasks"]).await.unwrap();
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, state) VALUES ('t1', 'x', 'todo')",
    )
    .await;
    let batch = a.handle.flush().await.unwrap().expect("a's batch");
    b.engine.apply_locked(&batch).await.unwrap();
    assert_eq!(skewed_count(&b).await, 1, "parked as skewed");
    // `b`'s clock catches up: the batch is ready when the settle retries it.
    b.engine.advance_now(Duration::from_secs(10 * 60));
    drop(guard);
    wait_settled(&hb).await;
    assert_eq!(skewed_count(&b).await, 0);
    assert_eq!(parked_count(&b).await, 0, "not parked again");
    assert_eq!(rows(&b.pool).await.len(), 1, "the row landed");
}

/// 254 P5 F3: what a settle applies reaches the feed (`seq` 0, the parked
/// entry's origin) before [`ReplicaHandle::settled`] returns, so start-time
/// readers that waited for it, and feed watchers, see it.
#[tokio::test]
async fn settle_publishes_what_it_applied() {
    let (a, b) = settle_sides().await;
    exec(
        &a.pool,
        "INSERT INTO tasks (id, title, state) VALUES ('t1', 'x', 'todo')",
    )
    .await;
    pump(&a, &b).await;
    assert!(parked_count(&b).await >= 1);
    let mut rx = b.engine.subscribe();
    let hb = b.engine.attach_deferred(&b.pool, &["tasks"]).await.unwrap();
    wait_settled(&hb).await;
    assert!(hb.is_settled());
    let mut found = false;
    while let Ok(batch) = rx.try_recv() {
        if batch.seq == 0
            && batch.origin == *a.engine.origin()
            && batch
                .changes
                .iter()
                .any(|c| c.table == "tasks" && c.pk == "t1")
        {
            found = true;
        }
    }
    assert!(found, "the parked insert was published once it landed");
}

/// 254 P5 F4: a settle that panics still settles its tables (they no longer
/// park), leaves nothing settling, and wakes `settled()` waiters.
#[tokio::test]
async fn a_panicking_settle_still_settles() {
    let (_a, b) = settle_sides().await;
    b.engine
        .settle_panics
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let hb = b.engine.attach_deferred(&b.pool, &["tasks"]).await.unwrap();
    wait_settled(&hb).await;
    assert!(b.engine.settled("tasks").is_some(), "settled");
    assert!(b.engine.settling_tables().is_empty(), "nothing settling");
    let stats = b.engine.stats().await.unwrap();
    assert_eq!((stats.settling_tables, stats.settling_ms), (0, 0));
    // The write lock was released by the unwind: a capture goes through.
    exec(
        &b.pool,
        "INSERT INTO tasks (id, title, state) VALUES ('t2', 'y', 'todo')",
    )
    .await;
    assert!(hb.flush().await.unwrap().is_some());
}

/// 254 P5 F7: a duplicate deferred attach fails without touching the first
/// one's settling state; stats report the settling tables meanwhile.
#[tokio::test]
async fn a_failed_duplicate_deferred_attach_keeps_the_settling_state() {
    let (_a, b) = settle_sides().await;
    let guard = b.engine.write_lock.lock().await;
    let hb = b.engine.attach_deferred(&b.pool, &["tasks"]).await.unwrap();
    let err = b
        .engine
        .attach_deferred(&b.pool, &["tasks"])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("already attached"), "{err:#}");
    assert!(b.engine.is_settling("tasks"), "still settling");
    assert_eq!(
        b.engine
            .settling_tables()
            .into_iter()
            .map(|(t, _)| t)
            .collect::<Vec<_>>(),
        ["tasks"]
    );
    assert_eq!(b.engine.stats().await.unwrap().settling_tables, 1);
    assert!(!hb.is_settled());
    drop(guard);
    wait_settled(&hb).await;
    assert!(!b.engine.is_settling("tasks"));
}

/// 254 P5 F6: the replica actor answers a deferred attach while a plain
/// attach waits for `write_lock` (held here as a settle would): attaches run
/// off the mailbox.
#[tokio::test]
async fn the_actor_answers_a_deferred_attach_while_write_lock_is_held() {
    use kameo::actor::Spawn as _;
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(&dir.path().join("replica.sqlite"))
        .await
        .unwrap();
    let rt = runtime::Runtime::new(Default::default(), dir.path().to_path_buf());
    let actor = crate::Replica::spawn(crate::Replica {
        rt,
        engine: engine.clone(),
        transport: None,
    });
    let p1 = open_pool(&dir.path().join("one.sqlite")).await;
    exec(
        &p1,
        "CREATE TABLE xs (id TEXT PRIMARY KEY, v TEXT, hlc TEXT)",
    )
    .await;
    let p2 = open_pool(&dir.path().join("two.sqlite")).await;
    exec(
        &p2,
        "CREATE TABLE ys (id TEXT PRIMARY KEY, v TEXT, hlc TEXT)",
    )
    .await;

    let guard = engine.write_lock.lock().await;
    let plain = {
        let actor = actor.clone();
        tokio::spawn(async move {
            actor
                .ask(crate::Attach {
                    pool: p1,
                    tables: vec!["xs".into()],
                })
                .await
                .is_ok()
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = std::time::Instant::now();
    let deferred = tokio::time::timeout(
        Duration::from_secs(1),
        actor.ask(crate::AttachDeferred {
            pool: p2,
            tables: vec!["ys".into()],
        }),
    )
    .await
    .expect("the actor is blocked behind the plain attach");
    assert!(deferred.is_ok(), "deferred attach failed");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(
        !plain.is_finished(),
        "the plain attach still waits for the lock"
    );
    drop(guard);
    assert!(plain.await.unwrap(), "the plain attach completes");
}
