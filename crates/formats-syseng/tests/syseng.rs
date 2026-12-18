//! Tests on real files: ReqIF from the strictdoc reqif suite (Eclipse RMF, DOORS, Polarion, ProR exports),
//! SysML v2 from the OMG SysML-v2-Release examples, Capella from the py-capellambse test models.

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, Registry};
use serde_json::{json, Value};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Output dir: $SYSENG_TEST_OUT/<test> when set (to look at the images), else a temp dir.
fn ctx(test: &str) -> (Ctx, Option<tempfile::TempDir>) {
    match std::env::var_os("SYSENG_TEST_OUT") {
        Some(d) => (
            Ctx::new(PathBuf::from(d).join(test), Duration::from_secs(60)).unwrap(),
            None,
        ),
        None => {
            let t = tempfile::tempdir().unwrap();
            (
                Ctx::new(t.path().join("out"), Duration::from_secs(60)).unwrap(),
                Some(t),
            )
        }
    }
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_syseng::register(&mut r);
    r
}

static REG: std::sync::LazyLock<Registry> = std::sync::LazyLock::new(reg);

fn fmt(id: &str) -> &'static dyn Format {
    REG.get(id).unwrap()
}

fn png_ok(p: &Path) {
    let b = std::fs::read(p).unwrap();
    assert!(b.starts_with(b"\x89PNG"), "{} is not a PNG", p.display());
    assert!(
        b.len() > 4000,
        "{} looks empty ({} bytes)",
        p.display(),
        b.len()
    );
}

fn role_png<'a>(r: &'a formats::OpResult, role: &str) -> &'a Path {
    &r.outputs
        .iter()
        .find(|o| o.role.as_deref() == Some(role) && o.path.extension().is_some_and(|e| e == "png"))
        .unwrap_or_else(|| panic!("no {role} png in {:?}", r.outputs))
        .path
}

// ------------------------------------------------------------------------------------------------ registry

#[test]
fn registry_detects_each_format() {
    let r = reg();
    assert_eq!(
        r.detect(&fx("rmf_spec_relation.reqif")).unwrap().info().id,
        "reqif"
    );
    assert_eq!(r.detect(&fx("tc1700.reqifz")).unwrap().info().id, "reqif");
    assert_eq!(
        r.detect(&fx("flashlight.sysml")).unwrap().info().id,
        "sysml"
    );
    assert_eq!(
        r.detect(&fx("model_test_7.capella")).unwrap().info().id,
        "capella"
    );
    assert_eq!(
        r.detect(&fx("TestItems.aird")).unwrap().info().id,
        "capella"
    );
    for f in r.list() {
        assert_eq!(f.family, "systems");
        for op in f.ops {
            let s = r.get(f.id).unwrap().args_schema(*op);
            assert_eq!(s["type"], "object", "{} {:?}", f.id, op);
        }
    }
}

// ------------------------------------------------------------------------------------------------ ReqIF

#[test]
fn reqif_inspect_relations_and_hierarchy() {
    let (c, _t) = ctx("reqif_inspect");
    let r = fmt("reqif")
        .inspect(&c, &fx("rmf_spec_relation.reqif"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["meta"]["header"]["title"], "Test data RIF72");
    assert_eq!(s["kinds"]["spec-object"], 2);
    assert_eq!(s["kinds"]["spec-hierarchy"], 2);
    assert_eq!(s["trace_relations"], 1);
    assert_eq!(s["relation_kinds"]["SpecRelationType1"], 1);
    assert_eq!(s["unresolved_count"], 0);
    assert_eq!(s["specifications"][0]["hierarchy_nodes"], 2);
    let attrs = &s["spec_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "spec-object-type")
        .unwrap()["attributes"];
    assert!(attrs.to_string().contains("(INTEGER)"), "{attrs}");
}

#[test]
fn reqif_xhtml_enum_and_reqifz() {
    let (c, _t) = ctx("reqif_values");
    let f = fmt("reqif");
    let q = f
        .query(
            &c,
            &fx("xhtml_attribute.reqif"),
            &json!({"kind": "spec-object"}),
        )
        .unwrap();
    let el = &q.summary["elements"][0];
    let text = el["attrs"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_str().unwrap())
        .collect::<Vec<_>>()
        .join("|");
    assert!(
        text.contains("Delay <= 5s"),
        "XHTML text content expected: {text}"
    );
    assert!(
        !text.contains("<xhtml") && !text.contains("<p>"),
        "XHTML must be flattened to text: {text}"
    );

    let r = f.inspect(&c, &fx("enumeration.reqif"), &json!({})).unwrap();
    assert!(
        r.summary["kinds"]["enum-value"].as_u64().unwrap() >= 2,
        "{}",
        r.summary["kinds"]
    );

    let z = f.inspect(&c, &fx("tc1700.reqifz"), &json!({})).unwrap();
    assert!(z.summary["elements"].as_u64().unwrap() > 0);
    assert!(z.summary["meta"]["documents"][0]
        .as_str()
        .unwrap()
        .ends_with(".reqif"));
}

#[test]
fn reqif_polarion_export() {
    let (c, _t) = ctx("reqif_polarion");
    let f = fmt("reqif");
    let r = f.inspect(&c, &fx("polarion.reqif"), &json!({})).unwrap();
    let n = r.summary["kinds"]["spec-object"].as_u64().unwrap();
    assert!(n > 20, "{n}");
    assert_eq!(
        r.summary["unresolved_count"], 0,
        "{}",
        r.summary["unresolved"]
    );
    // Text search over attribute values; CSV forced.
    let q = f
        .query(
            &c,
            &fx("polarion.reqif"),
            &json!({"kind": "spec-object", "csv": true}),
        )
        .unwrap();
    assert_eq!(q.summary["count"].as_u64().unwrap(), n);
    let csv = std::fs::read_to_string(&q.outputs[0].path).unwrap();
    assert!(csv.lines().filter(|l| !l.is_empty()).count() as u64 > n);
    let md = f
        .convert(&c, &fx("polarion.reqif"), "md", &json!({}))
        .unwrap();
    let text = std::fs::read_to_string(&md.outputs[0].path).unwrap();
    assert!(
        text.matches("\n### ").count() >= 1,
        "{}",
        &text[..text.len().min(800)]
    );
}

#[test]
fn reqif_query_trace_and_relations() {
    let (c, _t) = ctx("reqif_query");
    let f = fmt("reqif");
    let p = fx("rmf_spec_relation.reqif");
    let t = f.query(&c, &p, &json!({"mode": "trace"})).unwrap();
    assert_eq!(t.summary["trace_relations"], 1);
    assert_eq!(t.summary["requirements"], 2);
    let traced = t.summary["traced"].as_array().unwrap();
    assert_eq!(traced.len(), 2);
    let rel = f.query(&c, &p, &json!({"mode": "relations", "element": "2c84e85a-59d1-11da-8ef5-afdbd01c7a79", "direction": "out"})).unwrap();
    assert!(rel.summary["relations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["kind"] == "SpecRelationType1"
            && r["target"] == "2c84e85a-59d1-11da-8ef5-afdbd01c7a71"));
    let by_attr = f
        .query(&c, &p, &json!({"attribute": {"contains": "hugo"}}))
        .unwrap();
    assert_eq!(by_attr.summary["count"], 1);
    assert!(f.query(&c, &p, &json!({"mode": "bogus"})).is_err());
}

#[test]
fn reqif_render_convert() {
    let (c, _t) = ctx("reqif_render");
    let f = fmt("reqif");
    let p = fx("polarion.reqif");
    let r = f.render(&c, &p, &json!({})).unwrap();
    png_ok(role_png(&r, "tree"));
    let r2 = f
        .render(
            &c,
            &fx("rmf_spec_relation.reqif"),
            &json!({"view": "trace"}),
        )
        .unwrap();
    png_ok(role_png(&r2, "trace"));
    let csv = f
        .convert(&c, &fx("rmf_spec_relation.reqif"), "csv", &json!({}))
        .unwrap();
    let text = std::fs::read_to_string(&csv.outputs[0].path).unwrap();
    let first = text.lines().next().unwrap();
    assert!(
        first.starts_with("specification,section,level,identifier,type,label"),
        "{first}"
    );
    assert!(
        text.contains(",1.1,2,2c84e85a-59d1-11da-8ef5-afdbd01c7a71,"),
        "{text}"
    );
    let j = f
        .convert(&c, &fx("rmf_spec_relation.reqif"), "json", &json!({}))
        .unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&j.outputs[0].path).unwrap()).unwrap();
    assert!(v["elements"].as_array().unwrap().len() > 5);
}

#[test]
fn reqif_edit_then_diff() {
    let (c, _t) = ctx("reqif_edit");
    let f = fmt("reqif");
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("a.reqif");
    std::fs::copy(fx("rmf_spec_relation.reqif"), &src).unwrap();
    let orig = std::fs::read(&src).unwrap();
    let out = dir.path().join("b.reqif");
    let e = f
        .edit(&c, &src, &json!({"id": "2c84e85a-59d1-11da-8ef5-afdbd01c7a71", "attribute": "Author", "value": "Erika <Musterfrau> & Co", "out": out}))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(std::fs::read(&src).unwrap(), orig, "input must not change");
    assert_eq!(e.summary["before"], "Hugo");
    assert_eq!(
        e.summary["element_after"]["attrs"]["Author"],
        "Erika <Musterfrau> & Co"
    );
    // Typed values are validated.
    assert!(f.edit(&c, &src, &json!({"id": "2c84e85a-59d1-11da-8ef5-afdbd01c7a71", "attribute": "Age", "value": "x", "out": dir.path().join("x.reqif")})).is_err());
    let e2 = f.edit(&c, &out, &json!({"id": "2c84e85a-59d1-11da-8ef5-afdbd01c7a71", "attribute": "Age", "value": 42, "in_place": true})).unwrap();
    assert_eq!(e2.summary["element_after"]["attrs"]["Age"], "42");
    // Unknown attribute names list the real ones.
    let err = f.edit(&c, &src, &json!({"id": "2c84e85a-59d1-11da-8ef5-afdbd01c7a71", "attribute": "Nope", "value": "1"})).unwrap_err();
    assert!(err.to_string().contains("Author"), "{err}");

    let d = f.diff(&c, &src, &out, &json!({})).unwrap();
    let s = &d.summary;
    // The object, and the hierarchy node whose label follows it.
    assert_eq!(s["counts"]["elements_changed"], 2, "{s}");
    let ch = s["changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "2c84e85a-59d1-11da-8ef5-afdbd01c7a71")
        .unwrap();
    let fields: Vec<&str> = ch["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["field"].as_str().unwrap())
        .collect();
    assert!(
        fields.contains(&"attr:Author") && fields.contains(&"attr:Age"),
        "{fields:?}"
    );
    png_ok(role_png(&d, "before"));
    png_ok(role_png(&d, "after"));
}

#[test]
fn reqif_edit_xhtml_enum_and_reqifz() {
    let (c, _t) = ctx("reqif_edit2");
    let f = fmt("reqif");
    let dir = tempfile::tempdir().unwrap();
    // XHTML attribute.
    let x = f
        .query(
            &c,
            &fx("xhtml_attribute.reqif"),
            &json!({"kind": "spec-object"}),
        )
        .unwrap();
    let id = x.summary["elements"][0]["id"].as_str().unwrap().to_string();
    let attrs = x.summary["elements"][0]["attrs"].as_object().unwrap();
    let attr = attrs
        .iter()
        .find(|(_, v)| v.as_str().unwrap().contains("Delay"))
        .unwrap()
        .0
        .clone();
    let out = dir.path().join("x.reqif");
    let e = f.edit(&c, &fx("xhtml_attribute.reqif"), &json!({"id": id, "attribute": attr, "value": "First line\n\nSecond <para>", "out": out})).unwrap();
    assert_eq!(e.summary["attribute_type"], "XHTML");
    assert_eq!(
        e.summary["element_after"]["attrs"][&attr],
        "First line\nSecond <para>"
    );
    // Enumeration attribute.
    let en = f
        .query(
            &c,
            &fx("enumeration.reqif"),
            &json!({"kind": "spec-object"}),
        )
        .unwrap();
    if let Some(obj) = en.summary["elements"].as_array().unwrap().first() {
        let enum_vals = f
            .query(&c, &fx("enumeration.reqif"), &json!({"kind": "enum-value"}))
            .unwrap();
        let last = enum_vals.summary["elements"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["name"]
            .as_str()
            .unwrap()
            .to_string();
        let attr_defs = f.query(&c, &fx("enumeration.reqif"), &json!({"kind": "attribute-definition", "attribute": {"name": "type", "contains": "ENUMERATION"}})).unwrap();
        let an = attr_defs.summary["elements"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        let e = f.edit(&c, &fx("enumeration.reqif"), &json!({"id": obj["id"], "attribute": an, "value": last, "out": dir.path().join("e.reqif")})).unwrap();
        assert_eq!(e.summary["element_after"]["attrs"][&an], last);
    }
    // reqifz: rewritten archive with the edited entry.
    let z = f
        .query(&c, &fx("tc1700.reqifz"), &json!({"kind": "spec-object"}))
        .unwrap();
    let obj = &z.summary["elements"][0];
    let zid = obj["id"].as_str().unwrap();
    let zattr = obj["attrs"]
        .as_object()
        .unwrap()
        .keys()
        .find(|k| *k != "LAST-CHANGE")
        .unwrap()
        .clone();
    let zout = dir.path().join("z.reqifz");
    let ze = f
        .edit(
            &c,
            &fx("tc1700.reqifz"),
            &json!({"id": zid, "attribute": zattr, "value": "changed by test", "out": zout}),
        )
        .unwrap();
    assert_eq!(
        ze.summary["element_after"]["attrs"][&zattr],
        "changed by test"
    );
    let zz = f.inspect(&c, &zout, &json!({})).unwrap();
    assert_eq!(
        zz.summary["elements"],
        f.inspect(&c, &fx("tc1700.reqifz"), &json!({}))
            .unwrap()
            .summary["elements"]
    );
}

// ------------------------------------------------------------------------------------------------ SysML v2

#[test]
fn sysml_flashlight_structure() {
    let (c, _t) = ctx("sysml_flashlight");
    let f = fmt("sysml");
    let r = f.inspect(&c, &fx("flashlight.sysml"), &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["unresolved_count"], 0, "{}", s["unresolved"]);
    assert_eq!(s["kinds"]["port def"], 2);
    assert_eq!(s["kinds"]["part"], 4);
    assert_eq!(
        s["connections"].as_u64().unwrap(),
        3,
        "interface + two succession flows"
    );
    let q = f.query(&c, &fx("flashlight.sysml"), &json!({"mode": "relations", "element": "'Flashlight Example'::context::flashlight::onOffCmdPort"})).unwrap();
    let rels = q.summary["relations"].as_array().unwrap();
    assert!(
        rels.iter().any(|r| r["kind"] == "typed_by"
            && r["target"] == "'Flashlight Example'::OnOffCmdPort"
            || r["kind"] == "typed_by" && r["target_name"] == "OnOffCmdPort"),
        "{rels:?}"
    );
    let b = f
        .render(
            &c,
            &fx("flashlight.sysml"),
            &json!({"view": "block", "element": "context"}),
        )
        .unwrap();
    png_ok(role_png(&b, "block"));
    assert_eq!(b.summary["views"][0]["connections"], 1);
}

#[test]
fn sysml_vehicle_model_resolves() {
    let (c, _t) = ctx("sysml_vehicle");
    let f = fmt("sysml");
    let p = fx("simple_vehicle_model.sysml");
    let r = f.inspect(&c, &p, &json!({"depth": 2})).unwrap();
    std::fs::write(
        c.out_dir.join("inspect.json"),
        serde_json::to_vec_pretty(&r.summary).unwrap(),
    )
    .unwrap();
    let s = &r.summary;
    assert!(s["elements"].as_u64().unwrap() > 800, "{}", s["elements"]);
    assert!(s["kinds"]["part def"].as_u64().unwrap() >= 35);
    assert!(s["kinds"]["requirement def"].as_u64().unwrap() >= 4);
    let unresolved = s["unresolved_count"].as_u64().unwrap();
    assert!(
        unresolved <= 5,
        "unresolved {unresolved}: {}",
        s["unresolved"]
    );
    assert!(
        s["diagnostics_count"].as_u64().unwrap_or(0) < 5,
        "{}",
        s["diagnostics"]
    );
    // Traceability: satisfy relations from the model.
    let t = f.query(&c, &p, &json!({"mode": "trace"})).unwrap();
    assert!(
        t.summary["trace_relations"].as_u64().unwrap() >= 5,
        "{}",
        t.summary
    );
    let rk = &s["relation_kinds"];
    for k in [
        "satisfies",
        "allocates",
        "transition",
        "succession",
        "connects",
        "typed_by",
        "redefines",
        "performs",
        "exhibits",
    ] {
        assert!(rk[k].as_u64().unwrap_or(0) > 0, "no {k} relations: {rk}");
    }
    let r = f.render(&c, &p, &json!({})).unwrap();
    png_ok(role_png(&r, "tree"));
    png_ok(role_png(&r, "block"));
    png_ok(role_png(&r, "trace"));
    let j = f.convert(&c, &p, "csv", &json!({})).unwrap();
    assert_eq!(j.outputs.len(), 2);
}

#[test]
fn sysml_states_actions_requirements() {
    let (c, _t) = ctx("sysml_small");
    let f = fmt("sysml");
    let st = f.inspect(&c, &fx("StateTest.sysml"), &json!({})).unwrap();
    assert!(
        st.summary["relation_kinds"]["transition"].as_u64().unwrap() >= 5,
        "{}",
        st.summary["relation_kinds"]
    );
    let q = f.query(&c, &fx("StateTest.sysml"), &json!({"mode": "relations", "element": "StateTest::S::T", "relation_kind": "triggered_by"})).unwrap();
    let _ = q;
    let act = f.inspect(&c, &fx("ActionTest.sysml"), &json!({})).unwrap();
    assert!(
        act.summary["relation_kinds"]["succession"]
            .as_u64()
            .unwrap()
            >= 1,
        "{}",
        act.summary
    );
    let rq = f
        .query(&c, &fx("RequirementTest.sysml"), &json!({"mode": "trace"}))
        .unwrap();
    assert!(
        rq.summary["trace_relations"].as_u64().unwrap() >= 2,
        "{}",
        rq.summary
    );
    let v = f
        .query(
            &c,
            &fx("VerificationTest.sysml"),
            &json!({"mode": "relations", "relation_kind": "verifies"}),
        )
        .unwrap();
    assert!(v.summary["count"].as_u64().unwrap() >= 2, "{}", v.summary);
    let hs = f
        .inspect(&c, &fx("HSUVRequirements.sysml"), &json!({}))
        .unwrap();
    assert!(hs.summary["requirements"].as_u64().unwrap() >= 2);
    let cn = f
        .inspect(&c, &fx("ConnectionTest.sysml"), &json!({}))
        .unwrap();
    assert!(
        cn.summary["connections"].as_u64().unwrap() >= 1,
        "{}",
        cn.summary
    );
}

#[test]
fn sysml_edit_rename_and_set_value_then_diff() {
    let (c, _t) = ctx("sysml_edit");
    let f = fmt("sysml");
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("flashlight.sysml");
    std::fs::copy(fx("flashlight.sysml"), &src).unwrap();
    let out = dir.path().join("renamed.sysml");
    let e = f.edit(&c, &src, &json!({"action": "rename", "element": "'Flashlight Example'::OnOffCmdPort", "new_name": "SwitchPort", "out": out})).unwrap();
    assert_eq!(e.summary["references_updated"], 2, "{}", e.summary);
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(
        text.contains("port def SwitchPort {")
            && text.contains("~SwitchPort;")
            && text.contains("onOffCmdPort: SwitchPort;")
    );
    assert!(!text.contains("OnOffCmdPort;"));
    // Names with spaces get quoted.
    let e2 = f.edit(&c, &out, &json!({"action": "rename", "element": "'Flashlight Example'::context::user", "new_name": "end user", "in_place": true})).unwrap();
    assert!(e2.summary["references_updated"].as_u64().unwrap() >= 1);
    assert!(std::fs::read_to_string(&out)
        .unwrap()
        .contains("connect 'end user'.onOffCmdPort to"));
    // set_value on a new and an existing attribute.
    let e3 = f.edit(&c, &out, &json!({"action": "set_value", "element": "'Flashlight Example'::context::flashlight", "attribute": "mass", "value": "0.2 [kg]", "in_place": true})).unwrap();
    assert_eq!(e3.summary["element_after"]["attrs"]["value"], "0.2 [kg]");
    let e4 = f.edit(&c, &out, &json!({"action": "set_value", "element": "'Flashlight Example'::context::flashlight::mass", "value": "0.25 [kg]", "in_place": true})).unwrap();
    assert_eq!(e4.summary["before"], "0.2 [kg]");
    assert_eq!(e4.summary["element_after"]["attrs"]["value"], "0.25 [kg]");
    // Duplicate names are refused.
    assert!(f.edit(&c, &src, &json!({"action": "rename", "element": "'Flashlight Example'::Light", "new_name": "OnOffCmd"})).is_err());

    let d = f.diff(&c, &src, &out, &json!({})).unwrap();
    let s = &d.summary;
    let added: Vec<&str> = s["added"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    let removed: Vec<&str> = s["removed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert!(
        added.contains(&"'Flashlight Example'::SwitchPort"),
        "{added:?}"
    );
    assert!(added.contains(&"'Flashlight Example'::context::flashlight::mass"));
    assert!(
        removed.contains(&"'Flashlight Example'::OnOffCmdPort"),
        "{removed:?}"
    );
    png_ok(role_png(&d, "before"));
    png_ok(role_png(&d, "after"));
}

// ------------------------------------------------------------------------------------------------ Capella

#[test]
fn capella_layers_and_exchanges() {
    let (c, _t) = ctx("capella_model");
    let f = fmt("capella");
    let p = fx("model_test_7.capella");
    let r = f.inspect(&c, &p, &json!({"depth": 3})).unwrap();
    let s = &r.summary;
    assert_eq!(s["meta"]["capella_version"], "7.0.0");
    for l in ["OA", "SA", "LA", "PA"] {
        assert!(s["layers"][l].is_object(), "no layer {l}: {}", s["layers"]);
    }
    assert_eq!(s["kinds"]["LogicalComponent"], 17);
    assert_eq!(s["kinds"]["PhysicalLink"], 10);
    assert!(s["layers"]["LA"]["component_exchanges"].as_u64().unwrap() > 0);
    assert!(s["relation_kinds"]["functional_exchange"].as_u64().unwrap() > 10);
    assert!(s["relation_kinds"]["allocates"].as_u64().unwrap() > 10);
    assert!(
        s["unresolved_count"].as_u64().unwrap() < 5,
        "{}",
        s["unresolved"]
    );

    let q = f
        .query(&c, &p, &json!({"kind": "LogicalComponent", "layer": "LA"}))
        .unwrap();
    assert_eq!(q.summary["count"], 17);
    let t = f.query(&c, &p, &json!({"mode": "trace"})).unwrap();
    assert!(t.summary["trace_relations"].as_u64().unwrap() > 10);
    assert!(
        t.summary["traced"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "Requirement"),
        "{}",
        t.summary["traced"]
    );

    let rr = f.render(&c, &p, &json!({})).unwrap();
    png_ok(role_png(&rr, "tree"));
    png_ok(role_png(&rr, "block"));
    png_ok(role_png(&rr, "trace"));
    let csv = f.convert(&c, &p, "csv", &json!({})).unwrap();
    let el = std::fs::read_to_string(&csv.outputs[0].path).unwrap();
    assert!(el.lines().count() > 900);
}

#[test]
fn capella_aird_lists_diagrams() {
    let (c, _t) = ctx("capella_aird");
    let f = fmt("capella");
    let r = f.inspect(&c, &fx("TestItems.aird"), &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["meta"]["semantic_loaded"][0], "TestItems.capella");
    assert!(s["meta"]["diagrams"].as_u64().unwrap() >= 1);
    let q = f
        .query(&c, &fx("TestItems.aird"), &json!({"kind": "Diagram"}))
        .unwrap();
    let d = &q.summary["elements"][0];
    assert!(
        d["attrs"]["diagram_type"]
            .as_str()
            .is_some_and(|t| !t.is_empty()),
        "{d}"
    );
    let rel = f
        .query(
            &c,
            &fx("TestItems.aird"),
            &json!({"mode": "relations", "relation_kind": "represents"}),
        )
        .unwrap();
    assert!(rel.summary["count"].as_u64().unwrap() >= 1);
}

#[test]
fn capella_diff_and_json() {
    let (c, _t) = ctx("capella_diff");
    let f = fmt("capella");
    let dir = tempfile::tempdir().unwrap();
    let a = fx("TestItems.capella");
    let text = std::fs::read_to_string(&a).unwrap();
    let q = f
        .query(&c, &a, &json!({"kind": "LogicalComponent*"}))
        .unwrap();
    let el = q.summary["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| !e["name"].as_str().unwrap().is_empty())
        .unwrap()
        .clone();
    let name = el["name"].as_str().unwrap();
    let b = dir.path().join("b.capella");
    let needle = format!("name=\"{name}\"");
    assert!(text.contains(&needle));
    std::fs::write(&b, text.replacen(&needle, "name=\"Renamed Component\"", 1)).unwrap();
    let d = f.diff(&c, &a, &b, &json!({})).unwrap();
    assert_eq!(d.summary["counts"]["elements_changed"], 1, "{}", d.summary);
    assert_eq!(
        d.summary["changed"][0]["changes"][0]["after"],
        "Renamed Component"
    );
    png_ok(role_png(&d, "after"));
    let j = f.convert(&c, &a, "json", &json!({})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&j.outputs[0].path).unwrap()).unwrap();
    assert!(v["relations"].as_array().unwrap().len() > 10);
}
