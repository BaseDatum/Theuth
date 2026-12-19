//! Multi-select range and toggle selection math (`crates/desktop/ui/src/lib/selection.ts`).
//!
//! Owned by the `sidebar-store` lane.

use std::collections::BTreeSet;

/// Compute the next `(selected_ids, anchor_id)` after clicking `clicked` with `shift` / `meta` modifiers.
///
/// - Plain click (`!shift && !meta`): clears selection and anchor.
/// - Shift click (`shift`): adds the inclusive range between `anchor` (or `clicked` if none) and `clicked`
///   within `ordered_ids`, preserving `anchor` (or setting it to `clicked` when previously `None`).
///   Falls back to toggling `clicked` when either endpoint is absent from `ordered_ids`.
/// - Cmd/Ctrl click (`meta`): toggles `clicked` in the current selection and updates `anchor` to `clicked`.
pub fn next_selection(
    current: &BTreeSet<String>,
    anchor: Option<&str>,
    clicked: &str,
    ordered_ids: &[String],
    shift: bool,
    meta: bool,
) -> (BTreeSet<String>, Option<String>) {
    if !shift && !meta {
        return (BTreeSet::new(), None);
    }

    if shift {
        let start_id = anchor.unwrap_or(clicked);
        let a = ordered_ids.iter().position(|id| id.as_str() == start_id);
        let b = ordered_ids.iter().position(|id| id.as_str() == clicked);
        if let (Some(a), Some(b)) = (a, b) {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            let mut next = current.clone();
            for id in &ordered_ids[lo..=hi] {
                next.insert(id.clone());
            }
            return (next, Some(start_id.to_owned()));
        }
    }

    let mut next = current.clone();
    if !next.remove(clicked) {
        next.insert(clicked.to_owned());
    }
    (next, Some(clicked.to_owned()))
}
