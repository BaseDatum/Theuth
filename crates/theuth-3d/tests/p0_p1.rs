//! P0 + P1 acceptance tests for `theuth-3d` (design doc 236 §13).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use artifact::{ArtifactActor, Kind, State, Stores};
use kameo::actor::Spawn as _;
use runtime::{Runtime, SessionId};
use tempfile::TempDir;
use theuth_3d::backend::{
    CpuRenderOpts, CpuView, Dialect, EvalOpts, FormaKernel, Format, Kernel, KernelError,
};
use theuth_3d::eval::ThreeD;
use theuth_3d::limits::{Limits, ThreeDConfig};
use theuth_3d::render::{RenderOpts, render_model_png};
use theuth_3d::scene::{BBox, Material, Model, Part, Unit};
use theuth_3d::tools::{
    ModelEvalArgs, ModelEvalTool, ModelExportArgs, ModelExportTool, ModelRenderArgs,
    ModelRenderTool, Receipt,
};
use tools::{Risk, SessionResources, Tool, ToolCx};

const FLANGE_SCRIPT: &str = r#"flange = box(4, 2, 0.4)
  | mat("brushed_steel", color=(0.55, 0.68, 0.85), metallic=0.9, roughness=0.25)
  | cut(cyl(0.5, 1))
  | cut(cyl(0.25, 1), at=[(-1.4,-0.5,0), (-1.4,0.5,0), (1.4,-0.5,0), (1.4,0.5,0)])
section(flange, 0.0)"#;

const FOUR_PART_FLANGE_SCRIPT: &str = r#"plate = box(4, 2, 0.4) | cut(cyl(0.5, 1))
hub = cyl(0.7, 0.6) | cut(cyl(0.5, 1)) | on(plate)
gasket = cyl(0.65, 0.05) | cut(cyl(0.5, 1)) | on(hub)
bolt = cyl(0.12, 0.5) | move(1.4, 0.5, 0)"#;

const TWO_PART_SCRIPT: &str = "base = box(2, 1, 0.3, z0=0)\npost = cyl(0.2, 1.0) | align_z0(0.3)";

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

fn decode_png_rgb(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("valid PNG header");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("png output buffer size")];
    let info = reader.next_frame(&mut buf).expect("decode PNG frame");
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

#[tokio::test]
async fn flange_evaluates_and_returns_parts() {
    let engine = ThreeD::new(&ThreeDConfig::default());
    let session = SessionId::new();

    // Warm up + test the scout flange script.
    let out1 = engine
        .eval_script(
            session,
            FLANGE_SCRIPT.to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect("flange evaluates");
    assert_eq!(out1.model.parts.len(), 1);
    assert_eq!(out1.model.parts[0].name, "flange");
    assert!(out1.model.total_faces() > 20);
    assert!(out1.observation.as_deref().unwrap_or("").contains("OK"));

    // 4-part flange assembly returns all 4 parts.
    let t0 = Instant::now();
    let out4 = engine
        .eval_script(
            session,
            FOUR_PART_FLANGE_SCRIPT.to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect("4-part flange evaluates");
    let elapsed_ms = t0.elapsed().as_millis();
    assert_eq!(out4.model.parts.len(), 4);
    let names = out4.model.part_names();
    assert!(names.contains(&"plate"));
    assert!(names.contains(&"hub"));
    assert!(names.contains(&"gasket"));
    assert!(names.contains(&"bolt"));
    // Generous ceiling for debug builds on a loaded shared machine while still proving fast eval.
    assert!(
        elapsed_ms < 5_000,
        "4-part flange eval took unexpectedly long: {elapsed_ms} ms"
    );
}

#[tokio::test]
async fn fs_import_refused_and_in_memory_base_glb_allowed() {
    let engine = ThreeD::new(&ThreeDConfig::default());
    let session = SessionId::new();

    let err = engine
        .eval_script(
            session,
            r#"x = load("x.glb")"#.to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect_err("fs import must be refused");
    match err {
        KernelError::Refused(msg) => {
            assert!(
                msg.contains("sandbox") || msg.contains("filesystem"),
                "expected sandbox refusal message, got: {msg}"
            );
        }
        other => panic!("expected KernelError::Refused, got {other:?}"),
    }

    // Export a box to GLB and pass it as `base_glb` -> load("base.glb") succeeds.
    let base_out = engine
        .eval_script(
            session,
            "b = box(1, 1, 1)".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .unwrap();
    let base_glb = engine
        .export_model(base_out.model, Format::Glb)
        .await
        .unwrap();

    let loaded = engine
        .eval_script(
            session,
            r#"copy = load("base.glb") | move(1, 0, 0)"#.to_owned(),
            Dialect::Pipe,
            EvalOpts {
                base_glb: Some(base_glb),
                ..EvalOpts::default()
            },
        )
        .await
        .expect("in-memory base.glb should load cleanly");
    assert_eq!(loaded.model.parts.len(), 1);
    assert!(loaded.model.total_faces() >= 12);
}

#[tokio::test]
async fn face_cap_and_statement_cap_refused_with_named_caps() {
    let engine = ThreeD::new(&ThreeDConfig::default());
    let session = SessionId::new();

    // 6 faces * 100,000 linear array = 600,000 faces (> 500,000 default cap).
    let err = engine
        .eval_script(
            session,
            "big = box(1, 1, 1) | array(100000, (2, 0, 0))".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect_err("oversized mesh must be refused");
    match err {
        KernelError::Refused(msg) => {
            assert!(
                msg.contains("max_faces_per_part"),
                "expected cap name in refusal, got: {msg}"
            );
        }
        other => panic!("expected KernelError::Refused, got {other:?}"),
    }

    // Exceed max_statements (configured to 16).
    let cfg = ThreeDConfig {
        max_statements: 16,
        ..ThreeDConfig::default()
    };
    let tight = ThreeD::new(&cfg);
    let many_stmts: String = (0..25)
        .map(|i| format!("p{i} = box(1, 1, 1)"))
        .collect::<Vec<_>>()
        .join("\n");
    let err = tight
        .eval_script(session, many_stmts, Dialect::Pipe, EvalOpts::default())
        .await
        .expect_err("too many statements must be refused");
    match err {
        KernelError::Refused(msg) => {
            assert!(
                msg.contains("max_statements"),
                "expected max_statements cap name, got: {msg}"
            );
        }
        other => panic!("expected KernelError::Refused, got {other:?}"),
    }
}

#[tokio::test]
async fn bad_script_caught_not_crash() {
    let engine = ThreeD::new(&ThreeDConfig::default());
    let session = SessionId::new();

    let err = engine
        .eval_script(
            session,
            "broken = box(1, 2, ??? | bogus()".to_owned(),
            Dialect::Pipe,
            EvalOpts::default(),
        )
        .await
        .expect_err("syntax error must fail cleanly");
    assert!(
        matches!(err, KernelError::Failed(_)),
        "expected Failed, got {err:?}"
    );
}

struct FlakyKernel {
    should_panic: AtomicBool,
    sleep_ms: u64,
}

impl Kernel for FlakyKernel {
    fn name(&self) -> &'static str {
        "flaky"
    }

    fn eval(&self, _src: &str, _dialect: Dialect, _opts: &EvalOpts) -> Result<Model, KernelError> {
        if self.should_panic.load(Ordering::Acquire) {
            panic!("boom inside kernel");
        }
        if self.sleep_ms > 0 {
            std::thread::sleep(Duration::from_millis(self.sleep_ms));
        }
        Ok(Model {
            parts: vec![Part {
                name: "ok".into(),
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
        })
    }

    fn export(&self, _model: &Model, _format: Format) -> Result<Vec<u8>, KernelError> {
        Ok(Vec::new())
    }

    fn render_cpu(&self, _model: &Model, _opts: &CpuRenderOpts) -> Result<Vec<u8>, KernelError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn panic_is_contained_and_worker_stays_healthy() {
    let kernel = Arc::new(FlakyKernel {
        should_panic: AtomicBool::new(true),
        sleep_ms: 0,
    });
    let engine = ThreeD::with_kernel(kernel.clone(), Limits::default());
    let session = SessionId::new();

    let err = engine
        .eval_script(session, "x".into(), Dialect::Pipe, EvalOpts::default())
        .await
        .expect_err("panic must be caught");
    match err {
        KernelError::Panic(msg) => assert!(msg.contains("boom inside kernel"), "{msg}"),
        other => panic!("expected Panic, got {other:?}"),
    }

    // Worker remains healthy after the panic.
    kernel.should_panic.store(false, Ordering::Release);
    let ok = engine
        .eval_script(session, "x".into(), Dialect::Pipe, EvalOpts::default())
        .await
        .expect("worker must recover after panic");
    assert_eq!(ok.model.parts.len(), 1);
}

#[tokio::test]
async fn timeout_abandoned_and_second_zombie_refuses_third_call() {
    let kernel = Arc::new(FlakyKernel {
        should_panic: AtomicBool::new(false),
        sleep_ms: 500,
    });
    let cfg = ThreeDConfig {
        eval_ms: 200,
        max_zombies: 2,
        concurrent: 2,
        evals_per_min: 120,
        ..ThreeDConfig::default()
    };
    let engine = ThreeD::with_kernel(kernel, Limits::from_config(&cfg));
    let session = SessionId::new();

    // First timed-out eval -> Abandoned (1 zombie).
    let e1 = engine
        .eval_script(session, "slow1".into(), Dialect::Pipe, EvalOpts::default())
        .await
        .unwrap_err();
    assert_eq!(e1, KernelError::Abandoned);
    assert_eq!(engine.zombie_count(), 1);

    // Second timed-out eval -> Abandoned (2 zombies).
    let e2 = engine
        .eval_script(session, "slow2".into(), Dialect::Pipe, EvalOpts::default())
        .await
        .unwrap_err();
    assert_eq!(e2, KernelError::Abandoned);
    assert_eq!(engine.zombie_count(), 2);

    // Third call immediately refused by zombie cap.
    let e3 = engine
        .eval_script(session, "slow3".into(), Dialect::Pipe, EvalOpts::default())
        .await
        .unwrap_err();
    match e3 {
        KernelError::Refused(msg) => {
            assert!(
                msg.contains("max_zombies"),
                "expected zombie refusal: {msg}"
            );
        }
        other => panic!("expected Refused on 3rd call, got {other:?}"),
    }

    // Once the sleeping blocking threads exit, zombie count drains back to 0.
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert_eq!(engine.zombie_count(), 0);
}

#[tokio::test]
async fn exports_all_formats_with_valid_magic() {
    let kernel = FormaKernel::new();
    let model = kernel
        .eval(FLANGE_SCRIPT, Dialect::Pipe, &EvalOpts::default())
        .expect("flange eval");

    let glb = kernel.export(&model, Format::Glb).expect("glb");
    assert!(glb.starts_with(b"glTF"), "glb magic missing");

    let stl = kernel.export(&model, Format::Stl).expect("stl");
    assert!(stl.len() >= 84);
    let tris = u32::from_le_bytes([stl[80], stl[81], stl[82], stl[83]]) as usize;
    assert_eq!(84 + tris * 50, stl.len(), "binary STL length mismatch");

    let threemf = kernel.export(&model, Format::ThreeMf).expect("3mf");
    assert!(threemf.starts_with(b"PK\x03\x04"), "3mf zip magic missing");
    assert!(
        threemf
            .windows(b"[Content_Types].xml".len())
            .any(|w| w == b"[Content_Types].xml"),
        "3mf missing [Content_Types].xml"
    );

    let step = kernel.export(&model, Format::Step).expect("step");
    let step_str = std::str::from_utf8(&step).expect("step utf8");
    assert!(step_str.starts_with("ISO-10303-21;"), "step header missing");

    let obj = kernel.export(&model, Format::Obj).expect("obj");
    let obj_str = std::str::from_utf8(&obj).expect("obj utf8");
    assert!(obj_str.contains("\nv ") || obj_str.starts_with("v ") || obj_str.contains("f "));

    let svg = kernel.export(&model, Format::SvgBlueprint).expect("svg");
    let svg_str = std::str::from_utf8(&svg).expect("svg utf8");
    assert!(svg_str.contains("<svg"), "svg root missing");
}

#[test]
fn two_part_preview_shows_both_parts_workaround_58() {
    let kernel = FormaKernel::new();
    let two_model = kernel
        .eval(TWO_PART_SCRIPT, Dialect::Pipe, &EvalOpts::default())
        .expect("two-part eval");
    assert_eq!(two_model.parts.len(), 2);

    let base_only = two_model.filter_part("base").expect("base part");
    let post_only = two_model.filter_part("post").expect("post part");

    let opts = RenderOpts {
        size: 256,
        view: CpuView::Quad,
        ..RenderOpts::default()
    };
    let png_both = render_model_png(&two_model, opts.clone()).expect("render both");
    let png_base = render_model_png(&base_only, opts.clone()).expect("render base");
    let png_post = render_model_png(&post_only, opts).expect("render post");

    let (w, h, rgb_both) = decode_png_rgb(&png_both.bytes);
    let (_, _, rgb_base) = decode_png_rgb(&png_base.bytes);
    let (_, _, rgb_post) = decode_png_rgb(&png_post.bytes);
    assert_eq!((w, h), (256, 256));

    let diff_vs_post = rgb_both
        .iter()
        .zip(&rgb_post)
        .filter(|(a, b)| a != b)
        .count();
    let diff_vs_base = rgb_both
        .iter()
        .zip(&rgb_base)
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        diff_vs_post > 1_000,
        "merged preview should differ substantially from post-only render (#58): diff={diff_vs_post}"
    );
    assert!(
        diff_vs_base > 1_000,
        "merged preview should differ substantially from base-only render: diff={diff_vs_base}"
    );
}

#[tokio::test]
async fn tools_model_eval_render_export_end_to_end() {
    const {
        assert!(!ModelEvalTool::DIRECT);
        assert!(!ModelRenderTool::DIRECT);
        assert!(!ModelExportTool::DIRECT);
        assert!(!ModelEvalTool::CONSUMES_SECRETS);
    }
    assert_eq!(ModelEvalTool::RISK, Risk::ReadOnly);
    assert_eq!(ModelRenderTool::RISK, Risk::ReadOnly);
    assert_eq!(ModelExportTool::RISK, Risk::ReadOnly);

    let dir = TempDir::new().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let state = Arc::new(State::open(dir.path(), rt, Vec::new()).await.unwrap());
    let stores = Arc::new(Stores::new(state.clone()));
    let actor = ArtifactActor::spawn(ArtifactActor::new(stores));

    let engine = Arc::new(ThreeD::new(&ThreeDConfig::default()).with_artifact_actor(actor));
    let session = SessionId::new();

    // 1. model_eval with render=false writes NO PNG.
    let eval_tool = ModelEvalTool(Arc::clone(&engine));
    let out_no_render = eval_tool
        .call(
            ModelEvalArgs {
                script: TWO_PART_SCRIPT.to_owned(),
                dialect: None,
                strict: None,
                unit: None,
                base: None,
                title: Some("Two Part No Render".into()),
                render: Some(false),
                size: None,
            },
            dummy_cx(session, "call-eval-norender", dir.path()),
        )
        .await
        .unwrap();
    assert!(!out_no_render.is_error, "{}", out_no_render.content);
    assert!(
        out_no_render.files.is_empty(),
        "render=false must attach no PNG"
    );
    let r1: Receipt = serde_json::from_value(out_no_render.structured.unwrap()).unwrap();
    assert!(r1.ok);
    assert!(r1.preview.is_none(), "render=false must write no preview");
    assert_eq!(r1.parts, Some(2));

    // 2. model_eval with render=true (default) writes GLB + preview.png + source.forma.
    let out_render = eval_tool
        .call(
            ModelEvalArgs {
                script: FLANGE_SCRIPT.to_owned(),
                dialect: Some("pipe".into()),
                strict: Some(false),
                unit: Some("mm".into()),
                base: None,
                title: Some("Flange".into()),
                render: Some(true),
                size: Some(256),
            },
            dummy_cx(session, "call-eval-render", dir.path()),
        )
        .await
        .unwrap();
    assert!(!out_render.is_error, "{}", out_render.content);
    assert_eq!(out_render.files.len(), 1, "preview PNG must be attached");
    assert!(out_render.files[0].exists());
    let r2: Receipt = serde_json::from_value(out_render.structured.unwrap()).unwrap();
    assert!(r2.ok);
    assert_eq!(r2.parts, Some(1));
    assert!(r2.faces.unwrap_or(0) > 20);
    assert!(r2.preview.is_some());
    let art_ref = r2.artifact.as_ref().expect("model artifact");
    assert_eq!(art_ref.kind, Kind::Model.as_str());

    // 3. model_render against the stored artifact.
    let render_tool = ModelRenderTool(Arc::clone(&engine));
    let rendered = render_tool
        .call(
            ModelRenderArgs {
                artifact: Some(art_ref.id.clone()),
                script: None,
                view: Some("iso".into()),
                size: Some(256),
                part: None,
                camera: None,
                labels: None,
            },
            dummy_cx(session, "call-render-1", dir.path()),
        )
        .await
        .unwrap();
    assert!(!rendered.is_error, "{}", rendered.content);
    assert_eq!(rendered.files.len(), 1);
    let r3: Receipt = serde_json::from_value(rendered.structured.unwrap()).unwrap();
    assert!(r3.ok);
    assert_eq!(r3.artifact.as_ref().unwrap().kind, Kind::Image.as_str());

    // 4. model_export to STL and STEP.
    let export_tool = ModelExportTool(Arc::clone(&engine));
    for fmt in ["stl", "3mf", "step"] {
        let exported = export_tool
            .call(
                ModelExportArgs {
                    artifact: art_ref.id.clone(),
                    format: fmt.to_owned(),
                    unit: Some("mm".into()),
                },
                dummy_cx(session, &format!("call-export-{fmt}"), dir.path()),
            )
            .await
            .unwrap();
        assert!(!exported.is_error, "{fmt}: {}", exported.content);
        let re: Receipt = serde_json::from_value(exported.structured.unwrap()).unwrap();
        assert!(re.ok);
        let path = std::path::PathBuf::from(&re.artifact.as_ref().unwrap().path);
        assert!(path.exists(), "exported {fmt} blob must exist");
    }
}
