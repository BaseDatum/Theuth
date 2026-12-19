//! Document sanitization mirroring `@danfessler/trellis` `sanitize()` 1:1.
//! Owned by lane `trellis-model`.

use crate::model::LayoutDocument;

/// Deduplicate panel IDs and view IDs, drop unknown types (when `is_known_type` returns `false`),
/// enforce at most one non-nested `StageNode`, clamp floating rects, normalize splits, fix
/// invalid `selected` tabs, and prune orphaned `views` map entries.
pub fn sanitize<F>(input: LayoutDocument, is_known_type: F) -> LayoutDocument
where
    F: Fn(&str) -> bool,
{
    todo!("trellis-model: sanitize")
}
