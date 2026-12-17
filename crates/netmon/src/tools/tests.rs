use std::sync::Arc;

use ::tools::{ErasedTool, Risk, SessionResources, ToolCx};
use runtime::SessionId;
use serde_json::{Value, json};

use super::*;

fn cx(dir: &std::path::Path) -> ToolCx {
    ToolCx {
        session: SessionId::new(),
        call_id: "c1".into(),
        quiet: false,
        resources: SessionResources::durable_arc(dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    }
}

fn tools(dir: &std::path::Path) -> Vec<DynTool> {
    all(Arc::new(NetmonCtx { data_dir: dir.to_path_buf() }))
}

/// Smallest valid arguments of each tool (its required fields).
fn minimal(name: &str) -> Value {
    match name {
        "net_lookup" => json!({"targets": ["1.1.1.1"]}),
        "net_lists" => json!({"action": "list"}),
        "net_capture" => json!({"action": "status"}),
        "net_flows" => json!({"source": "live"}),
        "net_watch" => json!({"action": "list"}),
        _ => json!({}),
    }
}

#[test]
fn every_tool_has_its_contract_name_risk_and_schema() {
    let dir = tempfile::tempdir().unwrap();
    let tools = tools(dir.path());
    let names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
    assert_eq!(names, TOOL_NAMES);
    for t in &tools {
        let s = t.spec();
        let want = match s.name.as_str() {
            "net_lists" | "net_capture" | "net_watch" => Risk::Mutating,
            _ => Risk::ReadOnly,
        };
        assert_eq!(s.risk, want, "{}", s.name);
        assert_eq!(s.schema["type"], "object", "{}: {}", s.name, s.schema);
        assert!(s.schema["properties"]["engine"].is_object(), "{} has no engine arg", s.name);
        let required: Vec<&str> =
            s.schema["required"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let want_required: &[&str] = match s.name.as_str() {
            "net_lookup" => &["targets"],
            "net_lists" | "net_capture" | "net_watch" => &["action"],
            "net_flows" => &["source"],
            _ => &[],
        };
        assert_eq!(required, want_required, "{}", s.name);
        assert!(s.description.contains("engine") && s.description.len() > 200, "{}", s.name);
    }
}

#[test]
fn enum_arguments_list_their_values() {
    let dir = tempfile::tempdir().unwrap();
    let schema = |n: &str| tools(dir.path()).into_iter().find(|t| t.spec().name == n).unwrap().spec().schema;
    let s = schema("net_capture").to_string();
    for v in ["start", "stop", "status", "list", "install_helper", "uninstall_helper"] {
        assert!(s.contains(&format!("\"{v}\"")), "net_capture action {v} missing: {s}");
    }
    let s = schema("net_usage").to_string();
    for v in ["process", "host", "domain", "country", "asn", "service", "interface", "both"] {
        assert!(s.contains(&format!("\"{v}\"")), "net_usage {v} missing: {s}");
    }
    let s = schema("net_watch").to_string();
    for v in ["arm", "disarm", "events", "new_destination", "dns_finding", "min_severity"] {
        assert!(s.contains(&format!("\"{v}\"")), "net_watch {v} missing: {s}");
    }
}

#[tokio::test]
async fn every_stub_answers_not_implemented_with_sources() {
    let dir = tempfile::tempdir().unwrap();
    // Implemented tools leave the stub set (lane enrich: net_lookup, net_lists have their own tests; calling them
    // here would download geo databases and lists).
    for t in tools(dir.path()).into_iter().filter(|t| !["net_lookup", "net_lists"].contains(&t.spec().name.as_str())) {
        let name = t.spec().name;
        let out = ErasedTool::call(&*t, minimal(&name), cx(dir.path())).await.unwrap();
        assert!(!out.is_error, "{name}: {}", out.content);
        let v = out.structured.unwrap();
        assert_eq!(v["available"], false, "{name}: {v}");
        let want = if cfg!(target_os = "ios") { "not available on iOS" } else { "not implemented yet" };
        assert_eq!(v["reason"], want, "{name}: {v}");
        assert_eq!(v["sources"], json!([]));
        assert_eq!(v["blind_spots"], json!([]));
        assert_eq!(out.content, v["reason"].as_str().unwrap());
    }
}

#[tokio::test]
async fn another_engine_is_routed_not_run_here() {
    let dir = tempfile::tempdir().unwrap();
    let t = &tools(dir.path())[0];
    let out = ErasedTool::call(&**t, json!({"engine": "p50"}), cx(dir.path())).await.unwrap();
    let v = out.structured.unwrap();
    assert_eq!(v["engine"], "p50");
    assert_eq!(v["tool"], "net_status");
    assert_eq!(route(Some(" local ")), Route::Local);
    assert_eq!(route(Some("")), Route::Local);
    assert_eq!(route(None), Route::Local);
}

#[test]
fn ios_answer_is_the_contract_text() {
    let v = ios_unavailable().structured.unwrap();
    assert_eq!(
        v,
        json!({"available": false, "reason": "not available on iOS",
               "hint": "ask for engine=<a Mac, Windows or Linux engine>; net_* tools run where the traffic is",
               "sources": [], "blind_spots": []})
    );
}

#[test]
fn helper_install_is_destructive_and_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let t = tools(dir.path()).into_iter().find(|t| t.spec().name == "net_capture").unwrap();
    let s = SessionId::new();
    let risk = |a: Value| t.risk_for(s, Risk::Mutating, &a);
    assert_eq!(risk(json!({"action": "install_helper"})), Risk::Destructive);
    assert_eq!(risk(json!({"action": "uninstall_helper"})), Risk::Destructive);
    assert_eq!(risk(json!({"action": "start"})), Risk::Mutating);
}

#[test]
fn output_merges_fields_card_and_report() {
    let report = crate::types::SourceReport { sources: vec!["nettop".into()], blind_spots: vec!["x".into()] };
    let out = output("2 rows".into(), json!({"rows": [1, 2]}), Some(json!({"root": "card"})), &report);
    assert_eq!(
        out.structured.unwrap(),
        json!({"available": true, "rows": [1, 2], "card": {"root": "card"}, "sources": ["nettop"], "blind_spots": ["x"]})
    );
    assert_eq!(out.content, "2 rows");
}
