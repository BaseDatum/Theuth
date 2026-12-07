//! Log pruning (68 §6, 67 loose ends 2.4): every [`PRUNE_SECS`] the log
//! drops rows every known peer has acked — `seq < min(session_cursors(me,
//! peer))`; the row at the lowest cursor stays, so a frame can start with it
//! as the anchor across a hole right after it (`sync::ship_log`) — and, with
//! no known peer, everything but the head row: a peer without a cursor
//! bootstraps from a snapshot built on demand from the live tables, so a
//! solo engine's log is dead weight. The head row always stays:
//! `Store::open` seeds `seq` and the clock from `MAX(seq)`/`MAX(hlc)`, and a
//! restart at seq 1 would collide with every peer's cursor. Orphaned rows
//! are kept `orphan_keep_days` (68 §4.3) and then dropped.
//!
//! ## Chunked snapshot pin
//!
//! Normally, a lagging or offline peer cursor cannot retain more than
//! [`MAX_LOG_ROWS`] rows behind `head`, after which pruning advances past it
//! and the peer catches up via snapshot sync. While a chunked snapshot of
//! `me` is actively shipping or awaiting a reconnect to resume, however, the
//! sender pins the prune floor at the snapshot's `start_seq` (`S0`) in
//! [`Node`](crate::sync::Node) memory so `session_log` is not pruned past
//! `S0` mid-copy (otherwise the post-snapshot `ship_log(after = S0)` or a
//! mid-copy resume would fail and restart from zero). Each pin is refreshed
//! on every acked chunk, cleared on completion, expired after
//! [`SNAPSHOT_PIN_TTL`] without progress, and dropped with a warning if
//! `head - start_seq` exceeds [`SNAPSHOT_PIN_MAX_ROWS`].

use std::sync::Arc;
use std::time::Duration;

use agent::store::Store;
use replica::PeerId;
use tokio::task::JoinHandle;

use crate::sync::Node;

/// Prune period.
pub const PRUNE_SECS: u64 = 600;

/// Hard cap on retained `session_log` rows per local engine: if a stale,
/// unpaired, or long-offline peer cursor falls more than this many rows behind
/// `head`, pruning advances past it and that peer catches up via snapshot sync
/// (`sync::ship_log` falls back to `send_snapshot` when the cursor anchor is gone).
pub const MAX_LOG_ROWS: i64 = 10_000;

/// Maximum idle time without a chunk ack before an in-progress or resumable
/// chunked snapshot's `session_log` pin expires. Bounds log retention if a
/// peer vanishes mid-snapshot while still letting a peer that reconnects
/// within an hour resume from its durable cursor.
pub const SNAPSHOT_PIN_TTL: Duration = Duration::from_secs(60 * 60);

/// Hard safety ceiling on rows retained by an active chunked-snapshot pin
/// (`head - start_seq`). Even if a peer trickles chunk acks slowly, once the
/// origin's log grows this far past `start_seq` the pin is dropped with a
/// warning so `session_log` can never grow unbounded.
///
/// 2,000,000 rows covers ~6x the 330k-row backlog seen on busy hubs and an
/// hour of sustained ~500 rows/s writes, while capping worst-case SQLite log
/// growth to a few GiB.
pub const SNAPSHOT_PIN_MAX_ROWS: i64 = 2_000_000;

/// The timer task.
pub fn start(node: Arc<Node>, orphan_keep_days: u64) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(PRUNE_SECS)).await;
            match tick_node(&node, orphan_keep_days).await {
                Ok(0) => {}
                Ok(n) => tracing::debug!("sessions: pruned {n} log rows"),
                Err(e) => tracing::warn!("sessions: prune: {e:#}"),
            }
        }
    })
}

/// One prune pass for `node`, honoring active chunked-snapshot pins; returns
/// the rows deleted.
pub async fn tick_node(node: &Node, orphan_keep_days: u64) -> anyhow::Result<u64> {
    tick_with_cap(
        &node.store,
        &node.me,
        orphan_keep_days,
        MAX_LOG_ROWS,
        Some(node),
    )
    .await
}

/// One prune pass without node-level snapshot pins; returns the rows deleted.
pub async fn tick(store: &Store, me: &PeerId, orphan_keep_days: u64) -> anyhow::Result<u64> {
    tick_with_cap(store, me, orphan_keep_days, MAX_LOG_ROWS, None).await
}

/// Prune pass with an explicit `max_log_rows` retention cap and optional
/// [`Node`] whose active chunked-snapshot pins hold back pruning past
/// `start_seq` (exposed for tests).
pub(crate) async fn tick_with_cap(
    store: &Store,
    me: &PeerId,
    orphan_keep_days: u64,
    max_log_rows: i64,
    node: Option<&Node>,
) -> anyhow::Result<u64> {
    // Committed head: a seq still in flight (or given back) is not a row.
    let head = store.log_head();
    let acked = store
        .cursors()
        .await?
        .into_iter()
        .filter(|c| c.origin == me.0 && !c.peer.is_empty())
        .map(|c| c.seq)
        .min();
    // `prune_log_below(n)` deletes `seq < n`; never past the head, and never
    // let a lagging/offline peer cursor pin more than `max_log_rows` rows.
    let min_floor = head.saturating_sub(max_log_rows.max(0)).max(0);
    let mut below = acked.map_or(head, |a| a.min(head).max(min_floor));
    // Active or resumable chunked snapshots of `me` pin the prune floor at
    // their `start_seq`, even past `max_log_rows`, while fresh and within
    // `SNAPSHOT_PIN_MAX_ROWS`.
    if let Some(pin) =
        node.and_then(|n| n.snapshot_pin_floor(head, SNAPSHOT_PIN_TTL, SNAPSHOT_PIN_MAX_ROWS))
    {
        below = below.min(pin.max(0));
    }
    let mut n = store.prune_log_below(below).await?;
    let keep_ms = orphan_keep_days.saturating_mul(24 * 60 * 60 * 1000);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    n += store
        .prune_orphans_before(now.saturating_sub(keep_ms))
        .await?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lagging_peer_cursor_does_not_pin_log_past_cap() {
        let dir = tempfile::tempdir().unwrap();
        let me = PeerId("me".into());
        let store = Store::open(&dir.path().join("sessions.sqlite"), Some(me.clone().into()))
            .await
            .unwrap();

        // Create 8 sessions so `session_log` has >= 8 rows.
        for _ in 0..8 {
            store
                .create_session(runtime::SessionId::new(), "m", None, None, None)
                .await
                .unwrap();
        }
        let head = store.log_head();
        assert!(head >= 8, "head={head}");

        // Register a stale/offline peer pinned at seq 1.
        store.set_cursor(&me.0, "offline-peer", 1).await.unwrap();

        // With cap = 3, pruning advances to `head - 3` instead of staying pinned at 1.
        let pruned = tick_with_cap(&store, &me, 30, 3, None).await.unwrap();
        assert!(pruned > 0, "expected rows pruned past stale peer cursor");

        let rows = store.log_page(0, 100).await.unwrap();
        assert!(
            rows.len() <= 4,
            "expected at most cap + 1 rows remaining, got {}",
            rows.len()
        );
        // The head row is always retained.
        assert_eq!(rows.last().map(|r| r.seq), Some(head));
    }

    #[tokio::test]
    async fn snapshot_pin_exceeding_safety_ceiling_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let me = PeerId("me".into());
        let store = Store::open(&dir.path().join("sessions.sqlite"), Some(me.clone().into()))
            .await
            .unwrap();
        let node = Node::new(store.clone(), None, Duration::from_secs(60));
        node.set_snapshot_pin_max_rows(8);

        for _ in 0..3 {
            store
                .create_session(runtime::SessionId::new(), "m", None, None, None)
                .await
                .unwrap();
        }
        let s0 = store.log_head();
        let remote = PeerId("peer".into());
        node.pin_snapshot(&remote, u64::try_from(s0).unwrap());

        // Grow log by 6 rows (> cap=3, <= ceiling=8): pin holds back prune.
        for _ in 0..6 {
            store
                .create_session(runtime::SessionId::new(), "m", None, None, None)
                .await
                .unwrap();
        }
        tick_with_cap(&store, &me, 30, 3, Some(node.as_ref()))
            .await
            .unwrap();
        let kept = store.log_page(0, 100).await.unwrap();
        assert_eq!(kept.first().map(|r| r.seq), Some(s0));
        assert_eq!(node.snapshot_pin(&remote), Some(u64::try_from(s0).unwrap()));

        // Grow log by 4 more rows (head - s0 == 10 > ceiling=8): safety ceiling
        // drops the pin and pruning advances to `head - 3`.
        for _ in 0..4 {
            store
                .create_session(runtime::SessionId::new(), "m", None, None, None)
                .await
                .unwrap();
        }
        let head = store.log_head();
        let pruned = tick_with_cap(&store, &me, 30, 3, Some(node.as_ref()))
            .await
            .unwrap();
        assert!(pruned > 0, "expected prune past dropped ceiling pin");
        assert_eq!(node.snapshot_pin(&remote), None);
        let rows = store.log_page(0, 100).await.unwrap();
        assert!(rows.len() <= 4, "got {} rows", rows.len());
        assert_eq!(rows.last().map(|r| r.seq), Some(head));
    }
}
