//! `office_create` through the agent-facing path (`ErasedTool::call`): argument parsing, the default output path,
//! refusing an existing path, per-call risk, empty and bad specs, and one real create per kind.
#![cfg(feature = "formats-office")]

use std::path::{Path, PathBuf};

use formats_tools::office::{OfficeCreateArgs, OfficeCreateTool};
use runtime::SessionId;
use serde_json::{Value, json};
use tools::{ErasedTool, Risk, SessionResources, Tool, ToolCx, ToolOutput};

fn cx(dir: &Path, session: SessionId) -> ToolCx {
    ToolCx {
        session,
        call_id: "c1".into(),
        quiet: true,
        resources: SessionResources::durable_arc(dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    }
}

async fn call(dir: &Path, session: SessionId, args: Value) -> ToolOutput {
    ErasedTool::call(&OfficeCreateTool, args, cx(dir, session))
        .await
        .unwrap()
}

fn written(out: &ToolOutput) -> PathBuf {
    assert!(!out.is_error, "{}", out.content);
    PathBuf::from(out.structured.as_ref().unwrap()["path"].as_str().unwrap())
}

fn small_spec(kind: &str) -> Value {
    match kind {
        "xlsx" => {
            json!({"properties": {"title": "Q4: sales/2026"}, "sheets": [{"name": "S", "rows": [["a", 1], ["b", "=B1*2"]]}]})
        }
        "docx" => json!({"blocks": [{"heading": "Hello", "level": 1}, {"paragraph": "World"}]}),
        _ => json!({"slides": [{"layout": "title", "title": "Hello", "subtitle": "World"}]}),
    }
}

#[test]
fn args_parse_and_schema() {
    let a: OfficeCreateArgs =
        serde_json::from_value(json!({"kind": "docx", "spec": {"blocks": []}})).unwrap();
    assert!(a.path.is_none() && !a.overwrite && a.timeout_secs.is_none());
    assert!(serde_json::from_value::<OfficeCreateArgs>(json!({"kind": "odt"})).is_err());
    assert!(serde_json::from_value::<OfficeCreateArgs>(json!({"spec": {}})).is_err());
    let spec = OfficeCreateTool.spec();
    assert_eq!(spec.name, "office_create");
    assert_eq!(spec.schema["required"], json!(["kind"]), "{}", spec.schema);
    assert!(
        spec.description.contains("artifacts/formats/<session>"),
        "{}",
        spec.description
    );
}

#[tokio::test]
async fn default_path_is_under_the_session_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let s = SessionId::new();
    let base = dir.path().join("artifacts/formats").join(s.to_string());
    let p = written(
        &call(
            dir.path(),
            s,
            json!({"kind": "xlsx", "spec": small_spec("xlsx")}),
        )
        .await,
    );
    assert_eq!(p, base.join("Q4-sales-2026.xlsx"));
    assert!(p.is_file());
    // Same title again: a fresh name, never a silent overwrite.
    let p2 = written(
        &call(
            dir.path(),
            s,
            json!({"kind": "xlsx", "spec": small_spec("xlsx")}),
        )
        .await,
    );
    assert_eq!(p2, base.join("Q4-sales-2026-2.xlsx"));
    // No title: named after the kind.
    let p3 = written(
        &call(
            dir.path(),
            s,
            json!({"kind": "docx", "spec": small_spec("docx")}),
        )
        .await,
    );
    assert_eq!(p3, base.join("document.docx"));
    // No scratch files are left behind.
    let names: Vec<String> = std::fs::read_dir(&base)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 3, "{names:?}");
}

#[tokio::test]
async fn existing_path_needs_overwrite_and_raises_risk() {
    let dir = tempfile::tempdir().unwrap();
    let s = SessionId::new();
    let target = dir.path().join("out.pptx");
    std::fs::write(&target, b"keep me").unwrap();
    let args = json!({"kind": "pptx", "spec": small_spec("pptx"), "path": target});
    let out = call(dir.path(), s, args.clone()).await;
    assert!(
        out.is_error && out.content.contains("overwrite"),
        "{}",
        out.content
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"keep me");

    let parse = |v: Value| -> OfficeCreateArgs { serde_json::from_value(v).unwrap() };
    let mut ow = args.clone();
    ow["overwrite"] = json!(true);
    assert_eq!(
        Tool::risk_for(&OfficeCreateTool, s, &parse(args.clone())),
        Risk::Mutating
    );
    assert_eq!(
        Tool::risk_for(&OfficeCreateTool, s, &parse(ow.clone())),
        Risk::Destructive
    );
    let fresh =
        json!({"kind": "pptx", "spec": {}, "path": dir.path().join("new.pptx"), "overwrite": true});
    assert_eq!(
        Tool::risk_for(&OfficeCreateTool, s, &parse(fresh)),
        Risk::Mutating
    );

    // A bad spec with overwrite leaves the existing file alone.
    let mut bad = ow.clone();
    bad["spec"] = json!({"slides": "nope"});
    let out = call(dir.path(), s, bad).await;
    assert!(out.is_error, "{}", out.content);
    assert_eq!(std::fs::read(&target).unwrap(), b"keep me");

    let p = written(&call(dir.path(), s, ow).await);
    assert_eq!(p, target);
    assert!(std::fs::read(&target).unwrap().starts_with(b"PK\x03\x04"));
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "scratch file left: {names:?}");
}

#[tokio::test]
async fn path_rules_empty_and_bad_specs() {
    let dir = tempfile::tempdir().unwrap();
    let s = SessionId::new();
    let out = call(
        dir.path(),
        s,
        json!({"kind": "docx", "spec": small_spec("docx"), "path": "rel.docx"}),
    )
    .await;
    assert!(
        out.is_error && out.content.contains("absolute"),
        "{}",
        out.content
    );
    let out = call(
        dir.path(),
        s,
        json!({"kind": "docx", "spec": small_spec("docx"), "path": dir.path().join("x.xlsx")}),
    )
    .await;
    assert!(
        out.is_error && out.content.contains(".docx"),
        "{}",
        out.content
    );
    // No extension: the kind's default is added; missing parent dirs are made.
    let p = written(
        &call(dir.path(), s, json!({"kind": "docx", "spec": small_spec("docx"), "path": dir.path().join("a/b/report")}))
            .await,
    );
    assert_eq!(p, dir.path().join("a/b/report.docx"));

    for kind in ["xlsx", "docx", "pptx"] {
        for spec in [Value::Null, json!({})] {
            let out = call(dir.path(), s, json!({"kind": kind, "spec": spec})).await;
            assert!(
                out.is_error && out.content.contains("JSON Schema"),
                "{kind}: {}",
                out.content
            );
            assert!(
                out.structured.as_ref().unwrap()["spec_schema"].is_object(),
                "{kind}"
            );
        }
        let out = call(dir.path(), s, json!({"kind": kind, "spec": [1, 2]})).await;
        assert!(
            out.is_error && out.content.contains(kind),
            "{kind}: {}",
            out.content
        );
    }
    let out = call(
        dir.path(),
        s,
        json!({"kind": "xlsx", "spec": {"sheets": "nope"}}),
    )
    .await;
    assert!(
        out.is_error && out.content.contains("bad spec"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn creates_each_kind_and_the_registry_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let s = SessionId::new();
    let reg = formats_tools::build_registry();
    for (kind, want) in [("xlsx", "xlsx"), ("docx", "docx"), ("pptx", "pptx")] {
        let out = call(
            dir.path(),
            s,
            json!({"kind": kind, "spec": small_spec(kind)}),
        )
        .await;
        let p = written(&out);
        let v = out.structured.unwrap();
        assert_eq!(v["kind"], kind);
        assert!(v["summary"].is_object() && v["warnings"].is_array(), "{v}");
        assert!(v["bytes"].as_u64().unwrap() > 0);
        formats_office::check_package(&std::fs::read(&p).unwrap()).unwrap();
        assert_eq!(reg.detect(&p).unwrap().info().id, want);
    }
    // A template variant comes from the path's extension.
    let p = written(
        &call(
            dir.path(),
            s,
            json!({"kind": "docx", "spec": small_spec("docx"), "path": dir.path().join("t.dotx")}),
        )
        .await,
    );
    let ct =
        formats_office::xlsx::pkg::part(std::fs::File::open(&p).unwrap(), "[Content_Types].xml")
            .unwrap();
    assert!(
        String::from_utf8_lossy(&ct).contains("template.main+xml"),
        "dotx content type"
    );
}
