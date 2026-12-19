//! Multi-select range and toggle selection math (`crates/desktop/ui/src/lib/selection.ts`).
//!
//! Owned by the `sidebar-store` lane.

#![allow(dead_code, unused_variables)]

use std::collections::BTreeSet;

/// Compute the next `(selected_ids, anchor_id)` after clicking `clicked` with `shift` / `meta` modifiers.
pub fn next_selection(
    current: &BTreeSet<String>,
    anchor: Option<&str>,
    clicked: &str,
    ordered_ids: &[String],
    shift: bool,
    meta: bool,
) -> (BTreeSet<String>, Option<String>) {
    todo!("sidebar-store: next_selection")
}
