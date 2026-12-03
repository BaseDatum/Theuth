//! Parse, serialize, validate, and lay out `.scene3d` documents (design §4.2, contract §1–§2).
//!
//! Shared facade used by runtime tools (`scene3d_build`), Decks (`model_3d` sections),
//! inline chat/board fences, and the offscreen wgpu renderer.

pub mod layout;

use crate::limits::{MAX_ARTIFACT_SPEC_BYTES, MAX_SPEC_BYTES};
use crate::scene::{Scene3d, SpecError, ValidateOpts, validate_with_opts as scene_validate_with_opts};

pub use layout::{
    DEFAULT_LAYOUT_ITERATIONS, DEFAULT_LAYOUT_SEED, layout_graph, resolve_graph_layouts,
};

/// Parse inline JSON bytes (fence or Deck section) into a validated [`Scene3d`],
/// enforcing [`MAX_SPEC_BYTES`] (256 KiB).
pub fn parse(bytes: &[u8]) -> Result<Scene3d, SpecError> {
    parse_with_limit(bytes, MAX_SPEC_BYTES)
}

/// Parse a `.scene3d` artifact JSON blob into a validated [`Scene3d`],
/// enforcing [`MAX_ARTIFACT_SPEC_BYTES`] (1 MiB).
pub fn parse_artifact(bytes: &[u8]) -> Result<Scene3d, SpecError> {
    parse_with_limit(bytes, MAX_ARTIFACT_SPEC_BYTES)
}

/// Parse JSON bytes into a validated [`Scene3d`] with a caller-specified byte ceiling.
pub fn parse_with_limit(bytes: &[u8], max_bytes: usize) -> Result<Scene3d, SpecError> {
    if bytes.len() > max_bytes {
        return Err(SpecError::new(
            "",
            format!(
                "spec is {} bytes, exceeding cap of {max_bytes} bytes",
                bytes.len()
            ),
        ));
    }
    let scene: Scene3d = serde_json::from_slice(bytes)
        .map_err(|e| SpecError::new("", format!("invalid .scene3d JSON: {e}")))?;
    scene_validate_with_opts(
        &scene,
        ValidateOpts {
            require_graph_pos: false,
            max_bytes,
        },
    )?;
    Ok(scene)
}

/// Validate and serialize a [`Scene3d`] to compact JSON bytes, enforcing [`MAX_SPEC_BYTES`].
pub fn serialize(scene: &Scene3d) -> Result<Vec<u8>, SpecError> {
    serialize_with_limit(scene, MAX_SPEC_BYTES)
}

/// Validate and serialize a [`Scene3d`] for artifact storage, enforcing [`MAX_ARTIFACT_SPEC_BYTES`].
pub fn serialize_artifact(scene: &Scene3d) -> Result<Vec<u8>, SpecError> {
    serialize_with_limit(scene, MAX_ARTIFACT_SPEC_BYTES)
}

/// Validate and serialize a [`Scene3d`] to JSON bytes under `max_bytes`.
pub fn serialize_with_limit(scene: &Scene3d, max_bytes: usize) -> Result<Vec<u8>, SpecError> {
    validate(scene)?;
    let bytes = serde_json::to_vec(scene)
        .map_err(|e| SpecError::new("", format!("serialize .scene3d failed: {e}")))?;
    if bytes.len() > max_bytes {
        return Err(SpecError::new(
            "",
            format!(
                "serialized spec is {} bytes, exceeding cap of {max_bytes} bytes",
                bytes.len()
            ),
        ));
    }
    Ok(bytes)
}

/// Validate a parsed [`Scene3d`] document for interactive viewer, Deck, or fence use (contract §2).
pub fn validate(scene: &Scene3d) -> Result<(), SpecError> {
    crate::scene::validate(scene)
}

/// Validate a parsed [`Scene3d`] requiring explicit graph node positions.
pub fn validate_for_png(scene: &Scene3d) -> Result<(), SpecError> {
    crate::scene::validate_for_png(scene)
}

/// Validate a parsed [`Scene3d`] with explicit [`ValidateOpts`].
pub fn validate_with_opts(scene: &Scene3d, opts: ValidateOpts) -> Result<(), SpecError> {
    scene_validate_with_opts(scene, opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Camera, CameraMode, Color, Layer, PointsLayer, SCENE_VERSION};

    fn minimal_scene() -> Scene3d {
        Scene3d {
            v: SCENE_VERSION,
            title: Some("Roundtrip".into()),
            camera: Camera {
                mode: CameraMode::Perspective,
                target: [0.0, 0.0, 0.0],
                distance: 4.0,
                yaw: 35.0,
                pitch: 18.0,
                fov: Some(42.0),
            },
            axes: None,
            layers: vec![Layer::Points(PointsLayer {
                points: vec![[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]],
                color: Color::Hex("#7fb2ff".into()),
                size: Some(4.0),
                label: Some("pts".into()),
                opacity: None,
            })],
            legend: None,
            caption: None,
        }
    }

    #[test]
    fn roundtrip_serialize_and_parse() {
        let s = minimal_scene();
        let bytes = serialize(&s).expect("serialize");
        let parsed = parse(&bytes).expect("parse");
        assert_eq!(parsed, s);
    }

    #[test]
    fn enforces_byte_cap() {
        let s = minimal_scene();
        let bytes = serialize(&s).expect("serialize");
        let err = parse_with_limit(&bytes, 10).expect_err("must reject oversize");
        assert_eq!(err.at, "");
        assert!(err.msg.contains("exceeding cap"));
    }
}
