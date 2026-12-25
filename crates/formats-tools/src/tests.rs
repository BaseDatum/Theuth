use std::path::Path;

use formats::{FormatInfo, Output, edit_target};
use runtime::SessionId;
use tools::{ErasedTool, SessionResources};

use super::*;

struct Dummy;
static DUMMY: FormatInfo = FormatInfo {
    id: "dummy",
    name: "Dummy test format",
    family: "data",
    extensions: &["dum"],
    used_for: "tests",
    ops: &[Op::Inspect, Op::Render, Op::Diff, Op::Edit],
    convert_to: &[],
};

impl Format for Dummy {
    fn info(&self) -> &'static FormatInfo {
        &DUMMY
    }
    fn sniff(&self, _p: &Path, head: &[u8]) -> u8 {
        if head.starts_with(b"DUM") { 95 } else { 0 }
    }
    fn args_schema(&self, op: Op) -> Value {
        json!({"type": "object", "properties": {"op": {"const": op.as_str()}}})
    }
    fn inspect(&self, c: &Ctx, p: &Path, a: &Value) -> Result<OpResult, FmtError> {
        if a.get("slow").and_then(Value::as_bool) == Some(true) {
            loop {
                c.check_deadline()?;
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if a.get("panic").and_then(Value::as_bool) == Some(true) {
            panic!("boom");
        }
        let text = std::fs::read_to_string(p)?;
        Ok(OpResult {
            summary: json!({"lines": text.lines().count()}),
            ..Default::default()
        })
    }
    fn render(&self, c: &Ctx, _p: &Path, _a: &Value) -> Result<OpResult, FmtError> {
        let out = c.out_path("dummy", "png");
        formats::render::svg_to_png(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="red"/></svg>"#,
            &out,
            32,
        )?;
        Ok(OpResult {
            summary: json!({}),
            outputs: vec![Output::file(out).with_role("iso")],
            truncated: false,
        })
    }
    fn diff(&self, c: &Ctx, a: &Path, b: &Path, _x: &Value) -> Result<OpResult, FmtError> {
        let (pa, pb) = (c.out_path("before", "png"), c.out_path("after", "png"));
        std::fs::copy(a, &pa)?;
        std::fs::copy(b, &pb)?;
        Ok(OpResult {
            summary: json!({"changed": std::fs::read(a)? != std::fs::read(b)?}),
            outputs: vec![
                Output::file(pa).with_role("before"),
                Output::file(pb).with_role("after"),
            ],
            truncated: false,
        })
    }
    fn edit(&self, _c: &Ctx, p: &Path, a: &Value) -> Result<OpResult, FmtError> {
        let out = edit_target(p, a);
        let text = std::fs::read_to_string(p)?;
        std::fs::write(&out, format!("{text}edited\n"))?;
        Ok(OpResult {
            summary: json!({"written": out}),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }
}

fn reg() -> Arc<Registry> {
    let mut r = Registry::new();
    r.add(Box::new(Dummy));
    Arc::new(r)
}

fn cx(dir: &Path) -> ToolCx {
    ToolCx {
        session: SessionId::new(),
        call_id: "c1".into(),
        quiet: false,
        resources: SessionResources::durable_arc(dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    }
}

fn sample(dir: &Path) -> PathBuf {
    let p = dir.join("model.dum");
    std::fs::write(&p, "DUM\nline 2\n").unwrap();
    p
}

#[tokio::test]
async fn file_inspect_through_the_erased_tool_path() {
    let dir = tempfile::tempdir().unwrap();
    let p = sample(dir.path());
    let tool: Arc<dyn ErasedTool> = Arc::new(FileInspectTool { reg: reg() });
    assert_eq!(tool.spec().name, "file_inspect");
    let out = ErasedTool::call(&*tool, json!({"path": p}), cx(dir.path()))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let v = out.structured.unwrap();
    assert_eq!(v["format"], "dummy");
    assert_eq!(v["op"], "inspect");
    assert_eq!(v["summary"]["lines"], 2);
    // No outputs: the per-call dir is removed again.
    assert!(
        !dir.path()
            .join("artifacts/formats")
            .read_dir()
            .is_ok_and(|mut d| d.next().is_some())
    );

    // Unknown format id and an unsupported op are clear errors.
    let out = ErasedTool::call(&*tool, json!({"path": p, "format": "nope"}), cx(dir.path()))
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("unknown format \"nope\""),
        "{}",
        out.content
    );
    let q: Arc<dyn ErasedTool> = Arc::new(FileQueryTool { reg: reg() });
    let out = ErasedTool::call(&*q, json!({"path": p}), cx(dir.path()))
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("unsupported") && out.content.contains("file_formats"),
        "{}",
        out.content
    );
    let out = ErasedTool::call(&*tool, json!({"path": "relative.dum"}), cx(dir.path()))
        .await
        .unwrap();
    assert!(out.is_error && out.content.contains("absolute"));
}

#[tokio::test]
async fn render_and_diff_name_their_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let p = sample(dir.path());
    let out = ErasedTool::call(
        &FileRenderTool { reg: reg() },
        json!({"path": p}),
        cx(dir.path()),
    )
    .await
    .unwrap();
    let v = out.structured.unwrap();
    let png = PathBuf::from(v["outputs"][0]["path"].as_str().unwrap());
    assert!(png.starts_with(dir.path().join("artifacts/formats")));
    assert!(png.exists());
    assert_eq!(v["outputs"][0]["kind"], "image");
    assert_eq!(out.files, vec![png]);

    let q = dir.path().join("b.dum");
    std::fs::write(&q, "DUM\nother\n").unwrap();
    let out = ErasedTool::call(
        &FileDiffTool { reg: reg() },
        json!({"path": p, "b": q}),
        cx(dir.path()),
    )
    .await
    .unwrap();
    assert!(out.content.contains("compare_to"), "{}", out.content);
    let v = out.structured.unwrap();
    assert_eq!(v["summary"]["changed"], true);
    assert_eq!(
        v["compare"]["show_args"]["compare_to"],
        v["outputs"][0]["path"]
    );
    assert_eq!(v["compare"]["show_args"]["path"], v["outputs"][1]["path"]);
}

#[tokio::test]
async fn edit_writes_a_copy_unless_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let p = sample(dir.path());
    let tool = FileEditTool { reg: reg() };
    let out = ErasedTool::call(&tool, json!({"path": p}), cx(dir.path()))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "DUM\nline 2\n");
    // The default copy lands in this call's artifacts directory, never next to the input.
    assert!(!dir.path().join("model.edited.dum").exists());
    let written = PathBuf::from(
        out.structured.unwrap()["outputs"][0]["path"]
            .as_str()
            .unwrap(),
    );
    assert!(
        written.starts_with(dir.path().join("artifacts/formats")),
        "{}",
        written.display()
    );
    assert_eq!(written.file_name().unwrap(), "model.edited.dum");
    assert!(written.parent().unwrap().ends_with("c1"));

    // `out` naming the input without in_place is refused before the format runs.
    let out = ErasedTool::call(&tool, json!({"path": p, "out": p}), cx(dir.path()))
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("in_place"),
        "{}",
        out.content
    );
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "DUM\nline 2\n");

    // Only in_place escalates the call's risk.
    let session = SessionId::new();
    let args = |v: Value| -> FileEditArgs { serde_json::from_value(v).unwrap() };
    assert_eq!(
        Tool::risk_for(&tool, session, &args(json!({"path": p}))),
        Risk::Mutating
    );
    assert_eq!(
        Tool::risk_for(&tool, session, &args(json!({"path": p, "in_place": true}))),
        Risk::Destructive
    );

    let target = dir.path().join("x.dum");
    let out = ErasedTool::call(&tool, json!({"path": p, "out": target}), cx(dir.path()))
        .await
        .unwrap();
    assert_eq!(out.structured.unwrap()["outputs"][0]["path"], json!(target));

    ErasedTool::call(&tool, json!({"path": p, "in_place": true}), cx(dir.path()))
        .await
        .unwrap();
    assert!(std::fs::read_to_string(&p).unwrap().ends_with("edited\n"));
}

#[tokio::test]
async fn deadline_and_panics_become_errors() {
    let dir = tempfile::tempdir().unwrap();
    let p = sample(dir.path());
    let tool = FileInspectTool { reg: reg() };
    let t = std::time::Instant::now();
    let out = ErasedTool::call(
        &tool,
        json!({"path": p, "args": {"slow": true}, "timeout_secs": 1}),
        cx(dir.path()),
    )
    .await
    .unwrap();
    assert!(
        out.is_error && out.content.contains("timed out after 1 s"),
        "{}",
        out.content
    );
    assert!(t.elapsed() < Duration::from_secs(4));

    let out = ErasedTool::call(
        &tool,
        json!({"path": p, "args": {"panic": true}}),
        cx(dir.path()),
    )
    .await
    .unwrap();
    assert!(
        out.is_error && out.content.contains("crashed: boom"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn file_formats_lists_and_describes() {
    let dir = tempfile::tempdir().unwrap();
    let tool = FileFormatsTool { reg: reg() };
    let out = ErasedTool::call(&tool, json!({}), cx(dir.path()))
        .await
        .unwrap();
    assert_eq!(out.structured.unwrap()["formats"][0]["id"], "dummy");
    let out = ErasedTool::call(&tool, json!({"format": "dummy"}), cx(dir.path()))
        .await
        .unwrap();
    let v = out.structured.unwrap();
    assert_eq!(
        v["args_schema"]["render"]["properties"]["op"]["const"],
        "render"
    );
    assert_eq!(v["ops"], json!(["inspect", "render", "diff", "edit"]));
    let out = ErasedTool::call(&tool, json!({"format": "x"}), cx(dir.path()))
        .await
        .unwrap();
    assert!(out.is_error);
}

#[test]
fn schemas_name_the_required_fields() {
    let s = FileDiffTool { reg: reg() }.spec().schema;
    let req = s["required"].as_array().unwrap();
    assert!(
        req.contains(&json!("path")) && req.contains(&json!("b")),
        "{s}"
    );
    let s = FileConvertTool { reg: reg() }.spec().schema;
    assert!(
        s["required"].as_array().unwrap().contains(&json!("to")),
        "{s}"
    );
    assert_eq!(FileEditTool::RISK, Risk::Mutating);
    assert_eq!(FileRenderTool::RISK, Risk::ReadOnly);
}

#[cfg(all(feature = "formats-office", feature = "formats-archive"))]
#[tokio::test]
async fn file_inspect_routes_renamed_txt_xlsx_and_reports_renamed_txt_pdf() {
    let dir = tempfile::tempdir().unwrap();
    let xlsx_path = dir.path().join("budget.xlsx");
    let create_out = ErasedTool::call(
        &crate::office::OfficeCreateTool,
        json!({
            "kind": "xlsx",
            "path": xlsx_path,
            "spec": {
                "sheets": [{
                    "name": "Q1",
                    "rows": [["item", "amount"], ["widgets", 42]]
                }]
            }
        }),
        cx(dir.path()),
    )
    .await
    .unwrap();
    assert!(!create_out.is_error, "{}", create_out.content);

    // Rename the real .xlsx to .txt: content-based detection must route to `xlsx`, not `archive`.
    let renamed_xlsx = dir.path().join("budget.txt");
    std::fs::rename(&xlsx_path, &renamed_xlsx).unwrap();

    let reg = Arc::new(build_registry());
    let tool = FileInspectTool { reg: reg.clone() };
    let out = ErasedTool::call(&tool, json!({"path": renamed_xlsx}), cx(dir.path()))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let structured = out.structured.unwrap();
    assert_eq!(
        structured["format"], "xlsx",
        "renamed .txt containing xlsx must route to xlsx, got: {structured}"
    );

    // A PDF renamed to .txt: no formats-* PDF handler is registered, so the error must identify it as PDF.
    let renamed_pdf = dir.path().join("report.txt");
    std::fs::write(
        &renamed_pdf,
        b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n",
    )
    .unwrap();
    let pdf_out = ErasedTool::call(&tool, json!({"path": renamed_pdf}), cx(dir.path()))
        .await
        .unwrap();
    assert!(
        pdf_out.content.to_ascii_lowercase().contains("pdf"),
        "file_inspect on renamed .txt PDF should report detected pdf type, got: {}",
        pdf_out.content
    );
}
