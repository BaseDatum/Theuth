//! Port of `AttentionBadge` (`crates/desktop/ui/src/components/hud/AttentionBadge.tsx`).
//!
//! Shows stopped-lane attention count (amber/danger pill in expanded sidebar, compact badge in rail).
//! Owned by the `sidebar-shell` lane.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

/// Attention badge rendered on the Inbox nav row (`compact = false`) or rail icon (`compact = true`).
pub fn attention_badge(s: &State, cx: &mut Cx<State>, compact: bool) -> Option<El> {
    todo!("sidebar-shell: attention_badge")
}
