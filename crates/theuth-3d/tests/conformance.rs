//! P3 conformance, camera-framing parity, fallback, and `scene3d_build` tests (design §13 P3, contract §11).

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use artifact::{ArtifactActor, Kind, State, Stores};
use kameo::actor::Spawn as _;
use runtime::{Runtime, SessionId};
use serde::Deserialize;
use tempfile::TempDir;
use theuth_3d::eval::ThreeD;
use theuth_3d::limits::{Appearance, MAX_POINTS, Renderer, ThreeDConfig};
use theuth_3d::render::wgpu::{
    gpu_device_init_count, render_scene_png_no_adapter, render_scene_png_simulated_device_loss,
};
use theuth_3d::render::{RenderOpts, render_scene_png};
use theuth_3d::scene::camera_math::project_world_to_pixel;
use theuth_3d::scene::{
    Camera, CameraMode, Color, GraphEdge, GraphLayer, GraphNode, Layer, PointsLayer, Ramp,
    SCENE_VERSION, Scene3d, ValueField,
};
use theuth_3d::spec::{parse, serialize, validate, validate_for_png};
use theuth_3d::tools::Receipt;
use theuth_3d::tools_scene::{Scene3dBuildArgs, Scene3dBuildTool};
use tools::{Risk, SessionResources, Tool, ToolCx};

const VALID_FIXTURES: &[&str] = &[
    "points-by-residual",
    "lines",
    "mesh",
    "surface",
    "graph-with-pos",
    "bars",
    "labels",
    "maximal",
];

#[derive(Debug, Deserialize)]
struct CameraExpectation {
    marker_world: [f64; 3],
    marker_px: [f64; 2],
    size: u32,
    appearance: String,
}

fn fixture_path(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(file)
}

fn decode_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().expect("valid PNG header");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("png output buffer size")];
    let info = reader.next_frame(&mut buf).expect("decode PNG frame");
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => raw
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => raw
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Grayscale => raw.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => panic!("unexpected indexed PNG after EXPAND"),
    };
    (info.width, info.height, rgba)
}

fn count_non_background_pixels(rgba: &[u8]) -> usize {
    if rgba.len() < 4 {
        return 0;
    }
    let bg = [rgba[0], rgba[1], rgba[2]];
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|px| {
            px[0].abs_diff(bg[0]) > 8 || px[1].abs_diff(bg[1]) > 8 || px[2].abs_diff(bg[2]) > 8
        })
        .count()
}

fn dummy_cx(session: SessionId, call_id: &str, dir: &std::path::Path) -> ToolCx {
    ToolCx {
        session,
        call_id: call_id.to_owned(),
        quiet: false,
        resources: SessionResources::durable_arc(dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    }
}

#[test]
fn conformance_fixtures_validate_frame_and_render_deterministically() {
    for &name in VALID_FIXTURES {
        let spec_bytes = std::fs::read(fixture_path(&format!("{name}.scene3d.json")))
            .unwrap_or_else(|e| panic!("read {name}.scene3d.json: {e}"));
        let cam_bytes = std::fs::read(fixture_path(&format!("{name}.camera.json")))
            .unwrap_or_else(|e| panic!("read {name}.camera.json: {e}"));

        let scene = parse(&spec_bytes).unwrap_or_else(|e| panic!("parse {name}: {e}"));
        let roundtrip = serialize(&scene).unwrap_or_else(|e| panic!("serialize {name}: {e}"));
        let reparsed = parse(&roundtrip).unwrap_or_else(|e| panic!("reparse {name}: {e}"));
        assert_eq!(reparsed, scene, "{name}: round-trip mismatch");

        let cam_exp: CameraExpectation = serde_json::from_slice(&cam_bytes)
            .unwrap_or_else(|e| panic!("parse {name}.camera.json: {e}"));

        // Rust camera projection must agree with the TS (Three.js) expectation within 2 px.
        let (rust_px, _ndc_z) = project_world_to_pixel(
            cam_exp.marker_world,
            &scene.camera,
            f64::from(cam_exp.size),
            f64::from(cam_exp.size),
        )
        .unwrap_or_else(|| panic!("{name}: marker_world behind camera"));
        let dx = rust_px[0] - cam_exp.marker_px[0];
        let dy = rust_px[1] - cam_exp.marker_px[1];
        let dist = (dx * dx + dy * dy).sqrt();
        assert!(
            dist <= 2.0,
            "{name}: Rust vs TS marker framing mismatch: rust={rust_px:?}, ts={:?}, dist={dist:.3} px",
            cam_exp.marker_px
        );

        let appearance = if cam_exp.appearance == "light" {
            Appearance::Light
        } else {
            Appearance::Dark
        };
        let render_size = if name == "points-by-residual" {
            cam_exp.size
        } else {
            512
        };
        let opts = RenderOpts {
            size: render_size,
            appearance,
            labels: true,
            ..RenderOpts::default()
        };

        let png = render_scene_png(&scene, opts.clone())
            .unwrap_or_else(|e| panic!("{name}: render_scene_png failed: {e:?}"));
        assert_eq!(
            (png.width, png.height),
            (render_size, render_size),
            "{name}"
        );
        let (w, h, rgba) = decode_png(&png.bytes);
        assert_eq!((w, h), (render_size, render_size), "{name}: decoded dims");
        let non_bg = count_non_background_pixels(&rgba);
        assert!(
            non_bg > 200,
            "{name}: rendered PNG appears blank (only {non_bg} non-background pixels)"
        );

        // Determinism: a second render of the same spec produces byte-identical PNG bytes.
        if name == "points-by-residual" || name == "maximal" {
            let png2 = render_scene_png(&scene, opts)
                .unwrap_or_else(|e| panic!("{name}: second render failed: {e:?}"));
            assert_eq!(
                png.bytes, png2.bytes,
                "{name}: offscreen render must be byte-identical across repeated runs"
            );
        }
    }

    assert!(
        gpu_device_init_count() <= 1,
        "wgpu device must be created at most once per process, got {}",
        gpu_device_init_count()
    );
}

#[test]
fn invalid_fixture_rejected_with_exact_pointer() {
    let bytes = std::fs::read(fixture_path("invalid.scene3d.json")).expect("read invalid fixture");
    let err = parse(&bytes).expect_err("invalid fixture must fail validation");
    assert_eq!(err.at, "/layers/0/indices/2", "unexpected pointer: {err}");
}

#[test]
fn no_adapter_fallback_produces_png_and_notes_labels_omitted() {
    for name in ["points-by-residual", "surface", "bars"] {
        let bytes = std::fs::read(fixture_path(&format!("{name}.scene3d.json"))).unwrap();
        let scene = parse(&bytes).unwrap();
        let png = render_scene_png_no_adapter(
            &scene,
            RenderOpts {
                size: 256,
                labels: true,
                ..RenderOpts::default()
            },
        )
        .unwrap_or_else(|e| panic!("{name}: CPU fallback failed: {e:?}"));

        let (w, h, rgba) = decode_png(&png.bytes);
        assert_eq!((w, h), (256, 256));
        assert!(
            count_non_background_pixels(&rgba) > 100,
            "{name}: CPU fallback PNG appears blank"
        );
        assert!(
            png.notes
                .iter()
                .any(|n| n.contains("no GPU adapter: labels omitted")),
            "{name}: expected no-adapter note, got {:?}",
            png.notes
        );
    }
}

#[test]
fn simulated_device_loss_falls_back_without_panic() {
    let bytes = std::fs::read(fixture_path("mesh.scene3d.json")).unwrap();
    let scene = parse(&bytes).unwrap();
    let png = render_scene_png_simulated_device_loss(
        &scene,
        RenderOpts {
            size: 256,
            labels: true,
            ..RenderOpts::default()
        },
    )
    .expect("device loss must fall back cleanly");
    let (w, h, rgba) = decode_png(&png.bytes);
    assert_eq!((w, h), (256, 256));
    assert!(count_non_background_pixels(&rgba) > 100);
    assert!(
        png.notes.iter().any(|n| n.contains("labels omitted")),
        "expected fallback note mentioning omitted labels, got {:?}",
        png.notes
    );
}

#[test]
fn positionless_graph_lays_out_deterministically_for_png() {
    let scene = Scene3d {
        v: SCENE_VERSION,
        title: Some("Auto-Laid Graph".into()),
        camera: Camera {
            mode: CameraMode::Perspective,
            target: [0.0, 0.0, 0.0],
            distance: 5.0,
            yaw: 35.0,
            pitch: 20.0,
            fov: Some(42.0),
        },
        axes: None,
        layers: vec![Layer::Graph(GraphLayer {
            nodes: vec![
                GraphNode {
                    id: "a".into(),
                    label: Some("A".into()),
                    pos: None,
                    size: Some(1.2),
                    color: Some("#52a2cc".into()),
                },
                GraphNode {
                    id: "b".into(),
                    label: Some("B".into()),
                    pos: None,
                    size: None,
                    color: Some("#98c379".into()),
                },
                GraphNode {
                    id: "c".into(),
                    label: Some("C".into()),
                    pos: None,
                    size: None,
                    color: Some("#e06c75".into()),
                },
                GraphNode {
                    id: "d".into(),
                    label: Some("D".into()),
                    pos: None,
                    size: None,
                    color: Some("#e5c07b".into()),
                },
            ],
            edges: vec![
                GraphEdge {
                    from: "a".into(),
                    to: "b".into(),
                    color: None,
                    width: Some(2.0),
                    arrow: Some(true),
                },
                GraphEdge {
                    from: "b".into(),
                    to: "c".into(),
                    color: None,
                    width: None,
                    arrow: None,
                },
                GraphEdge {
                    from: "c".into(),
                    to: "d".into(),
                    color: None,
                    width: None,
                    arrow: None,
                },
                GraphEdge {
                    from: "d".into(),
                    to: "a".into(),
                    color: None,
                    width: None,
                    arrow: None,
                },
            ],
        })],
        legend: None,
        caption: None,
    };

    assert!(validate(&scene).is_ok());
    assert_eq!(
        validate_for_png(&scene).unwrap_err().at,
        "/layers/0/nodes/0/pos"
    );

    let opts = RenderOpts {
        size: 256,
        labels: true,
        ..RenderOpts::default()
    };
    let png1 = render_scene_png(&scene, opts.clone()).expect("render 1");
    let png2 = render_scene_png(&scene, opts).expect("render 2");
    assert_eq!(
        png1.bytes, png2.bytes,
        "auto-laid graph PNG must be deterministic"
    );
    let (_, _, rgba) = decode_png(&png1.bytes);
    assert!(count_non_background_pixels(&rgba) > 100);
}

#[test]
fn max_points_20k_renders_cleanly() {
    let mut pts = Vec::with_capacity(MAX_POINTS);
    for i in 0..MAX_POINTS {
        let t = i as f64 / MAX_POINTS as f64;
        let a = t * std::f64::consts::TAU * 25.0;
        let r = 0.2 + 0.9 * t;
        pts.push([a.cos() * r, (t - 0.5) * 1.8, a.sin() * r]);
    }
    let scene = Scene3d {
        v: SCENE_VERSION,
        title: Some("20k Point Cloud".into()),
        camera: Camera {
            mode: CameraMode::Perspective,
            target: [0.0, 0.0, 0.0],
            distance: 4.2,
            yaw: 35.0,
            pitch: 20.0,
            fov: Some(42.0),
        },
        axes: None,
        layers: vec![Layer::Points(PointsLayer {
            points: pts,
            color: Color::ByValue {
                by: ValueField::Residual,
                ramp: Ramp::Viridis,
            },
            size: Some(2.0),
            label: Some("20k".into()),
            opacity: None,
        })],
        legend: None,
        caption: None,
    };
    validate(&scene).expect("20k points valid");

    let t0 = Instant::now();
    let png = render_scene_png(
        &scene,
        RenderOpts {
            size: 512,
            labels: true,
            ..RenderOpts::default()
        },
    )
    .expect("20k points render");
    let elapsed_ms = t0.elapsed().as_millis();
    let (w, h, rgba) = decode_png(&png.bytes);
    assert_eq!((w, h), (512, 512));
    assert!(count_non_background_pixels(&rgba) > 500);
    assert!(
        elapsed_ms < 15_000,
        "20k-point scene render took unexpectedly long: {elapsed_ms} ms"
    );
}

#[tokio::test]
async fn scene3d_build_tool_end_to_end() {
    const {
        assert!(!Scene3dBuildTool::DIRECT);
        assert!(!Scene3dBuildTool::CONSUMES_SECRETS);
    }
    assert_eq!(Scene3dBuildTool::RISK, Risk::ReadOnly);

    let dir = TempDir::new().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let state = Arc::new(State::open(dir.path(), rt, Vec::new()).await.unwrap());
    let stores = Arc::new(Stores::new(state.clone()));
    let actor = ArtifactActor::spawn(ArtifactActor::new(stores));

    let engine = Arc::new(ThreeD::new(&ThreeDConfig::default()).with_artifact_actor(actor.clone()));
    let tool = Scene3dBuildTool(Arc::clone(&engine));
    let session = SessionId::new();

    // 1. Mutually exclusive spec + layers is refused.
    let both_err = tool
        .call(
            Scene3dBuildArgs {
                spec: None,
                layers: None,
                title: None,
                render: None,
                size: None,
                camera: None,
            },
            dummy_cx(session, "call-scene-neither", dir.path()),
        )
        .await
        .unwrap();
    assert!(both_err.is_error);

    // 2. `layers` shorthand auto-frames camera, writes `.scene3d` + preview PNG.
    let out = tool
        .call(
            Scene3dBuildArgs {
                spec: None,
                layers: Some(vec![Layer::Points(PointsLayer {
                    points: vec![[0.0, 0.0, 0.0], [1.0, 0.5, -0.5], [-0.5, 1.0, 0.5]],
                    color: Color::ByValue {
                        by: ValueField::Y,
                        ramp: Ramp::Viridis,
                    },
                    size: Some(6.0),
                    label: Some("samples".into()),
                    opacity: None,
                })]),
                title: Some("Sample Cloud".into()),
                render: Some(true),
                size: Some(256),
                camera: None,
            },
            dummy_cx(session, "call-scene-layers", dir.path()),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.files.len(), 1, "preview PNG must be attached");
    assert!(out.files[0].exists());
    let receipt: Receipt = serde_json::from_value(out.structured.unwrap()).unwrap();
    assert!(receipt.ok);
    let art = receipt.artifact.expect("scene artifact");
    assert_eq!(art.kind, Kind::Scene.as_str());
    assert!(art.name.ends_with(".scene3d"));
    let layers = receipt.layers.expect("layer summary");
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0].kind, "points");
    assert_eq!(layers[0].count, 3);

    // 3. `spec` with `render=false` writes no preview PNG.
    let spec_bytes = std::fs::read(fixture_path("lines.scene3d.json")).unwrap();
    let spec = parse(&spec_bytes).unwrap();
    let out_norender = tool
        .call(
            Scene3dBuildArgs {
                spec: Some(spec.clone()),
                layers: None,
                title: None,
                render: Some(false),
                size: None,
                camera: None,
            },
            dummy_cx(session, "call-scene-norender", dir.path()),
        )
        .await
        .unwrap();
    assert!(!out_norender.is_error, "{}", out_norender.content);
    assert!(out_norender.files.is_empty());
    let r_no: Receipt = serde_json::from_value(out_norender.structured.unwrap()).unwrap();
    assert!(r_no.preview.is_none());

    // 4. `Renderer::Cpu` config records no-adapter fallback note in receipt.
    let cpu_engine = Arc::new(
        ThreeD::new(&ThreeDConfig {
            renderer: Renderer::Cpu,
            ..ThreeDConfig::default()
        })
        .with_artifact_actor(actor),
    );
    let cpu_tool = Scene3dBuildTool(cpu_engine);
    let out_cpu = cpu_tool
        .call(
            Scene3dBuildArgs {
                spec: Some(spec),
                layers: None,
                title: Some("CPU Fallback Scene".into()),
                render: Some(true),
                size: Some(256),
                camera: None,
            },
            dummy_cx(session, "call-scene-cpu", dir.path()),
        )
        .await
        .unwrap();
    assert!(!out_cpu.is_error, "{}", out_cpu.content);
    let r_cpu: Receipt = serde_json::from_value(out_cpu.structured.unwrap()).unwrap();
    assert!(
        r_cpu
            .notes
            .iter()
            .any(|n| n.contains("no GPU adapter: labels omitted")),
        "expected no-adapter note in receipt, got {:?}",
        r_cpu.notes
    );
}
