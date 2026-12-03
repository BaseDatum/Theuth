// 236-STUB(P3): minimal parse/validate facade owned by P3; keeps P0/P1 compiling.

//! Parse and validate `.scene3d` documents (stub for P3).

use crate::limits::MAX_SPEC_BYTES;
use crate::scene::{Scene3d, SpecError, ValidateOpts, validate_with_opts};

/// Parse JSON bytes into a validated [`Scene3d`].
pub fn parse(bytes: &[u8]) -> Result<Scene3d, SpecError> {
    parse_with_limit(bytes, MAX_SPEC_BYTES)
}

/// Parse JSON bytes into a validated [`Scene3d`] with a caller-specified byte ceiling.
pub fn parse_with_limit(bytes: &[u8], max_bytes: usize) -> Result<Scene3d, SpecError> {
    if bytes.len() > max_bytes {
        return Err(SpecError::new(
            "",
            format!("spec is {} bytes, exceeding cap of {max_bytes} bytes", bytes.len()),
        ));
    }
    let scene: Scene3d = serde_json::from_slice(bytes)
        .map_err(|e| SpecError::new("", format!("invalid .scene3d JSON: {e}")))?;
    validate_with_opts(
        &scene,
        ValidateOpts {
            require_graph_pos: false,
            max_bytes,
        },
    )?;
    Ok(scene)
}

/// Validate a parsed [`Scene3d`].
pub fn validate(scene: &Scene3d) -> Result<(), SpecError> {
    crate::scene::validate(scene)
}
