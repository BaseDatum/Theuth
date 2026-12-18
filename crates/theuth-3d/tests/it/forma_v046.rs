//! Tests for the forma v0.4.6 upgrade, Part UVs/normals/materials propagation,
//! coplanar/grazing-faces booleans, and raised segment caps / `tol=`.

use std::sync::Arc;

use artifact::{ArtifactActor, State, Stores};
use kameo::actor::Spawn as _;
use runtime::{Runtime, SessionId};
use tempfile::TempDir;
use theuth_3d::backend::{Dialect, EvalOpts, FormaKernel, Format, Kernel};
use theuth_3d::eval::ThreeD;
use theuth_3d::limits::ThreeDConfig;
use theuth_3d::scene::{BBox, Material, Model, Part, Unit};
use theuth_3d::tools::{ModelEvalArgs, ModelEvalTool, Receipt};
use theuth_3d::validate_gltf::validate_glb;
use tools::{SessionResources, Tool, ToolCx};

/// Extract the parsed glTF 2.0 JSON chunk and raw BIN chunk from a `.glb` byte slice.
fn parse_glb(glb: &[u8]) -> (serde_json::Value, &[u8]) {
    assert!(glb.len() >= 20, "GLB too short: {} bytes", glb.len());
    assert_eq!(&glb[0..4], b"glTF", "GLB magic mismatch");
    let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    assert_eq!(&glb[16..20], b"JSON", "missing JSON chunk");
    let json_end = 20 + json_len;
    let json: serde_json::Value =
        serde_json::from_slice(&glb[20..json_end]).expect("valid glTF JSON");

    let bin = if json_end + 8 <= glb.len() {
        let bin_len = u32::from_le_bytes(glb[json_end..json_end + 4].try_into().unwrap()) as usize;
        assert_eq!(
            &glb[json_end + 4..json_end + 8],
            b"BIN\0",
            "missing BIN chunk"
        );
        &glb[json_end + 8..json_end + 8 + bin_len]
    } else {
        &[]
    };
    (json, bin)
}

/// Extract the UTF-8 contents of `3D/3dmodel.model` from an uncompressed 3MF OPC ZIP archive.
fn extract_3mf_model_xml(zip: &[u8]) -> String {
    assert!(zip.starts_with(b"PK\x03\x04"), "3MF ZIP magic missing");
    let mut off = 0usize;
    while off + 30 <= zip.len() && &zip[off..off + 4] == b"PK\x03\x04" {
        let comp_len = u32::from_le_bytes(zip[off + 18..off + 22].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(zip[off + 26..off + 28].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(zip[off + 28..off + 30].try_into().unwrap()) as usize;
        let name_start = off + 30;
        let data_start = name_start + name_len + extra_len;
        let name = std::str::from_utf8(&zip[name_start..name_start + name_len]).unwrap();
        let data = &zip[data_start..data_start + comp_len];
        if name == "3D/3dmodel.model" {
            return std::str::from_utf8(data).unwrap().to_owned();
        }
        off = data_start + comp_len;
    }
    panic!("3D/3dmodel.model entry not found in 3MF archive");
}

/// (b) Coplanar / grazing-faces boolean that failed on cad5b459 (v0.4.2) passes on v0.4.6.
///
/// Two round cylinders of identical radius (450 mm) with slightly different facet counts
/// (120 vs 122 sides) have grazing near-coplanar side walls; on cad5b459, the mismatch between
/// the classifier's coplanar threshold (`1e-5`) and the splitter's (`1e-6`) left open strips
/// rejected by strict manifold mode.
#[test]
fn coplanar_kissing_faces_boolean_passes_strict() {
    let kernel = FormaKernel::new();
    let script = r#"
units("mm")
a = cyl(450, 100, segs=120)
b = cyl(450, 300, segs=122)
res = a | intersect(b)
del("a")
del("b")
"#;
    let opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };
    let out = kernel
        .eval_observed(script, Dialect::Pipe, &opts)
        .expect("coplanar/grazing-faces cylinder intersection must pass strict manifold on v0.4.6");
    assert_eq!(out.model.parts.len(), 1);
    let obs = out.observation.as_deref().unwrap_or("");
    assert!(obs.contains("WT=ok"), "expected watertight result: {obs}");
    assert!(
        obs.contains("NM=0"),
        "expected zero non-manifold edges: {obs}"
    );
    assert!(obs.contains("B=0"), "expected zero boundary edges: {obs}");
}

/// (c) A model using `unwrap()` carries UVs through `Part` into the exported GLB as `TEXCOORD_0`.
///
/// Red on the old `Part` (which dropped face UVs in `polymesh_to_part`, causing forma v0.4.6's
/// GLB writer to omit `TEXCOORD_0`).
#[test]
fn unwrap_exports_texcoord_0_in_glb() {
    let kernel = FormaKernel::new();
    let model = kernel
        .eval(
            "p = box(2, 2, 2) | unwrap()",
            Dialect::Pipe,
            &EvalOpts::default(),
        )
        .expect("unwrap eval");
    assert_eq!(model.parts.len(), 1);
    assert!(
        model.parts[0].uvs.is_some(),
        "Part must retain unwrapped UVs from forma"
    );
    assert!(
        model.parts[0].normals.is_some(),
        "Part must retain normals from forma"
    );

    let glb = kernel.export(&model, Format::Glb).expect("glb export");
    let (json, bin) = parse_glb(&glb);
    let prim = &json["meshes"][0]["primitives"][0];
    let attrs = &prim["attributes"];
    assert!(
        attrs.get("NORMAL").is_some(),
        "GLB primitive missing NORMAL accessor: {attrs}"
    );
    let uv_acc_idx = attrs
        .get("TEXCOORD_0")
        .and_then(|v| v.as_u64())
        .unwrap_or_else(|| panic!("GLB primitive missing TEXCOORD_0 after unwrap(): {attrs}"))
        as usize;

    let acc = &json["accessors"][uv_acc_idx];
    assert_eq!(acc["type"].as_str(), Some("VEC2"));
    assert_eq!(acc["componentType"].as_u64(), Some(5126));
    let count = acc["count"].as_u64().unwrap() as usize;
    assert!(
        count >= 24,
        "expected >= 24 UV vertices for unwrapped box, got {count}"
    );

    let bv_idx = acc["bufferView"].as_u64().unwrap() as usize;
    let bv = &json["bufferViews"][bv_idx];
    let byte_offset = bv["byteOffset"].as_u64().unwrap() as usize;
    let byte_length = bv["byteLength"].as_u64().unwrap() as usize;
    assert_eq!(byte_length, count * 8);

    let uv_bytes = &bin[byte_offset..byte_offset + byte_length];
    let mut non_zero = false;
    for chunk in uv_bytes.as_chunks::<8>().0 {
        let u = f32::from_le_bytes(chunk[0..4].try_into().unwrap());
        let v = f32::from_le_bytes(chunk[4..8].try_into().unwrap());
        assert!(u.is_finite() && v.is_finite(), "non-finite UV: ({u}, {v})");
        assert!(
            (-1e-3..=1.001).contains(&u) && (-1e-3..=1.001).contains(&v),
            "unwrapped UV outside [0, 1]: ({u}, {v})"
        );
        if u > 1e-4 || v > 1e-4 {
            non_zero = true;
        }
    }
    assert!(non_zero, "unwrapped UVs should not all be zero");

    // Without unwrap(), GLB must omit TEXCOORD_0.
    let plain = kernel
        .eval("p = box(2, 2, 2)", Dialect::Pipe, &EvalOpts::default())
        .expect("plain box eval");
    assert!(plain.parts[0].uvs.is_none());
    let plain_glb = kernel.export(&plain, Format::Glb).expect("plain glb");
    let (plain_json, _) = parse_glb(&plain_glb);
    assert!(
        plain_json["meshes"][0]["primitives"][0]["attributes"]
            .get("TEXCOORD_0")
            .is_none(),
        "GLB without unwrap() must not emit TEXCOORD_0"
    );
}

/// (d1) Raised segment cap patch holds on v0.4.6 (segs > 128 honoured; segs > 4096 clamped to 4096).
#[test]
fn raised_segment_cap_holds() {
    let kernel = FormaKernel::new();
    let opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };

    let out = kernel
        .eval_observed("c = cyl(1, 1, segs=512)", Dialect::Pipe, &opts)
        .expect("cyl(segs=512) must pass strict without clamping");
    assert!(
        out.warnings.is_empty(),
        "unexpected warnings on segs=512: {:?}",
        out.warnings
    );
    // 512 side quads (1024 tris) + 2 caps of (512 - 2) tris each = 2044 tris.
    assert_eq!(out.model.total_faces(), 512 * 2 + 2 * (512 - 2));

    let clamped = kernel
        .eval_observed("hi = cyl(1, 1, segs=99999)", Dialect::Pipe, &opts)
        .expect("cyl(segs=99999) clamps to 4096");
    assert!(
        clamped
            .warnings
            .iter()
            .any(|w| w.contains("cyl: segs=99999 clamped to 4096")),
        "expected clamp warning naming 4096, got {:?}",
        clamped.warnings
    );
    assert_eq!(clamped.model.total_faces(), 4096 * 2 + 2 * (4096 - 2));
}

/// (d2) Chord-tolerance `tol=` patch holds on v0.4.6.
#[test]
fn chord_tolerance_tol_holds() {
    let kernel = FormaKernel::new();
    let opts = EvalOpts {
        strict_manifold: true,
        ..EvalOpts::default()
    };

    // cyl(r=1, h=1, tol=0.0001) -> segs = ceil(pi / acos(1 - 0.0001)) = 223.
    let expected_segs = (std::f64::consts::PI / (1.0_f64 - 0.0001).acos()).ceil() as usize;
    assert_eq!(expected_segs, 223);
    let out = kernel
        .eval_observed("c = cyl(1, 1, tol=0.0001)", Dialect::Pipe, &opts)
        .expect("cyl(tol=0.0001) must succeed");
    assert!(
        out.warnings.is_empty(),
        "unexpected warnings on tol=0.0001: {:?}",
        out.warnings
    );
    assert_eq!(
        out.model.total_faces(),
        expected_segs * 2 + 2 * (expected_segs - 2)
    );

    let err = kernel
        .eval("c = cyl(1, 1, tol=0)", Dialect::Pipe, &opts)
        .unwrap_err();
    assert!(
        err.to_string().contains("tol"),
        "expected tol validation error, got {err}"
    );
}

/// OBJ export writes `vt`, `vn`, and `usemtl` when present, while a plain `Part` with
/// `uvs: None` and `normals: None` exports plain `v` + `f v1 v2 v3` unchanged.
#[test]
fn obj_export_writes_vt_vn_usemtl_and_plain_part_unchanged() {
    let kernel = FormaKernel::new();
    let model = kernel
        .eval(
            r#"p = box(2, 2, 2) | unwrap() | mat("copper", color=(0.8, 0.4, 0.2), metallic=0.9, roughness=0.3)"#,
            Dialect::Pipe,
            &EvalOpts::default(),
        )
        .expect("copper unwrapped box");
    let obj = kernel.export(&model, Format::Obj).expect("obj export");
    let text = std::str::from_utf8(&obj).expect("utf8 obj");
    assert!(text.contains("\nvt "), "OBJ missing vt lines:\n{text}");
    assert!(text.contains("\nvn "), "OBJ missing vn lines:\n{text}");
    assert!(
        text.contains("\nusemtl copper\n"),
        "OBJ missing usemtl copper:\n{text}"
    );
    assert!(
        text.lines()
            .any(|l| l.starts_with("f ") && l.contains('/') && !l.contains("//")),
        "OBJ missing f v/vt/vn faces"
    );

    // Plain Part with no UVs, no normals, default material must export identically to before.
    let plain = Model {
        parts: vec![Part {
            name: "tri".to_owned(),
            verts: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            indices: vec![0, 1, 2],
            uvs: None,
            normals: None,
            material: Material::default(),
            materials: Vec::new(),
            face_materials: None,
            brep: None,
        }],
        unit: Unit::Metre,
        bbox: BBox {
            min: [0.0, 0.0, 0.0],
            max: [1.0, 1.0, 0.0],
        },
        source: None,
    };
    let plain_obj = kernel.export(&plain, Format::Obj).expect("plain obj");
    let plain_text = std::str::from_utf8(&plain_obj).expect("utf8");
    assert!(!plain_text.contains("\nvt "), "plain OBJ must not emit vt");
    assert!(!plain_text.contains("\nvn "), "plain OBJ must not emit vn");
    assert!(
        !plain_text.contains("usemtl"),
        "plain default OBJ must not emit usemtl"
    );
    assert!(
        plain_text.contains("\nf 1 2 3\n"),
        "plain OBJ face syntax changed:\n{plain_text}"
    );

    // Plain Part without UVs/normals must export GLB with POSITION + NORMAL and no TEXCOORD_0.
    let plain_glb = kernel.export(&plain, Format::Glb).expect("plain glb");
    let (plain_json, _) = parse_glb(&plain_glb);
    let attrs = &plain_json["meshes"][0]["primitives"][0]["attributes"];
    assert!(attrs.get("POSITION").is_some());
    assert!(attrs.get("NORMAL").is_some());
    assert!(attrs.get("TEXCOORD_0").is_none());
}

/// 3MF export writes per-part and per-face materials as `<basematerials>`, and GLB preserves
/// multi-material parts.
#[test]
fn per_part_and_per_face_materials_reach_glb_obj_and_3mf() {
    let kernel = FormaKernel::new();
    let script = r#"
units("mm")
body = box(20, 20, 10, z0=0)
  | mat("slate", color=(0.2, 0.2, 0.25), metallic=0.1, roughness=0.7)
  | mat("top_red", color=(1.0, 0.0, 0.0), metallic=0.2, roughness=0.4, faces=top)
cap = box(10, 10, 5, z0=10)
  | mat("cobalt", color=(0.0, 0.2, 1.0), metallic=0.8, roughness=0.2)
"#;
    let model = kernel
        .eval(script, Dialect::Pipe, &EvalOpts::default())
        .expect("multi-material eval");
    assert_eq!(model.parts.len(), 2);

    // GLB: all 3 materials present and referenced.
    let glb = kernel.export(&model, Format::Glb).expect("glb");
    let (json, _) = parse_glb(&glb);
    let mat_names: Vec<&str> = json["materials"]
        .as_array()
        .expect("materials array")
        .iter()
        .filter_map(|m| m["name"].as_str())
        .collect();
    assert!(mat_names.contains(&"slate"), "missing slate: {mat_names:?}");
    assert!(
        mat_names.contains(&"top_red"),
        "missing top_red: {mat_names:?}"
    );
    assert!(
        mat_names.contains(&"cobalt"),
        "missing cobalt: {mat_names:?}"
    );

    // OBJ: all 3 materials emitted via usemtl.
    let obj = kernel.export(&model, Format::Obj).expect("obj");
    let obj_str = std::str::from_utf8(&obj).unwrap();
    assert!(obj_str.contains("usemtl slate"));
    assert!(obj_str.contains("usemtl top_red"));
    assert!(obj_str.contains("usemtl cobalt"));

    // 3MF: <basematerials> carries all 3 materials with hex colours and pid/pindex/p1.
    let threemf = kernel.export(&model, Format::ThreeMf).expect("3mf");
    let xml = extract_3mf_model_xml(&threemf);
    assert!(
        xml.contains(r#"<basematerials id="1">"#),
        "missing basematerials: {xml}"
    );
    assert!(xml.contains(r#"name="slate""#), "missing slate base: {xml}");
    assert!(
        xml.contains(r#"name="top_red" displaycolor="#),
        "missing top_red base: {xml}"
    );
    assert!(
        xml.contains(r#"name="cobalt" displaycolor="#),
        "missing cobalt base: {xml}"
    );
    assert!(
        xml.contains(r#"pid="1" pindex="#),
        "missing object pid/pindex: {xml}"
    );
    assert!(
        xml.contains(r#"pid="1" p1="#),
        "missing per-triangle p1: {xml}"
    );
}

/// Cross-check: an `unwrap()` model with multiple PBR materials (including per-face `face_materials`
/// and multiple parts) evaluated through `model_eval` produces a model-native GLB with `TEXCOORD_0`,
/// `NORMAL`, and `materials.len() >= 2` that passes `validate_glb` with 0 errors.
#[tokio::test]
async fn unwrap_multi_material_model_eval_glb_passes_validate_glb() {
    let dir = TempDir::new().expect("tempdir");
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let state = Arc::new(
        State::open(dir.path(), rt, Vec::new())
            .await
            .expect("state"),
    );
    let stores = Arc::new(Stores::new(state));
    let actor = ArtifactActor::spawn(ArtifactActor::new(stores));
    let engine = Arc::new(ThreeD::new(&ThreeDConfig::default()).with_artifact_actor(actor));
    let eval_tool = ModelEvalTool(engine);
    let session = SessionId::new();

    let script = r#"
units("mm")
body = box(20, 20, 10, z0=0)
  | unwrap()
  | mat("slate", color=(0.2, 0.2, 0.25), metallic=0.1, roughness=0.7)
  | mat("top_red", color=(1.0, 0.0, 0.0), metallic=0.2, roughness=0.4, faces=top)
cap = box(10, 10, 5, z0=10)
  | unwrap()
  | mat("cobalt", color=(0.0, 0.2, 1.0), metallic=0.8, roughness=0.2)
"#;

    let cx = ToolCx {
        session,
        call_id: "call-unwrap-multi-mat".to_owned(),
        quiet: false,
        resources: SessionResources::durable_arc(dir.path()),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    };

    let out = eval_tool
        .call(
            ModelEvalArgs {
                script: script.to_owned(),
                dialect: None,
                strict: Some(true),
                unit: None,
                base: None,
                title: Some("UnwrapMultiMat".into()),
                render: Some(false),
                size: None,
            },
            cx,
        )
        .await
        .expect("model_eval call");

    assert!(
        !out.is_error,
        "model_eval must succeed for valid unwrapped multi-material model: {}",
        out.content
    );
    let receipt: Receipt =
        serde_json::from_value(out.structured.expect("structured receipt")).expect("parse receipt");
    assert!(receipt.ok, "receipt.ok must be true");
    assert!(
        receipt.gltf_validation.is_none(),
        "clean GLB should produce no glTF validation findings in receipt, got: {:?}",
        receipt.gltf_validation
    );

    let art = receipt.artifact.expect("GLB artifact present");
    let glb = std::fs::read(&art.path).expect("read exported GLB");

    let report = validate_glb(&glb);
    assert!(
        report.errors.is_empty(),
        "validate_glb must report 0 errors on unwrapped multi-material GLB, got: {:?}",
        report.errors
    );
    assert!(
        report.warnings.is_empty(),
        "validate_glb should report 0 warnings on unwrapped multi-material GLB, got: {:?}",
        report.warnings
    );

    let (json, _) = parse_glb(&glb);
    let materials = json["materials"].as_array().expect("materials array");
    assert!(
        materials.len() >= 2,
        "expected materials.len() >= 2, got {}",
        materials.len()
    );
    let mat_names: Vec<&str> = materials
        .iter()
        .filter_map(|m| m["name"].as_str())
        .collect();
    assert!(mat_names.contains(&"slate"), "missing slate: {mat_names:?}");
    assert!(
        mat_names.contains(&"top_red"),
        "missing top_red: {mat_names:?}"
    );
    assert!(
        mat_names.contains(&"cobalt"),
        "missing cobalt: {mat_names:?}"
    );

    let meshes = json["meshes"].as_array().expect("meshes array");
    assert_eq!(meshes.len(), 2, "expected 2 meshes (body + cap)");
    let mut total_primitives = 0usize;
    for (mi, mesh) in meshes.iter().enumerate() {
        let prims = mesh["primitives"].as_array().expect("primitives array");
        assert!(!prims.is_empty(), "mesh {mi} must have primitives");
        for (pi, prim) in prims.iter().enumerate() {
            let attrs = &prim["attributes"];
            assert!(
                attrs.get("NORMAL").is_some(),
                "mesh {mi} primitive {pi} missing NORMAL: {attrs}"
            );
            assert!(
                attrs.get("TEXCOORD_0").is_some(),
                "mesh {mi} primitive {pi} missing TEXCOORD_0: {attrs}"
            );
            total_primitives += 1;
        }
    }
    assert!(
        total_primitives >= 3,
        "expected >= 3 primitives across multi-material body (per-face) and cap, got {total_primitives}"
    );
}
