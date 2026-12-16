//! Integration tests for native theuth CAD tools (`cad`).
//!
//! Covers:
//! - Tool registration on [`ToolRegistry`] (7 tools, schemas from `tool_schemas()`, risk tiers,
//!   and prompt block).
//! - End-to-end execution on committed DXF fixtures (`sample_a.dxf` / `sample_b.dxf`):
//!   inspect, query, measure, render (PNG artifact + path), audit (structured rows),
//!   diff (changes + before/after PNG compare pair), and annotate (original byte-identical
//!   by default, explicit overwrite refused without `in_place: true`, and `in_place: true`
//!   updates atomically).
//! - End-to-end execution on the real Plant 3D isometric DWGs (`~/Downloads/AO-558010-S3-1.dwg`
//!   and `~/Downloads/AO-558010-S3-2.dwg`) whenever present on the machine.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cad::{CORE_TOOL_NAMES, CadConfig, CadEnv, build_tools, execute_cad_tool, register};
use figment::Figment;
use runtime::{Plugin as _, Runtime, SessionId};
use serde_json::json;
use tools::{
    CancellationToken, ListPrompts, ListTools, Risk, SessionResources, ToolCx, ToolRegistry,
    ToolsPlugin,
};

fn test_cx(root: &Path) -> ToolCx {
    ToolCx {
        session: SessionId::new(),
        call_id: "cad-test-call".to_owned(),
        quiet: false,
        resources: Arc::new(SessionResources::durable(root)),
        cancel: CancellationToken::new(),
        promote_after: None,
    }
}

fn test_env(root: &Path) -> CadEnv {
    CadEnv::from_config(&CadConfig::default(), root)
}

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn plant3d_dwgs() -> Option<(PathBuf, PathBuf)> {
    let home = dirs::home_dir()?;
    let s1 = home.join("Downloads/AO-558010-S3-1.dwg");
    let s2 = home.join("Downloads/AO-558010-S3-2.dwg");
    if s1.is_file() && s2.is_file() {
        Some((s1, s2))
    } else {
        None
    }
}

#[tokio::test]
async fn registers_all_seven_cad_tools_with_schemas_and_risk_tiers() {
    let dir = tempfile::tempdir().unwrap();
    let env = Arc::new(test_env(dir.path()));

    let built = build_tools(Arc::clone(&env));
    assert_eq!(built.len(), 7);
    let built_names: Vec<&str> = built.iter().map(|t| t.tool_spec().name.as_str()).collect();
    assert_eq!(built_names, CORE_TOOL_NAMES);

    let rt = Runtime::new(Figment::new(), dir.path().to_path_buf());
    Box::new(ToolsPlugin)
        .start(&rt)
        .await
        .expect("ToolsPlugin start");
    register(&rt, env).await;

    let reg = rt
        .lookup_when::<ToolRegistry>(tools::REGISTRY_ACTOR)
        .await
        .expect("ToolRegistry actor");

    let specs = reg.ask(ListTools(None)).await.expect("ListTools");
    for expected in CORE_TOOL_NAMES {
        let spec = specs
            .iter()
            .find(|s| s.name == expected)
            .unwrap_or_else(|| panic!("missing registered tool '{expected}'"));
        assert!(!spec.description.is_empty(), "{expected} description empty");
        assert_eq!(spec.schema["type"], "object", "{expected} schema object");
        assert!(
            spec.schema["properties"].is_object(),
            "{expected} schema properties"
        );
        let expected_risk = if expected == "cad_annotate" {
            Risk::Mutating
        } else {
            Risk::ReadOnly
        };
        assert_eq!(spec.risk, expected_risk, "{expected} risk tier");
        assert!(
            !spec.direct,
            "{expected} should be runtime-callable (direct=false)"
        );
    }

    // cad_annotate schema must advertise in_place and make out optional.
    let annotate = specs.iter().find(|s| s.name == "cad_annotate").unwrap();
    assert_eq!(annotate.schema["properties"]["in_place"]["type"], "boolean");
    let annotate_req = annotate.schema["required"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !annotate_req.iter().any(|v| v.as_str() == Some("out")),
        "cad_annotate.out must be optional so sibling copy works by default"
    );

    // cad_render schema must make out optional (defaults to session artifact).
    let render = specs.iter().find(|s| s.name == "cad_render").unwrap();
    let render_req = render.schema["required"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !render_req.iter().any(|v| v.as_str() == Some("out")),
        "cad_render.out must be optional"
    );

    // Prompt block registered under plugin "cad".
    let prompts = reg.ask(ListPrompts).await.expect("ListPrompts");
    assert!(
        prompts
            .iter()
            .any(|(plugin, text)| *plugin == "cad" && text.contains("cad_inspect")),
        "cad prompt block must be registered"
    );
}

#[tokio::test]
async fn dxf_fixture_end_to_end_inspect_render_diff_audit_and_safe_annotate() {
    let dir = tempfile::tempdir().unwrap();
    let cx = test_cx(dir.path());
    let env = test_env(dir.path());

    let dxf_a = fixture_path("sample_a.dxf");
    let dxf_b = fixture_path("sample_b.dxf");

    // 1. Inspect parses texts & title block fields.
    let inspect_out = execute_cad_tool(
        "cad_inspect",
        json!({ "file": dxf_a.to_string_lossy() }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !inspect_out.is_error,
        "cad_inspect failed: {}",
        inspect_out.content
    );
    let inspect_json = inspect_out.structured.as_ref().expect("structured inspect");
    assert_eq!(inspect_json["ok"], true);
    let inspect_str = inspect_json.to_string();
    assert!(
        inspect_str.contains("TH-ISO-001") || inspect_str.contains("PUMP DISCHARGE HEADER"),
        "inspect output should contain title block text: {inspect_str}"
    );

    // 2. Render writes a PNG artifact even when `out` is omitted, names the path, and attaches it.
    let render_out = execute_cad_tool(
        "cad_render",
        json!({ "file": dxf_a.to_string_lossy() }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !render_out.is_error,
        "cad_render failed: {}",
        render_out.content
    );
    let render_json = render_out.structured.as_ref().expect("structured render");
    let png_path = PathBuf::from(render_json["out_path"].as_str().expect("out_path"));
    assert!(
        png_path.is_file(),
        "rendered PNG must exist at {}",
        png_path.display()
    );
    let png_bytes = std::fs::read(&png_path).unwrap();
    assert!(
        png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "output must be valid PNG"
    );
    assert_eq!(render_out.files, vec![png_path.clone()]);
    assert!(
        render_out
            .content
            .contains(&png_path.to_string_lossy().into_owned()),
        "summary must name the rendered path"
    );

    // 2b. Render PDF artifact when format="pdf" and out is omitted.
    let pdf_out = execute_cad_tool(
        "cad_render",
        json!({ "file": dxf_a.to_string_lossy(), "format": "pdf" }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !pdf_out.is_error,
        "cad_render pdf failed: {}",
        pdf_out.content
    );
    let pdf_json = pdf_out.structured.as_ref().expect("structured pdf render");
    let pdf_path = PathBuf::from(pdf_json["out_path"].as_str().expect("pdf out_path"));
    assert!(
        pdf_path.is_file(),
        "rendered PDF must exist at {}",
        pdf_path.display()
    );
    assert!(
        std::fs::read(&pdf_path).unwrap().starts_with(b"%PDF-"),
        "output must be valid PDF"
    );
    assert!(
        pdf_out
            .content
            .contains(&pdf_path.to_string_lossy().into_owned())
    );

    // 2c. Query and Measure on DXF fixture.
    let query_out = execute_cad_tool(
        "cad_query",
        json!({ "file": dxf_a.to_string_lossy(), "text": "DN100" }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !query_out.is_error,
        "cad_query failed: {}",
        query_out.content
    );
    assert!(
        query_out
            .structured
            .as_ref()
            .unwrap()
            .to_string()
            .contains("DN100")
    );

    let measure_out = execute_cad_tool(
        "cad_measure",
        json!({ "file": dxf_a.to_string_lossy() }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !measure_out.is_error,
        "cad_measure failed: {}",
        measure_out.content
    );
    assert_eq!(measure_out.structured.as_ref().unwrap()["ok"], true);

    // 3. Diff returns changes + before/after PNG pair usable by show{path, compare_to}.
    let diff_out = execute_cad_tool(
        "cad_diff",
        json!({
            "file_a": dxf_a.to_string_lossy(),
            "file_b": dxf_b.to_string_lossy(),
        }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(!diff_out.is_error, "cad_diff failed: {}", diff_out.content);
    let diff_json = diff_out.structured.as_ref().expect("structured diff");
    let changes = diff_json["changes"].as_array().expect("changes array");
    assert!(
        !changes.is_empty(),
        "diff between sample_a and sample_b must find changes"
    );
    let before_png = PathBuf::from(
        diff_json["compare"]["before"]
            .as_str()
            .expect("compare.before"),
    );
    let after_png = PathBuf::from(
        diff_json["compare"]["after"]
            .as_str()
            .expect("compare.after"),
    );
    assert!(before_png.is_file(), "before PNG missing");
    assert!(after_png.is_file(), "after PNG missing");
    assert_eq!(
        diff_json["compare"]["show_args"]["path"].as_str(),
        Some(after_png.to_string_lossy().as_ref())
    );
    assert_eq!(
        diff_json["compare"]["show_args"]["compare_to"].as_str(),
        Some(before_png.to_string_lossy().as_ref())
    );
    assert!(diff_out.files.contains(&before_png));
    assert!(diff_out.files.contains(&after_png));

    // 4. Audit returns structured findings array + summary counts.
    let audit_out = execute_cad_tool(
        "cad_audit",
        json!({ "file": dxf_a.to_string_lossy() }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !audit_out.is_error,
        "cad_audit failed: {}",
        audit_out.content
    );
    let audit_json = audit_out.structured.as_ref().expect("structured audit");
    assert!(
        audit_json["findings"].is_array(),
        "audit must include findings rows"
    );
    assert!(audit_json["finding_count"].is_u64());
    assert!(audit_json["findings_by_severity"].is_object());

    // 5. Annotate NEVER modifies the original unless `in_place: true` is explicitly passed.
    let scratch_orig = dir.path().join("working.dxf");
    std::fs::copy(&dxf_a, &scratch_orig).unwrap();
    let orig_bytes = std::fs::read(&scratch_orig).unwrap();

    // 5a. Omitting `out` writes a sibling copy and leaves original byte-identical.
    let ann_copy = execute_cad_tool(
        "cad_annotate",
        json!({
            "file": scratch_orig.to_string_lossy(),
            "notes": [{ "x": 140.0, "y": 150.0, "message": "Verify flange rating", "radius": 10.0 }],
        }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !ann_copy.is_error,
        "cad_annotate copy failed: {}",
        ann_copy.content
    );
    let ann_json = ann_copy.structured.as_ref().expect("structured annotate");
    let copy_path = PathBuf::from(ann_json["out_path"].as_str().expect("out_path"));
    assert!(copy_path.is_file(), "annotated copy must exist");
    assert_ne!(copy_path, scratch_orig);
    assert_eq!(ann_json["original_untouched"], true);
    assert_eq!(
        std::fs::read(&scratch_orig).unwrap(),
        orig_bytes,
        "original drawing must remain byte-identical"
    );

    // 5b. Passing `out == file` without `in_place: true` is refused and leaves original intact.
    let refused = execute_cad_tool(
        "cad_annotate",
        json!({
            "file": scratch_orig.to_string_lossy(),
            "out": scratch_orig.to_string_lossy(),
            "notes": [{ "x": 140.0, "y": 150.0, "message": "Should be refused" }],
        }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        refused.is_error,
        "overwriting original without in_place must fail"
    );
    assert_eq!(
        std::fs::read(&scratch_orig).unwrap(),
        orig_bytes,
        "refused overwrite must leave original byte-identical"
    );

    // 5c. Passing `in_place: true` explicitly updates the file atomically.
    let in_place_out = execute_cad_tool(
        "cad_annotate",
        json!({
            "file": scratch_orig.to_string_lossy(),
            "in_place": true,
            "notes": [{ "x": 140.0, "y": 150.0, "message": "Approved in-place" }],
        }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !in_place_out.is_error,
        "cad_annotate in_place failed: {}",
        in_place_out.content
    );
    let in_place_json = in_place_out.structured.as_ref().unwrap();
    assert_eq!(in_place_json["in_place"], true);
    assert_ne!(
        std::fs::read(&scratch_orig).unwrap(),
        orig_bytes,
        "in_place annotation should update the target file"
    );
}

#[tokio::test]
async fn plant3d_dwg_integration_inspect_render_diff_audit_and_safe_annotate() {
    let Some((s3_1, s3_2)) = plant3d_dwgs() else {
        eprintln!("skipping Plant 3D DWG test: ~/Downloads/AO-558010-S3-{{1,2}}.dwg not present");
        return;
    };

    let dir = tempfile::tempdir().unwrap();
    let cx = test_cx(dir.path());
    let env = CadEnv {
        shx_dir: dir.path().join("fonts"),
        timeout: Duration::from_secs(120),
    };

    // 1. Inspect parses the Plant 3D title block on S3-1.
    let inspect_out = execute_cad_tool(
        "cad_inspect",
        json!({ "file": s3_1.to_string_lossy() }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !inspect_out.is_error,
        "S3-1 cad_inspect failed: {}",
        inspect_out.content
    );
    let inspect_json = inspect_out.structured.as_ref().unwrap();
    assert_eq!(inspect_json["ok"], true);
    assert!(
        inspect_json
            .get("title_block")
            .is_some_and(|v| !v.is_null()),
        "S3-1 inspect must parse title_block: {inspect_json}"
    );

    // 2. Render writes a PNG artifact for S3-1.
    let render_out = execute_cad_tool(
        "cad_render",
        json!({ "file": s3_1.to_string_lossy() }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !render_out.is_error,
        "S3-1 cad_render failed: {}",
        render_out.content
    );
    let render_json = render_out.structured.as_ref().unwrap();
    let png_path = PathBuf::from(render_json["out_path"].as_str().expect("out_path"));
    assert!(png_path.is_file(), "S3-1 PNG missing");
    assert!(
        std::fs::read(&png_path)
            .unwrap()
            .starts_with(b"\x89PNG\r\n\x1a\n")
    );
    assert_eq!(render_out.files, vec![png_path]);

    // 3. Diff of S3-1 against S3-2 returns changes and a before/after compare pair.
    let diff_out = execute_cad_tool(
        "cad_diff",
        json!({
            "file_a": s3_1.to_string_lossy(),
            "file_b": s3_2.to_string_lossy(),
        }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !diff_out.is_error,
        "S3-1 vs S3-2 cad_diff failed: {}",
        diff_out.content
    );
    let diff_json = diff_out.structured.as_ref().unwrap();
    assert!(
        diff_json["changes"]
            .as_array()
            .is_some_and(|c| !c.is_empty()),
        "diff of S3-1 against S3-2 must return changes"
    );
    let before = PathBuf::from(
        diff_json["compare"]["before"]
            .as_str()
            .expect("compare.before"),
    );
    let after = PathBuf::from(
        diff_json["compare"]["after"]
            .as_str()
            .expect("compare.after"),
    );
    assert!(before.is_file() && after.is_file());

    // 4. Audit returns structured finding rows (e.g. MISSING_SHX_FONTS on S3-1).
    let audit_out = execute_cad_tool(
        "cad_audit",
        json!({ "file": s3_1.to_string_lossy() }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !audit_out.is_error,
        "S3-1 cad_audit failed: {}",
        audit_out.content
    );
    let audit_json = audit_out.structured.as_ref().unwrap();
    let findings = audit_json["findings"]
        .as_array()
        .expect("structured findings");
    assert!(
        !findings.is_empty(),
        "S3-1 audit should produce structured findings"
    );
    for row in findings {
        assert!(row["severity"].is_string());
        assert!(row["source"].is_string());
        assert!(row["code"].is_string());
        assert!(row["message"].is_string());
    }

    // 5. Annotate on a scratch copy of S3-1 leaves the original byte-identical.
    let orig_copy = dir.path().join("AO-558010-S3-1.dwg");
    std::fs::copy(&s3_1, &orig_copy).unwrap();
    let orig_bytes = std::fs::read(&orig_copy).unwrap();
    let ann_out = execute_cad_tool(
        "cad_annotate",
        json!({
            "file": orig_copy.to_string_lossy(),
            "allow_lossy_dwg": true,
            "notes": [{ "x": 400.0, "y": 250.0, "message": "Verify isometric weld", "radius": 18.0 }],
        }),
        &cx,
        &env,
    )
    .await
    .unwrap();
    assert!(
        !ann_out.is_error,
        "S3-1 cad_annotate failed: {}",
        ann_out.content
    );
    let ann_json = ann_out.structured.as_ref().unwrap();
    let out_dwg = PathBuf::from(ann_json["out_path"].as_str().expect("out_path"));
    assert!(out_dwg.is_file(), "annotated DWG copy must exist");
    assert_ne!(out_dwg, orig_copy);
    assert_eq!(
        std::fs::read(&orig_copy).unwrap(),
        orig_bytes,
        "original S3-1 DWG must remain byte-identical"
    );
}
