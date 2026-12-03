//! Pure `.scene3d` interchange types, caps, validator, and deterministic graph layout
//! (design doc 236, contract §2).
//!
//! Leaf crate with zero rendering, artifact, or modeling-kernel dependencies so `surface`,
//! `decks`, and `theuth-3d` share one canonical implementation without a crate cycle.

pub mod layout;
pub mod limits;
pub mod scene;
pub mod spec;
pub mod validate;

pub use limits::*;
pub use scene::*;
pub use validate::{SpecError, ValidateOpts, validate, validate_for_png, validate_with_opts};
