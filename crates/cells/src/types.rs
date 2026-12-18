//! The wire types of design doc 171 §15.1–15.3 live in the `cells-types` crate (design doc 253
//! row 1.4: crates that only read them do not wait on the cells body); re-exported here so
//! `cells::types::*` and `cells::*` paths are unchanged.

pub use cells_types::*;
