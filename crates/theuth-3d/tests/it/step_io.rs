//! STEP import and analytic B-Rep STEP export tests for `theuth-3d`.

use std::path::PathBuf;
use std::sync::Arc;

use artifact::{Artifact, ArtifactActor, CommitWithSidecars, Kind, State, Stores};
use kameo::actor::{ActorRef, Spawn as _};
use runtime::{Runtime, SessionId};
use tempfile::TempDir;
use theuth_3d::backend::{FormaKernel, Format, Kernel};
use theuth_3d::eval::ThreeD;
use theuth_3d::limits::ThreeDConfig;
use theuth_3d::tools::{
    ModelEvalArgs, ModelEvalTool, ModelExportArgs, ModelExportTool, ModelRenderArgs,
    ModelRenderTool, Receipt,
};
use tools::{SessionResources, Tool, ToolCx};

const SAMPLE_STEP_FIXTURE: &[u8] = include_bytes!("../fixtures/sample_box.step");

struct TestHarness {
    engine: Arc<ThreeD>,
    actor: ActorRef<ArtifactActor>,
    dir: TempDir,
}

impl TestHarness {
    async fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let state = Arc::new(
            State::open(dir.path(), rt, Vec::new())
                .await
                .expect("state"),
        );
        let stores = Arc::new(Stores::new(state));
        let actor = ArtifactActor::spawn(ArtifactActor::new(stores));
        let engine =
            Arc::new(ThreeD::new(&ThreeDConfig::default()).with_artifact_actor(actor.clone()));
        Self { engine, actor, dir }
    }

    fn cx(&self, session: SessionId, call_id: &str) -> ToolCx {
        ToolCx {
            session,
            call_id: call_id.to_owned(),
            quiet: false,
            resources: SessionResources::durable_arc(self.dir.path()),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        }
    }

    async fn commit_file(
        &self,
        session: SessionId,
        call_id: &str,
        name: &str,
        kind: Kind,
        bytes: Vec<u8>,
    ) -> Artifact {
        self.actor
            .ask(CommitWithSidecars {
                session,
                call_id: call_id.to_owned(),
                name: name.to_owned(),
                title: name.to_owned(),
                kind,
                bytes,
                source: None,
                preview: None,
            })
            .await
            .expect("commit fixture artifact")
    }
}

fn decode_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("valid PNG header");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("png output buffer size")];
    let info = reader.next_frame(&mut buf).expect("decode PNG frame");
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

#[tokio::test]
async fn step_fixture_imports_through_model_eval_and_renders_png() {
    assert!(
        SAMPLE_STEP_FIXTURE.len() < 200 * 1024,
        "sample STEP fixture must be under 200 KB, got {} bytes",
        SAMPLE_STEP_FIXTURE.len()
    );

    let h = TestHarness::new().await;
    let session = SessionId::new();
    let step_art = h
        .commit_file(
            session,
            "fixture-step",
            "sample_box.step",
            Kind::File,
            SAMPLE_STEP_FIXTURE.to_vec(),
        )
        .await;

    let eval_tool = ModelEvalTool(Arc::clone(&h.engine));
    let eval_out = eval_tool
        .call(
            ModelEvalArgs {
                script: String::new(),
                dialect: None,
                strict: None,
                unit: None,
                base: Some(step_art.id.clone()),
                title: Some("Sample Step Box".into()),
                render: Some(false),
                size: None,
            },
            h.cx(session, "call-step-import"),
        )
        .await
        .expect("model_eval call");
    assert!(
        !eval_out.is_error,
        "STEP import through model_eval failed: {}",
        eval_out.content
    );

    let eval_receipt: Receipt = serde_json::from_value(eval_out.structured.unwrap()).unwrap();
    assert!(eval_receipt.ok);
    assert_eq!(eval_receipt.parts, Some(1));
    assert!(
        eval_receipt.faces.unwrap_or(0) >= 12,
        "imported box should have >= 12 triangles, got {:?}",
        eval_receipt.faces
    );
    let model_art = eval_receipt.artifact.expect("imported model artifact");

    let render_tool = ModelRenderTool(Arc::clone(&h.engine));
    let render_out = render_tool
        .call(
            ModelRenderArgs {
                artifact: Some(model_art.id),
                script: None,
                view: Some("iso".into()),
                size: Some(256),
                part: None,
                camera: None,
                labels: None,
            },
            h.cx(session, "call-step-render"),
        )
        .await
        .expect("model_render call");
    assert!(
        !render_out.is_error,
        "model_render failed on imported STEP model: {}",
        render_out.content
    );
    let render_receipt: Receipt = serde_json::from_value(render_out.structured.unwrap()).unwrap();
    assert!(render_receipt.ok);
    let png_path = PathBuf::from(render_receipt.artifact.expect("png artifact").path);
    let png_bytes = std::fs::read(&png_path).expect("read rendered PNG");
    assert!(!png_bytes.is_empty(), "rendered PNG must be non-empty");
    let (w, height, pixels) = decode_png(&png_bytes);
    assert_eq!((w, height), (256, 256));
    assert!(
        pixels
            .as_chunks::<3>()
            .0
            .iter()
            .any(|px| px.as_slice() != &pixels[0..3]),
        "rendered PNG must not be a uniform blank frame"
    );
}

#[tokio::test]
async fn brep_box_step_export_and_reimport_roundtrip() {
    let h = TestHarness::new().await;
    let session = SessionId::new();

    let eval_tool = ModelEvalTool(Arc::clone(&h.engine));
    let eval_out = eval_tool
        .call(
            ModelEvalArgs {
                script: "b = box(2, 1, 0.5)".to_owned(),
                dialect: None,
                strict: Some(true),
                unit: None,
                base: None,
                title: Some("Brep Box".into()),
                render: Some(false),
                size: None,
            },
            h.cx(session, "call-box-eval"),
        )
        .await
        .expect("eval box");
    assert!(!eval_out.is_error, "{}", eval_out.content);
    let box_receipt: Receipt = serde_json::from_value(eval_out.structured.unwrap()).unwrap();
    let box_art = box_receipt.artifact.expect("box artifact");

    let export_tool = ModelExportTool(Arc::clone(&h.engine));
    let export_out = export_tool
        .call(
            ModelExportArgs {
                artifact: box_art.id.clone(),
                format: "step".to_owned(),
                unit: None,
            },
            h.cx(session, "call-box-export-step"),
        )
        .await
        .expect("export step");
    assert!(!export_out.is_error, "{}", export_out.content);
    let export_receipt: Receipt = serde_json::from_value(export_out.structured.unwrap()).unwrap();
    assert!(export_receipt.ok);
    assert!(
        export_receipt.notes.iter().any(|n| n == "step: brep"),
        "expected 'step: brep' in receipt notes, got: {:?}",
        export_receipt.notes
    );

    let step_art = export_receipt.artifact.expect("exported step artifact");
    let step_bytes = std::fs::read(&step_art.path).expect("read exported step");
    let step_text = std::str::from_utf8(&step_bytes).expect("step UTF-8");
    assert!(step_text.starts_with("ISO-10303-21;"));
    assert!(step_text.contains("MANIFOLD_SOLID_BREP"));
    let adv_faces = step_text.matches("=ADVANCED_FACE(").count();
    assert_eq!(
        adv_faces, 6,
        "B-rep box STEP should lift to 6 planar ADVANCED_FACEs (not 12 faceted tris), got {adv_faces}"
    );

    // Re-import the exported STEP through model_eval and verify bounding box matches within tol.
    let reimport_out = eval_tool
        .call(
            ModelEvalArgs {
                script: String::new(),
                dialect: None,
                strict: None,
                unit: None,
                base: Some(step_art.id.clone()),
                title: Some("Reimported Box".into()),
                render: Some(false),
                size: None,
            },
            h.cx(session, "call-box-reimport"),
        )
        .await
        .expect("reimport step");
    assert!(
        !reimport_out.is_error,
        "re-importing exported STEP failed: {}",
        reimport_out.content
    );
    let reimport_receipt: Receipt =
        serde_json::from_value(reimport_out.structured.unwrap()).unwrap();
    let reimport_art = reimport_receipt
        .artifact
        .expect("reimported model artifact");
    let glb_bytes = std::fs::read(&reimport_art.path).expect("read reimported GLB");

    let kernel = FormaKernel::new();
    let reimported_model = kernel
        .import(&glb_bytes, "glb")
        .expect("import reimported GLB");
    let expected_min = [-1.0_f32, -0.5, -0.25];
    let expected_max = [1.0_f32, 0.5, 0.25];
    let expected_size = [2.0_f32, 1.0, 0.5];
    let got_size = reimported_model.bbox.size();
    for axis in 0..3 {
        let tol = 1e-3 * expected_size[axis];
        assert!(
            (reimported_model.bbox.min[axis] - expected_min[axis]).abs() <= tol,
            "bbox min[{axis}] mismatch: got {}, expected {} (tol {tol})",
            reimported_model.bbox.min[axis],
            expected_min[axis]
        );
        assert!(
            (reimported_model.bbox.max[axis] - expected_max[axis]).abs() <= tol,
            "bbox max[{axis}] mismatch: got {}, expected {} (tol {tol})",
            reimported_model.bbox.max[axis],
            expected_max[axis]
        );
        assert!(
            (got_size[axis] - expected_size[axis]).abs() <= tol,
            "bbox size[{axis}] mismatch: got {}, expected {} (tol {tol})",
            got_size[axis],
            expected_size[axis]
        );
    }
}

#[tokio::test]
async fn mesh_only_model_step_export_falls_back_to_faceted() {
    let h = TestHarness::new().await;
    let session = SessionId::new();
    let eval_tool = ModelEvalTool(Arc::clone(&h.engine));
    let export_tool = ModelExportTool(Arc::clone(&h.engine));

    // Case 1: Catmull-Clark subdivided mesh (no analytic B-Rep surfaces).
    let sub_out = eval_tool
        .call(
            ModelEvalArgs {
                script: "pillow = box(2, 1, 0.5) | subsurf(1)".to_owned(),
                dialect: None,
                strict: None,
                unit: None,
                base: None,
                title: Some("Subsurf Pillow".into()),
                render: Some(false),
                size: None,
            },
            h.cx(session, "call-subsurf-eval"),
        )
        .await
        .expect("eval subsurf");
    assert!(!sub_out.is_error, "{}", sub_out.content);
    let sub_receipt: Receipt = serde_json::from_value(sub_out.structured.unwrap()).unwrap();
    let sub_art = sub_receipt.artifact.expect("subsurf artifact");

    let sub_step = export_tool
        .call(
            ModelExportArgs {
                artifact: sub_art.id,
                format: "step".to_owned(),
                unit: None,
            },
            h.cx(session, "call-subsurf-step"),
        )
        .await
        .expect("export subsurf step");
    assert!(!sub_step.is_error, "{}", sub_step.content);
    let sub_step_receipt: Receipt = serde_json::from_value(sub_step.structured.unwrap()).unwrap();
    assert!(sub_step_receipt.ok);
    assert!(
        sub_step_receipt
            .notes
            .iter()
            .any(|n| n == "step: faceted (no B-rep)"),
        "expected 'step: faceted (no B-rep)' for subsurf mesh, got: {:?}",
        sub_step_receipt.notes
    );
    let sub_bytes = std::fs::read(&sub_step_receipt.artifact.unwrap().path).unwrap();
    assert!(sub_bytes.starts_with(b"ISO-10303-21;"));

    // Case 2: Raw mesh-only GLB artifact (no .source.forma, no B-rep).
    let kernel = FormaKernel::new();
    let box_model = kernel
        .eval(
            "b = box(1, 1, 1)",
            theuth_3d::backend::Dialect::Pipe,
            &theuth_3d::backend::EvalOpts::default(),
        )
        .unwrap();
    let glb_bytes = kernel.export(&box_model, Format::Glb).unwrap();
    let raw_glb_art = h
        .commit_file(session, "raw-glb", "mesh_only.glb", Kind::Model, glb_bytes)
        .await;

    let glb_step = export_tool
        .call(
            ModelExportArgs {
                artifact: raw_glb_art.id,
                format: "step".to_owned(),
                unit: None,
            },
            h.cx(session, "call-glb-step"),
        )
        .await
        .expect("export glb step");
    assert!(!glb_step.is_error, "{}", glb_step.content);
    let glb_step_receipt: Receipt = serde_json::from_value(glb_step.structured.unwrap()).unwrap();
    assert!(glb_step_receipt.ok);
    assert!(
        glb_step_receipt
            .notes
            .iter()
            .any(|n| n == "step: faceted (no B-rep)"),
        "expected 'step: faceted (no B-rep)' for imported GLB, got: {:?}",
        glb_step_receipt.notes
    );
    let glb_step_bytes = std::fs::read(&glb_step_receipt.artifact.unwrap().path).unwrap();
    assert!(glb_step_bytes.starts_with(b"ISO-10303-21;"));
}

#[tokio::test]
async fn bad_step_files_return_error_without_panicking() {
    let h = TestHarness::new().await;
    let session = SessionId::new();
    let eval_tool = ModelEvalTool(Arc::clone(&h.engine));

    let truncated_half = &SAMPLE_STEP_FIXTURE[..SAMPLE_STEP_FIXTURE.len() / 2];
    let truncated_mid_entity = &SAMPLE_STEP_FIXTURE[..SAMPLE_STEP_FIXTURE.len().min(600)];
    let empty_data = b"ISO-10303-21;\nHEADER;\nENDSEC;\nDATA;\nENDSEC;\nEND-ISO-10303-21;\n";

    let bad_cases: [(&str, &[u8]); 4] = [
        ("garbage.step", b"not a valid step file \xff\xfe\x00"),
        ("truncated_half.step", truncated_half),
        ("truncated_mid.step", truncated_mid_entity),
        ("empty_data.step", empty_data),
    ];

    let kernel = FormaKernel::new();
    for (idx, (name, bytes)) in bad_cases.iter().enumerate() {
        let art = h
            .commit_file(
                session,
                &format!("bad-step-{idx}"),
                name,
                Kind::File,
                bytes.to_vec(),
            )
            .await;

        let out = eval_tool
            .call(
                ModelEvalArgs {
                    script: String::new(),
                    dialect: None,
                    strict: None,
                    unit: None,
                    base: Some(art.id),
                    title: Some(format!("Bad {idx}")),
                    render: Some(false),
                    size: None,
                },
                h.cx(session, &format!("call-bad-step-{idx}")),
            )
            .await
            .expect("tool call must return Ok(ToolOutput::err), not panic");
        assert!(
            out.is_error,
            "bad STEP '{name}' must return an error, got ok: {}",
            out.content
        );

        let direct = kernel.import(bytes, "step");
        assert!(
            direct.is_err(),
            "FormaKernel::import on bad STEP '{name}' must return Err"
        );
    }
}

#[tokio::test]
async fn step_import_path_outside_policy_is_refused() {
    let h = TestHarness::new().await;
    let session = SessionId::new();
    let eval_tool = ModelEvalTool(Arc::clone(&h.engine));

    // Write a valid STEP file outside the session artifact store.
    let outside_dir = TempDir::new().expect("outside tempdir");
    let outside_step = outside_dir.path().join("outside.step");
    std::fs::write(&outside_step, SAMPLE_STEP_FIXTURE).expect("write outside step");

    // 1. Direct filesystem path outside session artifact store passed via `base` -> refused.
    let out_fs = eval_tool
        .call(
            ModelEvalArgs {
                script: String::new(),
                dialect: None,
                strict: None,
                unit: None,
                base: Some(outside_step.display().to_string()),
                title: None,
                render: Some(false),
                size: None,
            },
            h.cx(session, "call-outside-base"),
        )
        .await
        .expect("tool call");
    assert!(
        out_fs.is_error,
        "raw filesystem path outside artifact store must be refused: {}",
        out_fs.content
    );

    // 2. STEP artifact belonging to a different session -> refused.
    let other_session = SessionId::new();
    let other_art = h
        .commit_file(
            other_session,
            "other-session-step",
            "secret.step",
            Kind::File,
            SAMPLE_STEP_FIXTURE.to_vec(),
        )
        .await;
    let out_other = eval_tool
        .call(
            ModelEvalArgs {
                script: String::new(),
                dialect: None,
                strict: None,
                unit: None,
                base: Some(other_art.id),
                title: None,
                render: Some(false),
                size: None,
            },
            h.cx(session, "call-other-session-base"),
        )
        .await
        .expect("tool call");
    assert!(
        out_other.is_error,
        "STEP artifact from another session must be refused: {}",
        out_other.content
    );

    // 3. Direct filesystem load(...) inside script -> refused by allow_fs_import = false sandbox.
    let script_load = format!(r#"x = load("{}")"#, outside_step.display());
    let out_script = eval_tool
        .call(
            ModelEvalArgs {
                script: script_load,
                dialect: None,
                strict: None,
                unit: None,
                base: None,
                title: None,
                render: Some(false),
                size: None,
            },
            h.cx(session, "call-outside-script"),
        )
        .await
        .expect("tool call");
    assert!(
        out_script.is_error,
        "direct filesystem load() in script must be refused: {}",
        out_script.content
    );
}
