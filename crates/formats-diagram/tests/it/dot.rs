//! Integration tests over real example files.
#![cfg(feature = "dot")]

use crate::common;

use common::*;
use serde_json::json;

#[test]
fn inspect_cluster_example() {
    let r = registry();
    let f = fixture("cluster.gv");
    let fmt = format(&r, &f);
    assert_eq!(fmt.info().id, "dot");
    let res = fmt.inspect(&ctx("dot-inspect"), &f, &json!({})).unwrap();
    let s = &res.summary;
    assert_eq!(s["diagram_type"], "digraph");
    assert_eq!(s["counts"]["nodes"], 10);
    assert_eq!(s["counts"]["edges"], 13);
    assert_eq!(s["counts"]["clusters"], 2);
    assert_eq!(s["clusters"][0]["label"], "process #1");
    assert_eq!(s["clusters"][0]["nodes"], 4);
    assert_eq!(s["valid"], true);
}

#[test]
fn inspect_reports_syntax_error_line() {
    let r = registry();
    let f = variant(&fixture("fsm.gv"), "dot-bad", |s| {
        s.replace("LR_5 -> LR_7 [ label = \"S(b)\" ];", "LR_5 -> -> LR_7;")
    });
    let res = format(&r, &f)
        .inspect(&ctx("dot-bad"), &f, &json!({}))
        .unwrap();
    assert_eq!(res.summary["valid"], false);
    assert_eq!(
        res.summary["errors"][0]["line"], 12,
        "{}",
        res.summary["errors"]
    );
}

#[test]
fn query_edges_by_node_and_attrs() {
    let r = registry();
    let f = fixture("fsm.gv");
    let fmt = format(&r, &f);
    let c = ctx("dot-query");
    let res = fmt
        .query(&c, &f, &json!({"what": "edges", "from": "LR_2"}))
        .unwrap();
    assert_eq!(rows(&res).len(), 3);
    assert_eq!(rows(&res)[0]["label"], "SS(b)");
    let res = fmt
        .query(
            &c,
            &f,
            &json!({"what": "nodes", "attrs": {"shape": "doublecircle"}}),
        )
        .unwrap();
    let ids: Vec<&str> = rows(&res)
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["LR_0", "LR_3", "LR_4", "LR_8"]);
    let res = fmt
        .query(&c, &f, &json!({"what": "edges", "match": "^S\\(a\\)$"}))
        .unwrap();
    assert_eq!(res.summary["total"], 5);
}

#[test]
fn render_light_and_dark() {
    let r = registry();
    for name in ["cluster.gv", "fsm.gv", "unix.gv", "datastruct.gv"] {
        let f = fixture(name);
        let fmt = format(&r, &f);
        let c = ctx(&format!("dot-render-{name}"));
        let res = fmt
            .render(&c, &f, &json!({}))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let (w, _) = check_png(&res, None);
        assert_eq!(w, 1600);
        assert!(svg_text(&res).contains("<svg"));
        let dark = fmt
            .render(&c, &f, &json!({"theme": "dark", "width": 800}))
            .unwrap();
        assert_eq!(check_png(&dark, None).0, 800);
    }
}

#[test]
fn convert_json_dot_svg() {
    let r = registry();
    let f = fixture("unix.gv");
    let fmt = format(&r, &f);
    let c = ctx("dot-convert");
    let res = fmt.convert(&c, &f, "json", &json!({})).unwrap();
    let g: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&res.outputs[0].path).unwrap()).unwrap();
    assert_eq!(g["nodes"].as_array().unwrap().len(), 41);
    assert!(
        g["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["from"] == "2 BSD" && e["to"] == "2.8 BSD")
    );
    let res = fmt.convert(&c, &f, "dot", &json!({})).unwrap();
    let dot = std::fs::read_to_string(&res.outputs[0].path).unwrap();
    assert!(dot.starts_with("digraph"));
    assert!(fmt.convert(&c, &f, "svg", &json!({})).unwrap().outputs[0].mime == "image/svg+xml");
    assert!(fmt.convert(&c, &f, "png", &json!({})).unwrap().outputs[0].mime == "image/png");
    assert!(fmt.convert(&c, &f, "pdf", &json!({})).is_err());
}

#[test]
fn diff_structural_with_images() {
    let r = registry();
    let a = fixture("cluster.gv");
    let b = variant(&a, "dot-diff", |s| {
        s.replace("a3 -> end;", "a3 -> fin;")
            .replace("label = \"process #2\";", "label = \"process two\";")
            .replace(
                "end [shape=Msquare];",
                "end [shape=Msquare, label=\"END\"];",
            )
    });
    let fmt = format(&r, &a);
    let res = fmt.diff(&ctx("dot-diff"), &a, &b, &json!({})).unwrap();
    let s = &res.summary;
    assert_eq!(s["identical"], false);
    assert_eq!(s["nodes"]["added"][0]["id"], "fin");
    assert_eq!(s["nodes"]["relabelled"][0]["id"], "end");
    assert_eq!(s["edges"]["added"][0]["to"], "fin");
    assert_eq!(s["edges"]["removed"][0]["to"], "end");
    assert_eq!(s["clusters"]["relabelled"][0]["after"], "process two");
    check_png(&res, Some("before"));
    check_png(&res, Some("after"));
}

#[test]
fn render_draws_cluster_boxes() {
    let r = registry();
    let f = fixture("cluster.gv");
    let res = format(&r, &f)
        .render(&ctx("dot-clusters"), &f, &json!({}))
        .unwrap();
    let svg = svg_text(&res);
    let layer = &svg[svg.find("<g class=\"clusters\">").expect("cluster layer")..];
    assert_eq!(
        layer.matches("<rect").count()
            - layer[layer.find("</g>").unwrap()..]
                .matches("<rect")
                .count(),
        2
    );
    assert!(layer.contains(">process #1</text>") && layer.contains(">process #2</text>"));
    // process #1 is style=filled, color=lightgrey; process #2 has color=blue.
    assert!(layer.contains("fill=\"lightgrey\""), "{layer}");
    assert!(layer.contains("stroke=\"blue\""), "{layer}");
    check_png(&res, None);
}
