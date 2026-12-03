//! Parse, serialize, validate, and lay out `.scene3d` documents (design §4.2, contract §1–§2).
//!
//! Re-exported from leaf crate [`theuth_3d_spec`] so `surface`, `decks`, and `theuth-3d`
//! share a single canonical implementation without a crate cycle.

pub use theuth_3d_spec::layout;
pub use theuth_3d_spec::spec::*;
