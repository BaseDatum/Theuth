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
    all(Arc::new(NetmonCtx::offline(dir.to_path_buf())))
}

/// Records forwarded calls; answers as engine `p50`, treats `me` as this engine, cannot reach anything else.
#[derive(Default)]
struct MockForward {
    calls: std::sync::Mutex<Vec<(String, String, Value)>>,
}

#[async_trait::async_trait]
impl Forward for MockForward {
    async fn call(
        &self,
        engine: &str,
        tool: &str,
        args: Value,
    ) -> anyhow::Result<Option<ToolOutput>> {
        self.calls
            .lock()
            .unwrap()
            .push((engine.into(), tool.into(), args.clone()));
        match engine {
            "me" => Ok(None),
            "p50" => Ok(Some(output(
                format!("{tool} on p50"),
                json!({"args": args}),
                None,
                &Default::default(),
            ))),
            _ => anyhow::bail!("not connected"),
        }
    }
}

/// Tools implemented by lane core (the rest are other lanes' stubs until they land).
const CORE: [&str; 3] = ["net_status", "net_usage", "net_new"];
/// Tools still answering "not implemented yet" (phases 2 and 3).
const STUBS: [&str; 3] = ["net_capture", "net_flows", "net_watch"];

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
        assert!(
            s.schema["properties"]["engine"].is_object(),
            "{} has no engine arg",
            s.name
        );
        let required: Vec<&str> = s.schema["required"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let want_required: &[&str] = match s.name.as_str() {
            "net_lookup" => &["targets"],
            "net_lists" | "net_capture" | "net_watch" => &["action"],
            "net_flows" => &["source"],
            _ => &[],
        };
        assert_eq!(required, want_required, "{}", s.name);
        assert!(
            s.description.contains("engine") && s.description.len() > 200,
            "{}",
            s.name
        );
    }
}

#[test]
fn enum_arguments_list_their_values() {
    let dir = tempfile::tempdir().unwrap();
    let schema = |n: &str| {
        tools(dir.path())
            .into_iter()
            .find(|t| t.spec().name == n)
            .unwrap()
            .spec()
            .schema
    };
    let s = schema("net_capture").to_string();
    for v in [
        "start",
        "stop",
        "status",
        "list",
        "install_helper",
        "uninstall_helper",
    ] {
        assert!(
            s.contains(&format!("\"{v}\"")),
            "net_capture action {v} missing: {s}"
        );
    }
    let s = schema("net_usage").to_string();
    for v in [
        "process",
        "host",
        "domain",
        "country",
        "asn",
        "service",
        "interface",
        "both",
    ] {
        assert!(
            s.contains(&format!("\"{v}\"")),
            "net_usage {v} missing: {s}"
        );
    }
    let s = schema("net_watch").to_string();
    for v in [
        "arm",
        "disarm",
        "events",
        "new_destination",
        "dns_finding",
        "min_severity",
    ] {
        assert!(
            s.contains(&format!("\"{v}\"")),
            "net_watch {v} missing: {s}"
        );
    }
}

#[tokio::test]
async fn core_tools_and_stubs_answer_with_sources() {
    let dir = tempfile::tempdir().unwrap();
    // Core's tools and the phase-2/3 stubs; the lanes' tools (net_connections, net_dns, net_lookup, net_lists) have
    // their own tests.
    for t in tools(dir.path()).into_iter().filter(|t| {
        CORE.contains(&t.spec().name.as_str()) || STUBS.contains(&t.spec().name.as_str())
    }) {
        let name = t.spec().name;
        let out = ErasedTool::call(&*t, minimal(&name), cx(dir.path()))
            .await
            .unwrap();
        assert!(!out.is_error, "{name}: {}", out.content);
        let v = out.structured.unwrap();
        assert!(
            v["sources"].is_array() && v["blind_spots"].is_array(),
            "{name}: {v}"
        );
        if cfg!(target_os = "ios") {
            assert_eq!(v["reason"], "not available on iOS", "{name}: {v}");
        } else if CORE.contains(&name.as_str()) {
            assert_eq!(v["available"], true, "{name}: {v}");
            assert!(v["card"]["root"].is_string(), "{name} has no card: {v}");
        } else {
            assert!(STUBS.contains(&name.as_str()));
            assert_eq!(v["available"], false, "{name}: {v}");
            assert_eq!(v["reason"], "not implemented yet", "{name}: {v}");
            assert_eq!(out.content, v["reason"].as_str().unwrap());
        }
    }
}

#[tokio::test]
async fn engine_argument_is_forwarded_without_engine() {
    let dir = tempfile::tempdir().unwrap();
    let fwd = Arc::new(MockForward::default());
    let ctx = NetmonCtx {
        forward: fwd.clone(),
        ..NetmonCtx::offline(dir.path().to_path_buf())
    };
    let tools = all(Arc::new(ctx));
    let usage = tools.iter().find(|t| t.spec().name == "net_usage").unwrap();
    let out = ErasedTool::call(
        &**usage,
        json!({"engine": "p50", "window": "1h"}),
        cx(dir.path()),
    )
    .await
    .unwrap();
    assert_eq!(out.content, "net_usage on p50");
    let v = out.structured.unwrap();
    assert_eq!(v["engine"], "p50");
    assert_eq!(
        v["args"],
        json!({"window": "1h"}),
        "engine is not passed on (no second hop)"
    );
    assert_eq!(fwd.calls.lock().unwrap()[0].0, "p50");

    // This engine's own name runs here.
    let status = &tools[0];
    let v = ErasedTool::call(&**status, json!({"engine": "me"}), cx(dir.path()))
        .await
        .unwrap()
        .structured
        .unwrap();
    let here = !cfg!(target_os = "ios");
    assert_eq!(v["available"], here, "{v}");
    assert!(v.get("engine").is_none());

    // An unreachable engine is an answer, not a local run.
    let v = ErasedTool::call(&**status, json!({"engine": "gone"}), cx(dir.path()))
        .await
        .unwrap()
        .structured
        .unwrap();
    assert_eq!(v["available"], false);
    assert!(
        v["reason"]
            .as_str()
            .unwrap()
            .contains("could not ask engine `gone`"),
        "{v}"
    );
    assert_eq!(v["tool"], "net_status");

    // Unset / local never forwards.
    let n = fwd.calls.lock().unwrap().len();
    ErasedTool::call(&**status, json!({"engine": "local"}), cx(dir.path()))
        .await
        .unwrap();
    ErasedTool::call(&**status, json!({}), cx(dir.path()))
        .await
        .unwrap();
    assert_eq!(fwd.calls.lock().unwrap().len(), n);
    assert_eq!(route(Some(" local ")), Route::Local);
    assert_eq!(route(Some("")), Route::Local);
    assert_eq!(route(None), Route::Local);
}

#[test]
fn windows_parse() {
    assert_eq!(window_ms("90s").unwrap(), 90_000);
    assert_eq!(window_ms("5m").unwrap(), 300_000);
    assert_eq!(window_ms("24h").unwrap(), 86_400_000);
    assert_eq!(
        window_ms("90d").unwrap(),
        30 * 86_400_000,
        "capped at 30 days"
    );
    assert!(window_ms("5w").is_err());
    assert!(window_ms("0m").is_err());
    assert!(window_ms("m").is_err());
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
    let t = tools(dir.path())
        .into_iter()
        .find(|t| t.spec().name == "net_capture")
        .unwrap();
    let s = SessionId::new();
    let risk = |a: Value| t.risk_for(s, Risk::Mutating, &a);
    assert_eq!(risk(json!({"action": "install_helper"})), Risk::Destructive);
    assert_eq!(
        risk(json!({"action": "uninstall_helper"})),
        Risk::Destructive
    );
    assert_eq!(risk(json!({"action": "start"})), Risk::Mutating);
}

#[test]
fn output_merges_fields_card_and_report() {
    let report = crate::types::SourceReport {
        sources: vec!["nettop".into()],
        blind_spots: vec!["x".into()],
    };
    let out = output(
        "2 rows".into(),
        json!({"rows": [1, 2]}),
        Some(json!({"root": "card"})),
        &report,
    );
    assert_eq!(
        out.structured.unwrap(),
        json!({"available": true, "rows": [1, 2], "card": {"root": "card"}, "sources": ["nettop"], "blind_spots": ["x"]})
    );
    assert_eq!(out.content, "2 rows");
}
