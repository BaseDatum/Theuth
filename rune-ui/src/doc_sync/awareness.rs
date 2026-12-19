//! Remote awareness / presence cursors for `doc_awareness` frames.
//!
//! Owned by lane `doc-sync`.

use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeerPresence {
    pub client_id: String,
    pub name: String,
    pub color: Option<String>,
    pub cursor_block: Option<String>,
    pub cursor_xy: Option<(f32, f32)>,
    pub last_seen_ms: f64,
}

#[derive(Clone, Debug, Default)]
pub struct RemoteAwareness {
    pub peers: BTreeMap<String, PeerPresence>,
}

/// Broadcast local awareness JSON payload via `methods::DocAwareness`.
pub fn broadcast_awareness(_s: &mut crate::app::State, _doc_id: &str, _payload: serde_json::Value) {
    todo!("lane doc-sync: call methods::DocAwareness")
}
