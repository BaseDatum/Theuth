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

/// The timer task.
pub fn start(node: Arc<Node>, orphan_keep_days: u64) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(PRUNE_SECS)).await;
            match tick(&node.store, &node.me, orphan_keep_days).await {
                Ok(0) => {}
                Ok(n) => tracing::debug!("sessions: pruned {n} log rows"),
                Err(e) => tracing::warn!("sessions: prune: {e:#}"),
            }
        }
    })
}

/// One prune pass; returns the rows deleted.
pub async fn tick(store: &Store, me: &PeerId, orphan_keep_days: u64) -> anyhow::Result<u64> {
    tick_with_cap(store, me, orphan_keep_days, MAX_LOG_ROWS).await
}

/// [`tick`] with an explicit `max_log_rows` retention cap (exposed for tests).
pub(crate) async fn tick_with_cap(
    store: &Store,
    me: &PeerId,
    orphan_keep_days: u64,
    max_log_rows: i64,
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
    let below = acked.map_or(head, |a| a.min(head).max(min_floor));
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
        let store = Store::open(
            &dir.path().join("sessions.sqlite"),
            Some(me.clone().into()),
        )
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
        let pruned = tick_with_cap(&store, &me, 30, 3).await.unwrap();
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
}

