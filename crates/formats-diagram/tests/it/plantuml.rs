//! Integration tests over real example files.
#![cfg(feature = "plantuml")]

use crate::common;

use common::*;
use serde_json::json;

#[test]
fn inspect_types_and_counts() {
    let r = registry();
    let c = ctx("puml-inspect");
    for (file, ty, nodes, edges, clusters) in [
        ("sequence.puml", "sequence", 3, 5, 0),
        ("class.puml", "class", 5, 4, 3),
        ("state.puml", "state", 7, 9, 2),
        ("usecase.puml", "description", 7, 4, 2),
        ("mindmap.puml", "mindmap", 12, 11, 0),
        ("activity.puml", "activity", 0, 0, 0),
    ] {
        let f = fixture(file);
        let fmt = format(&r, &f);
        assert_eq!(fmt.info().id, "plantuml");
        let s = fmt.inspect(&c, &f, &json!({})).unwrap().summary;
        assert_eq!(s["diagram_type"], ty, "{file}");
        assert_eq!(s["valid"], true, "{file}: {}", s["errors"]);
        assert_eq!(s["counts"]["nodes"], nodes, "{file}: {}", s["nodes"]);
        assert_eq!(s["counts"]["edges"], edges, "{file}");
        assert_eq!(s["counts"]["clusters"], clusters, "{file}");
    }
    let s = format(&r, &fixture("activity.puml"))
        .inspect(&c, &fixture("activity.puml"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["stats"]["actions"], 4, "{}", s["stats"]);
    assert_eq!(s["stats"]["decisions"], 1);
    let s = format(&r, &fixture("sequence.puml"))
        .inspect(&c, &fixture("sequence.puml"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["title"], "Authentication");
    assert_eq!(s["node_kinds"]["database"], 1);
}

#[test]
fn query_class_members_and_relations() {
    let r = registry();
    let f = fixture("class.puml");
    let fmt = format(&r, &f);
    let c = ctx("puml-query");
    let q = fmt
        .query(&c, &f, &json!({"what": "nodes", "cluster": "net.dummy"}))
        .unwrap();
    let ids: Vec<&str> = rows(&q).iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            "net.dummy.AbstractList",
            "net.dummy.List",
            "net.dummy.ArrayList"
        ]
    );
    let q = fmt
        .query(&c, &f, &json!({"what": "nodes", "kind": "enum"}))
        .unwrap();
    assert!(
        rows(&q)[0]["attrs"].as_str().unwrap().contains("DAYS"),
        "{:?}",
        rows(&q)
    );
    let q = fmt
        .query(
            &c,
            &f,
            &json!({"what": "edges", "attrs": {"relation": "composition"}}),
        )
        .unwrap();
    assert_eq!(rows(&q).len(), 1);
    assert_eq!(rows(&q)[0]["label"], "contains");
    assert!(
        rows(&q)[0]["attrs"]
            .as_str()
            .unwrap()
            .contains("cardinality_to=many")
    );
    let q = fmt.query(&c, &f, &json!({"what": "clusters"})).unwrap();
    assert_eq!(q.summary["total"], 3);

    let f = fixture("sequence.puml");
    let q = format(&r, &f)
        .query(&c, &f, &json!({"what": "edges", "to": "User"}))
        .unwrap();
    assert_eq!(q.summary["total"], 2);
    assert_eq!(rows(&q)[0]["line"], "11");
    assert!(
        rows(&q)[0]["attrs"]
            .as_str()
            .unwrap()
            .contains("line=dotted")
    );
}

#[test]
fn render_every_type() {
    let r = registry();
    for file in [
        "sequence.puml",
        "class.puml",
        "state.puml",
        "usecase.puml",
        "activity.puml",
        "mindmap.puml",
    ] {
        let f = fixture(file);
        let fmt = format(&r, &f);
        let c = ctx(&format!("puml-render-{file}"));
        let res = fmt
            .render(&c, &f, &json!({}))
            .unwrap_or_else(|e| panic!("{file}: {e}"));
        assert_eq!(check_png(&res, None).0, 1600);
        let svg = svg_text(&res);
        assert!(svg.contains("<text"), "{file}: no text drawn");
        let dark = fmt
            .render(&c, &f, &json!({"theme": "dark", "width": 900}))
            .unwrap();
        assert_eq!(check_png(&dark, None).0, 900);
    }
}

#[test]
fn syntax_error_line() {
    let r = registry();
    let f = variant(&fixture("class.puml"), "puml-bad", |s| {
        s.replace(
            "AbstractList <|-- ArrayList",
            "AbstractList <|-- -- ArrayList {{",
        )
    });
    let fmt = format(&r, &f);
    let s = fmt
        .inspect(&ctx("puml-bad"), &f, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["valid"], false);
    assert_eq!(s["errors"][0]["line"], 21, "{}", s["errors"]);
    assert!(fmt.render(&ctx("puml-bad-r"), &f, &json!({})).is_err());
}

#[test]
fn convert_and_diff() {
    let r = registry();
    let a = fixture("sequence.puml");
    let fmt = format(&r, &a);
    let c = ctx("puml-convert");
    let res = fmt.convert(&c, &a, "json", &json!({})).unwrap();
    let g: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&res.outputs[0].path).unwrap()).unwrap();
    assert_eq!(g["edges"][1]["label"], "lookup(user)");
    let res = fmt.convert(&c, &a, "dot", &json!({})).unwrap();
    assert!(
        std::fs::read_to_string(&res.outputs[0].path)
            .unwrap()
            .contains("User -> Web [label=\"Authentication Request\"]")
    );
    assert_eq!(
        fmt.convert(&c, &a, "png", &json!({})).unwrap().outputs[0].mime,
        "image/png"
    );

    let b = variant(&a, "puml-diff", |s| {
        s.replace("Web -> DB: lookup(user)", "Web -> DB: findUser(name)")
            .replace(
                "DB --> Web: record",
                "DB --> Web: record\nWeb -> Cache: store",
            )
    });
    let res = fmt.diff(&ctx("puml-diff"), &a, &b, &json!({})).unwrap();
    let s = &res.summary;
    assert_eq!(s["nodes"]["added"][0]["id"], "Cache");
    assert_eq!(s["edges"]["relabelled"][0]["after"], "findUser(name)");
    assert_eq!(s["edges"]["added"][0]["to"], "Cache");
    check_png(&res, Some("before"));
    check_png(&res, Some("after"));
}

#[test]
fn render_draws_package_boxes() {
    let r = registry();
    let f = fixture("class.puml");
    let res = format(&r, &f)
        .render(&ctx("puml-packages"), &f, &json!({}))
        .unwrap();
    let svg = svg_text(&res);
    let layer = &svg[svg.find("<g class=\"clusters\">").expect("cluster layer")..];
    // net > net.dummy nested, and util.
    for label in [">net</text>", ">dummy</text>", ">util</text>"] {
        assert!(layer.contains(label), "{label} missing");
    }
    check_png(&res, None);
}
