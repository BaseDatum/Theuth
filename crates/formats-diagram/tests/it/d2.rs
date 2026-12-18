//! Integration tests over real example files.
#![cfg(feature = "d2")]

use crate::common;

use common::*;
use serde_json::json;

#[test]
fn inspect_containers_and_tables() {
    let r = registry();
    let c = ctx("d2-inspect");
    let f = fixture("containers.d2");
    let fmt = format(&r, &f);
    assert_eq!(fmt.info().id, "d2");
    let s = fmt.inspect(&c, &f, &json!({})).unwrap().summary;
    assert_eq!(s["valid"], true, "{}", s["errors"]);
    assert_eq!(s["counts"]["nodes"], 5);
    assert_eq!(s["counts"]["clusters"], 3);
    assert_eq!(s["counts"]["edges"], 4);
    assert_eq!(s["clusters"][0]["id"], "clouds");
    assert_eq!(s["clusters"][0]["children"].as_array().unwrap().len(), 2);

    let f = fixture("sql.d2");
    let s = fmt.inspect(&c, &f, &json!({})).unwrap().summary;
    assert_eq!(s["node_kinds"]["sql-table"], 2);
    let q = fmt.query(&c, &f, &json!({"what": "edges"})).unwrap();
    let e = &rows(&q)[0];
    assert_eq!(e["label"], "placed by");
    let attrs = e["attrs"].as_str().unwrap();
    assert!(
        attrs.contains("from_column=user_id") && attrs.contains("to_column=id"),
        "{attrs}"
    );
    let q = fmt
        .query(&c, &f, &json!({"what": "nodes", "match": "users"}))
        .unwrap();
    assert!(
        rows(&q)[0]["attrs"]
            .as_str()
            .unwrap()
            .contains("email varchar [unique]")
    );

    let f = fixture("sequence.d2");
    let s = fmt.inspect(&c, &f, &json!({})).unwrap().summary;
    assert_eq!(s["diagram_type"], "sequence_diagram");
    assert_eq!(s["counts"]["edges"], 3);
}

#[test]
fn query_architecture() {
    let r = registry();
    let f = fixture("architecture.d2");
    let fmt = format(&r, &f);
    let c = ctx("d2-query");
    let q = fmt
        .query(&c, &f, &json!({"what": "edges", "to": "cloud.db"}))
        .unwrap();
    assert_eq!(q.summary["total"], 2);
    assert_eq!(rows(&q)[0]["label"], "reads/writes");
    let q = fmt
        .query(&c, &f, &json!({"what": "nodes", "cluster": "cloud.api"}))
        .unwrap();
    let labels: Vec<&str> = rows(&q)
        .iter()
        .map(|r| r["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["api-1", "api-2"]);
    let q = fmt
        .query(&c, &f, &json!({"what": "nodes", "kind": "cylinder"}))
        .unwrap();
    assert_eq!(rows(&q)[0]["label"], "Postgres");
}

#[test]
fn render_light_and_dark() {
    let r = registry();
    for file in ["containers.d2", "sql.d2", "sequence.d2", "architecture.d2"] {
        let f = fixture(file);
        let fmt = format(&r, &f);
        let c = ctx(&format!("d2-render-{file}"));
        let res = fmt
            .render(&c, &f, &json!({}))
            .unwrap_or_else(|e| panic!("{file}: {e}"));
        assert_eq!(check_png(&res, None).0, 1600);
        let dark = fmt.render(&c, &f, &json!({"theme": "dark"})).unwrap();
        check_png(&dark, None);
    }
}

#[test]
fn syntax_error_line() {
    let r = registry();
    let f = variant(&fixture("architecture.d2"), "d2-bad", |s| {
        s.replace("api.b -> cache", "api.b -> cache: {{{")
    });
    let fmt = format(&r, &f);
    let s = fmt.inspect(&ctx("d2-bad"), &f, &json!({})).unwrap().summary;
    assert_eq!(s["valid"], false);
    assert_eq!(s["errors"][0]["line"], 19, "{}", s["errors"]);
    let err = fmt
        .render(&ctx("d2-bad-r"), &f, &json!({}))
        .unwrap_err()
        .to_string();
    assert!(err.contains("line 19"), "{err}");
}

#[test]
fn convert_and_diff() {
    let r = registry();
    let a = fixture("architecture.d2");
    let fmt = format(&r, &a);
    let c = ctx("d2-convert");
    let res = fmt.convert(&c, &a, "dot", &json!({})).unwrap();
    let dot = std::fs::read_to_string(&res.outputs[0].path).unwrap();
    assert!(dot.contains("subgraph cluster_cloud"), "{dot}");
    let res = fmt.convert(&c, &a, "json", &json!({})).unwrap();
    let g: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&res.outputs[0].path).unwrap()).unwrap();
    assert_eq!(g["edges"].as_array().unwrap().len(), 7);
    assert_eq!(
        fmt.convert(&c, &a, "svg", &json!({})).unwrap().outputs[0].mime,
        "image/svg+xml"
    );

    let b = variant(&a, "d2-diff", |s| {
        s.replace(
            "cache: Redis {shape: queue}",
            "cache: Memcached {shape: queue}",
        )
        .replace("  api.b -> cache\n", "")
        .replace(
            "users -> cloud.lb: HTTPS",
            "users -> cloud.lb: HTTP/3\nadmin -> cloud.db: psql",
        )
    });
    let res = fmt.diff(&ctx("d2-diff"), &a, &b, &json!({})).unwrap();
    let s = &res.summary;
    assert_eq!(s["nodes"]["added"][0]["id"], "admin");
    assert_eq!(s["nodes"]["relabelled"][0]["after"], "Memcached");
    assert_eq!(s["edges"]["relabelled"][0]["after"], "HTTP/3");
    assert!(
        s["edges"]["removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["from"] == "cloud.api.b" && e["to"] == "cloud.cache")
    );
    check_png(&res, Some("before"));
    check_png(&res, Some("after"));
}
