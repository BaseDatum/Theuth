//! Offline/in-flight Yjs update queue with merge & retry (`crates/desktop/ui/src/lib/doc/queue.ts`).
//!
//! Owned by lane `doc-sync`.

#[derive(Clone, Debug)]
pub struct PendingUpdate {
    pub seq: u64,
    pub bytes: Vec<u8>,
    pub queued_at_ms: f64,
}

/// Merge queued Yjs V1 updates into a single update via `yrs::merge_updates_v1`.
pub fn merge_pending(_updates: &[PendingUpdate]) -> Option<Vec<u8>> {
    todo!("lane doc-sync: merge Yjs V1 updates")
}

/// Encode raw Yjs update bytes to standard base64 for `methods::DocUpdate`.
pub fn encode_update_b64(_bytes: &[u8]) -> String {
    todo!("lane doc-sync: base64 encode")
}

/// Decode base64 Yjs update payload from `doc_open` / `doc_subscribe`.
pub fn decode_update_b64(_b64: &str) -> Result<Vec<u8>, String> {
    todo!("lane doc-sync: base64 decode")
}
