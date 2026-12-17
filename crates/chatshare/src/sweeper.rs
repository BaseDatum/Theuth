//! Expiry (251 §3 Close within 1 s): one task sleeps until the earliest live `expires_ms` and
//! ends due shares with `ended_by = expiry`; it re-arms on every create and end.

use std::sync::Arc;
use std::time::Duration;

use crate::engine::Engine;
use crate::model::ChatShareEndedBy;

/// Longest sleep without a re-check (clock changes, missed wakes).
const MAX_SLEEP: Duration = Duration::from_secs(300);

/// Run until `stop` fires.
pub async fn run(engine: Arc<Engine>, stop: tokio_util::sync::CancellationToken) {
    loop {
        let now = platform::time::now_ms();
        if let Ok(due) = engine.store.due(now).await {
            for id in due {
                if let Err(e) = engine.end(&id, ChatShareEndedBy::Expiry).await {
                    tracing::warn!("chatshare: expire {id}: {e:#}");
                }
            }
        }
        let next = engine.store.next_expiry().await.ok().flatten();
        let wait = next.map_or(MAX_SLEEP, |at| {
            Duration::from_millis(at.saturating_sub(platform::time::now_ms())).min(MAX_SLEEP)
        });
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = engine.wake.notified() => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

/// Publish `chatshare.presence` at most once a second per changed share.
pub async fn presence(engine: Arc<Engine>, stop: tokio_util::sync::CancellationToken) {
    let mut every = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = every.tick() => {}
        }
        for share in engine.presence.take_dirty() {
            engine.publish_presence(&share).await;
        }
    }
}
