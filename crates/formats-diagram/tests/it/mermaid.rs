//! Integration tests over real example files.
#![cfg(feature = "mermaid")]

use crate::common;

use common::*;
use serde_json::json;

#[test]
fn inspect_families() {
    let r = registry();
    let c = ctx("mmd-inspect");
    // (file, diagram_type prefix, nodes, edges, clusters)
    for (file, ty, nodes, edges, clusters) in [
        ("flowchart.mmd", "flowchart", 5, 4, 2),
        ("sequence.mmd", "sequence", 2, 6, 0),
        ("class.mmd", "class", 4, 3, 0),
        ("er.mmd", "er", 4, 3, 0),
        ("mindmap.mmd", "mindmap", 15, 14, 0),
        ("pie.mmd", "pie", 3, 0, 0),
    ] {
        let f = fixture(file);
        let fmt = format(&r, &f);
        assert_eq!(fmt.info().id, "mermaid", "{file}");
        let s = fmt.inspect(&c, &f, &json!({})).unwrap().summary;
        assert!(
            s["diagram_type"].as_str().unwrap().starts_with(ty),
            "{file}: {}",
            s["diagram_type"]
        );
        assert_eq!(s["valid"], true, "{file}: {}", s["errors"]);
        assert_eq!(s["counts"]["nodes"], nodes, "{file} nodes: {}", s["nodes"]);
        assert_eq!(s["counts"]["edges"], edges, "{file} edges");
        assert_eq!(s["counts"]["clusters"], clusters, "{file} clusters");
    }
}

#[test]
fn state_concurrent_regions_are_clusters() {
    let r = registry();
    let f = fixture("state.mmd");
    let s = format(&r, &f)
        .inspect(&ctx("mmd-state"), &f, &json!({}))
        .unwrap()
        .summary;
    assert!(s["diagram_type"].as_str().unwrap().starts_with("state"));
    // Active plus its three concurrent regions.
    assert_eq!(s["counts"]["clusters"], 4, "{}", s["clusters"]);
    assert_eq!(s["clusters"][0]["label"], "Active");
    assert_eq!(s["clusters"][0]["children"].as_array().unwrap().len(), 3);
    let q = format(&r, &f)
        .query(
            &ctx("mmd-state-q"),
            &f,
            &json!({"what": "edges", "match": "CapsLock"}),
        )
        .unwrap();
    assert_eq!(q.summary["total"], 3);
}

#[test]
fn query_sequence_messages_and_class_relations() {
    let r = registry();
    let c = ctx("mmd-query");
    let f = fixture("sequence.mmd");
    let q = format(&r, &f)
        .query(&c, &f, &json!({"what": "edges", "from": "John"}))
        .unwrap();
    let labels: Vec<&str> = rows(&q)
        .iter()
        .map(|r| r["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        [
            "Hi Alice, I can hear you!",
            "I feel great!",
            "Yeah! See you there."
        ]
    );
    assert!(
        rows(&q)[0]["attrs"]
            .as_str()
            .unwrap()
            .contains("line=dotted")
    );

    let f = fixture("class.mmd");
    let q = format(&r, &f)
        .query(&c, &f, &json!({"what": "nodes", "match": "duck"}))
        .unwrap();
    assert_eq!(rows(&q).len(), 1);
    let attrs = rows(&q)[0]["attrs"].as_str().unwrap();
    assert!(
        attrs.contains("+swim()") && attrs.contains("+String beakColor"),
        "{attrs}"
    );
    let q = format(&r, &f)
        .query(
            &c,
            &f,
            &json!({"what": "edges", "attrs": {"relation": "extension"}}),
        )
        .unwrap();
    assert_eq!(q.summary["total"], 3);

    let f = fixture("er.mmd");
    let q = format(&r, &f)
        .query(&c, &f, &json!({"what": "edges", "node": "CAR"}))
        .unwrap();
    assert_eq!(q.summary["total"], 2);
}

#[test]
fn markdown_fenced_blocks() {
    let r = registry();
    let f = fixture("notes.md");
    let fmt = format(&r, &f);
    assert_eq!(fmt.info().id, "mermaid");
    let c = ctx("mmd-md");
    let s = fmt.inspect(&c, &f, &json!({})).unwrap().summary;
    let blocks = s["file"]["markdown_blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert!(
        blocks[0]["diagram_type"]
            .as_str()
            .unwrap()
            .starts_with("flowchart")
    );
    assert_eq!(blocks[1]["diagram_type"], "sequence");
    let s = fmt.inspect(&c, &f, &json!({"block": 1})).unwrap().summary;
    assert_eq!(s["diagram_type"], "sequence");
    let res = fmt.render(&c, &f, &json!({"block": 1})).unwrap();
    check_png(&res, None);
    assert!(fmt.inspect(&c, &f, &json!({"block": 7})).is_err());
}

#[test]
fn render_all_light_and_dark() {
    let r = registry();
    for file in [
        "flowchart.mmd",
        "sequence.mmd",
        "class.mmd",
        "state.mmd",
        "er.mmd",
        "pie.mmd",
        "mindmap.mmd",
    ] {
        let f = fixture(file);
        let fmt = format(&r, &f);
        let c = ctx(&format!("mmd-render-{file}"));
        let res = fmt
            .render(&c, &f, &json!({}))
            .unwrap_or_else(|e| panic!("{file}: {e}"));
        assert_eq!(check_png(&res, None).0, 1600);
        let svg = svg_text(&res);
        assert!(
            !svg.contains("<foreignObject"),
            "{file}: resvg cannot draw foreignObject labels"
        );
        let dark = fmt
            .render(&c, &f, &json!({"theme": "dark"}))
            .unwrap_or_else(|e| panic!("{file} dark: {e}"));
        check_png(&dark, None);
    }
}

#[test]
fn syntax_error_has_line() {
    let r = registry();
    let f = variant(&fixture("sequence.mmd"), "mmd-bad", |s| {
        s.replace("John-->>-Alice: I feel great!", "John-->>>>{{-Alice")
    });
    let fmt = format(&r, &f);
    let s = fmt
        .inspect(&ctx("mmd-bad"), &f, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["valid"], false);
    assert_eq!(s["errors"][0]["line"], 12, "{}", s["errors"]);
    let err = fmt
        .render(&ctx("mmd-bad-r"), &f, &json!({}))
        .unwrap_err()
        .to_string();
    assert!(err.contains("line 12"), "{err}");
}

#[test]
#[cfg(feature = "dot")]
fn convert_targets() {
    let r = registry();
    let f = fixture("flowchart.mmd");
    let fmt = format(&r, &f);
    let c = ctx("mmd-convert");
    let res = fmt.convert(&c, &f, "json", &json!({})).unwrap();
    let g: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&res.outputs[0].path).unwrap()).unwrap();
    assert_eq!(g["clusters"].as_array().unwrap().len(), 2);
    assert!(
        g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "top1" && n["cluster"] == "subgraph1")
    );
    let res = fmt.convert(&c, &f, "dot", &json!({})).unwrap();
    let dot = std::fs::read_to_string(&res.outputs[0].path).unwrap();
    assert!(dot.contains("subgraph cluster_subgraph1"), "{dot}");
    // The DOT we emit is valid DOT for our own reader.
    let dot_fmt = r.get("dot").unwrap();
    let s = dot_fmt
        .inspect(&c, &res.outputs[0].path, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["valid"], true, "{}", s["errors"]);
    assert_eq!(s["counts"]["nodes"], 5);
    assert_eq!(
        fmt.convert(&c, &f, "svg", &json!({})).unwrap().outputs[0].mime,
        "image/svg+xml"
    );
    assert_eq!(
        fmt.convert(&c, &f, "png", &json!({})).unwrap().outputs[0].mime,
        "image/png"
    );
}

#[test]
fn diff_flowchart() {
    let r = registry();
    let a = fixture("flowchart.mmd");
    let b = variant(&a, "mmd-diff", |s| {
        s.replace(
            "top1[top] --> bottom1[bottom]",
            "top1[Top!] --> bottom1[bottom]\n        bottom1 --> extra[Extra]",
        )
        .replace("outside ---> top2", "")
    });
    let res = format(&r, &a)
        .diff(&ctx("mmd-diff"), &a, &b, &json!({}))
        .unwrap();
    let s = &res.summary;
    assert_eq!(s["nodes"]["added"][0]["id"], "extra");
    assert_eq!(s["nodes"]["relabelled"][0]["after"], "Top!");
    assert_eq!(s["edges"]["added"][0]["from"], "bottom1");
    assert_eq!(s["edges"]["removed"][0]["to"], "top2");
    check_png(&res, Some("before"));
    check_png(&res, Some("after"));
}
