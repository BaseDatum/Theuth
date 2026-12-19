//! Lingering finished-root tracking (keeps completed chats in `Active` at 70% opacity for 8s).
//!
//! Owned by the `sidebar-store` lane.

use std::collections::BTreeMap;

/// Duration a finished chat stays in the `Active` section before fading back to its project/date group.
pub const LINGER_MS: u64 = 8_000;

/// Remove entries whose `expires_at_ms <= now_ms`. Returns `true` if any entry was removed.
pub fn prune_lingering(lingering: &mut BTreeMap<String, u64>, now_ms: u64) -> bool {
    let before = lingering.len();
    lingering.retain(|_, expires_at| *expires_at > now_ms);
    lingering.len() != before
}
