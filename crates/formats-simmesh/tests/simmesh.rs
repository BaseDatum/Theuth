//! End-to-end tests of the simulation mesh formats on real files.

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, Op, OpResult, Registry};
use serde_json::{Value, json};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_simmesh::register(&mut r);
    r
}

struct T {
    _dir: tempfile::TempDir,
    ctx: Ctx,
}

fn ctx() -> T {
    let dir = tempfile::tempdir().unwrap();
    let out = match std::env::var_os("SIMMESH_TEST_OUT") {
        Some(d) => PathBuf::from(d),
        None => dir.path().join("out"),
    };
    let ctx = Ctx::new(out, Duration::from_secs(120)).unwrap();
    T { _dir: dir, ctx }
}

fn fmt<'a>(r: &'a Registry, file: &str) -> &'a dyn Format {
    r.detect(&fx(file))
        .unwrap_or_else(|e| panic!("detect {file}: {e}"))
}

fn inspect(r: &Registry, t: &T, path: &Path) -> Value {
    r.detect(path)
        .unwrap()
        .inspect(&t.ctx, path, &json!({}))
        .unwrap()
        .summary
}

fn kind_count(s: &Value, k: &str) -> u64 {
    s["elements_by_kind"][k].as_u64().unwrap_or(0)
}

/// Total volume of 3D elements: mean × count over every solid kind in the quality block.
fn solid_volume(s: &Value) -> f64 {
    s["quality"]["by_kind"]
        .as_object()
        .unwrap()
        .values()
        .filter(|v| v["measure"] == "volume")
        .map(|v| v["mean"].as_f64().unwrap() * v["count"].as_f64().unwrap())
        .sum()
}

fn assert_png(o: &OpResult, role: Option<&str>) -> PathBuf {
    let out = o
        .outputs
        .iter()
        .find(|x| {
            x.path.extension().is_some_and(|e| e == "png")
                && (role.is_none() || x.role.as_deref() == role)
        })
        .expect("png output");
    let b = std::fs::read(&out.path).unwrap();
    assert_eq!(&b[1..4], b"PNG");
    let w = u32::from_be_bytes(b[16..20].try_into().unwrap());
    assert!(w >= 1000, "png width {w}");
    assert!(
        b.len() > 20_000,
        "png suspiciously small: {} bytes",
        b.len()
    );
    out.path.clone()
}

// ------------------------------------------------------------------ detection

#[test]
fn registry_detects_each_format() {
    let r = reg();
    assert_eq!(fmt(&r, "insulated-2.2.msh").info().id, "gmsh");
    assert_eq!(fmt(&r, "bracket-4.1-bin.msh").info().id, "gmsh");
    assert_eq!(fmt(&r, "UUea.inp").info().id, "abaqus_inp");
    assert_eq!(fmt(&r, "cylinder.fem").info().id, "nastran_bdf");
    assert_eq!(fmt(&r, "plate.bdf").info().id, "nastran_bdf");
    for f in ["gmsh", "abaqus_inp", "nastran_bdf"] {
        let f = r.get(f).unwrap();
        assert_eq!(f.info().family, "simulation");
        for op in [Op::Query, Op::Render, Op::Convert, Op::Diff, Op::Edit] {
            let s = f.args_schema(op);
            assert_eq!(s["type"], "object", "{op:?}");
            assert!(
                s["properties"].as_object().is_some_and(|p| !p.is_empty()),
                "{op:?} schema has properties"
            );
        }
    }
}

// ------------------------------------------------------------------ Gmsh

#[test]
fn gmsh_inspect_v22_and_v41_agree() {
    let r = reg();
    let t = ctx();
    let a = inspect(&r, &t, &fx("insulated-2.2.msh"));
    let b = inspect(&r, &t, &fx("insulated-4.1.msh"));
    for s in [&a, &b] {
        assert_eq!(s["counts"]["nodes"], 67);
        assert_eq!(kind_count(s, "tri3"), 111);
        assert_eq!(kind_count(s, "line2"), 21);
        let groups: Vec<&str> = s["element_sets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["name"].as_str().unwrap())
            .collect();
        for g in ["wire", "insulation", "convection"] {
            assert!(groups.contains(&g), "{groups:?}");
        }
    }
    assert_eq!(a["bounds"], b["bounds"]);
    assert_eq!(b["meta"]["entities"]["surfaces"], 2);
}

#[test]
fn gmsh_binary_and_ascii_bracket_identical() {
    let r = reg();
    let t = ctx();
    let base = inspect(&r, &t, &fx("bracket-4.1.msh"));
    assert!(kind_count(&base, "tet4") > 500);
    for f in [
        "bracket-4.1-bin.msh",
        "bracket-2.2.msh",
        "bracket-2.2-bin.msh",
    ] {
        let s = inspect(&r, &t, &fx(f));
        assert_eq!(s["counts"]["nodes"], base["counts"]["nodes"], "{f}");
        assert_eq!(s["elements_by_kind"], base["elements_by_kind"], "{f}");
        assert_eq!(s["bounds"], base["bounds"], "{f}");
    }
    // Box 4x2x1 minus a r=0.4 hole, plus a 1x2x1 flange: 10 - 0.16π ≈ 9.497 (faceted hole is slightly smaller).
    let v = solid_volume(&base);
    assert!(
        (v - (10.0 - 0.16 * std::f64::consts::PI)).abs() < 0.05,
        "volume {v}"
    );
    assert!(
        base["quality"]["by_kind"]["tet4"]["aspect_max"]
            .as_f64()
            .unwrap()
            >= 1.0
    );
}

#[test]
fn gmsh_hex20_permutation_preserves_volume() {
    let r = reg();
    let t = ctx();
    let s = inspect(&r, &t, &fx("hex20-4.1.msh"));
    assert!(kind_count(&s, "hex20") > 0, "{}", s["elements_by_kind"]);
    assert!(
        (solid_volume(&s) - 2.0).abs() < 1e-9,
        "volume {}",
        solid_volume(&s)
    );
    // Round trip through every writer keeps the geometry of the quadratic hexes.
    let f = r.get("gmsh").unwrap();
    for to in ["inp", "bdf", "msh"] {
        let o = f
            .convert(&t.ctx, &fx("hex20-4.1.msh"), to, &json!({}))
            .unwrap();
        let back = inspect(&r, &t, &o.outputs[0].path);
        assert_eq!(kind_count(&back, "hex20"), kind_count(&s, "hex20"), "{to}");
        assert!(
            (solid_volume(&back) - 2.0).abs() < 1e-6,
            "{to}: volume {}",
            solid_volume(&back)
        );
    }
}

#[test]
fn gmsh_query_by_set_box_and_id() {
    let r = reg();
    let t = ctx();
    let f = r.get("gmsh").unwrap();
    let p = fx("insulated-4.1.msh");
    let q = f.query(&t.ctx, &p, &json!({"set": "convection"})).unwrap();
    assert_eq!(q.summary["matched"], 21);
    assert!(
        q.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["kind"] == "line2")
    );
    let q = f
        .query(&t.ctx, &p, &json!({"target": "nodes", "set": "convection"}))
        .unwrap();
    assert!(q.summary["matched"].as_u64().unwrap() >= 21);
    let q = f
        .query(
            &t.ctx,
            &p,
            &json!({"target": "nodes", "box": {"min": [1.9, -0.1, -1], "max": [2.1, 0.1, 1]}}),
        )
        .unwrap();
    assert_eq!(q.summary["matched"], 1, "only the node at (2, 0, 0)");
    assert_eq!(q.summary["rows"][0]["id"], 1);
    let q = f
        .query(&t.ctx, &p, &json!({"ids": [1, 2, 3], "kind": "tri3"}))
        .unwrap();
    assert!(q.summary["matched"].as_u64().unwrap() <= 3);
    let big = f
        .query(&t.ctx, &fx("bracket-4.1.msh"), &json!({"kind": "tet4"}))
        .unwrap();
    assert!(big.truncated);
    assert_eq!(big.summary["rows"].as_array().unwrap().len(), 500);
    assert!(big.outputs[0].path.exists());
    assert!(f.query(&t.ctx, &p, &json!({"set": "nope"})).is_err());
}

#[test]
fn gmsh_render_surface_and_wireframe() {
    let r = reg();
    let t = ctx();
    let f = r.get("gmsh").unwrap();
    let o = f
        .render(&t.ctx, &fx("bracket-4.1.msh"), &json!({}))
        .unwrap();
    assert_png(&o, Some("iso"));
    assert!(
        o.outputs
            .iter()
            .any(|x| x.path.extension().is_some_and(|e| e == "glb"))
    );
    let legend: Vec<&str> = o.summary["legend"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["key"].as_str().unwrap())
        .collect();
    assert!(
        legend.contains(&"body") && legend.contains(&"flange"),
        "{legend:?}"
    );
    let w = f
        .render(
            &t.ctx,
            &fx("insulated-4.1.msh"),
            &json!({"wireframe": true, "view": "top"}),
        )
        .unwrap();
    assert_png(&w, Some("top"));
}

#[test]
fn gmsh_convert_all_targets() {
    let r = reg();
    let t = ctx();
    let f = r.get("gmsh").unwrap();
    let src = fx("bracket-4.1.msh");
    let base = inspect(&r, &t, &src);
    for to in ["msh", "inp", "bdf"] {
        let o = f
            .convert(&t.ctx, &src, to, &json!({"version": "2.2"}))
            .unwrap();
        let s = inspect(&r, &t, &o.outputs[0].path);
        assert_eq!(s["counts"]["nodes"], base["counts"]["nodes"], "{to}");
        assert_eq!(kind_count(&s, "tet4"), kind_count(&base, "tet4"), "{to}");
        assert!(
            (solid_volume(&s) - solid_volume(&base)).abs() < 1e-6,
            "{to}"
        );
    }
    let o = f.convert(&t.ctx, &src, "vtu", &json!({})).unwrap();
    let vtu = std::fs::read_to_string(&o.outputs[0].path).unwrap();
    assert!(vtu.contains(&format!("NumberOfPoints=\"{}\"", base["counts"]["nodes"])));
    let o = f.convert(&t.ctx, &src, "csv", &json!({})).unwrap();
    assert_eq!(o.outputs.len(), 2);
    let nodes = std::fs::read_to_string(&o.outputs[0].path).unwrap();
    assert_eq!(
        nodes.lines().count() as u64,
        base["counts"]["nodes"].as_u64().unwrap() + 1
    );
    let o = f.convert(&t.ctx, &src, "json", &json!({})).unwrap();
    let j: Value = serde_json::from_slice(&std::fs::read(&o.outputs[0].path).unwrap()).unwrap();
    assert_eq!(
        j["nodes"].as_array().unwrap().len() as u64,
        base["counts"]["nodes"].as_u64().unwrap()
    );
    let o = f.convert(&t.ctx, &src, "glb", &json!({})).unwrap();
    assert_eq!(&std::fs::read(&o.outputs[0].path).unwrap()[..4], b"glTF");
    assert!(f.convert(&t.ctx, &src, "step", &json!({})).is_err());
}

#[test]
fn gmsh_edit_rename_renumber_assign_and_diff() {
    let r = reg();
    let t = ctx();
    let f = r.get("gmsh").unwrap();
    let src = fx("bracket-4.1.msh");
    let orig = std::fs::read(&src).unwrap();
    let out = t.ctx.out_dir.join("bracket-edited.msh");
    let o = f
        .edit(&t.ctx, &src, &json!({"rename_sets": {"body": "main"}, "assign": [{"set": "flange", "to": "body"}], "renumber": {"node_offset": 1000, "element_offset": 50000}, "out": out}))
        .unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), orig, "input untouched");
    assert_eq!(o.summary["reparse_check"]["ok"], true);
    let s = inspect(&r, &t, &out);
    let sets: Vec<&str> = s["element_sets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["name"].as_str().unwrap())
        .collect();
    assert!(
        sets.contains(&"main") && !sets.contains(&"body"),
        "{sets:?}"
    );
    let q = f
        .query(
            &t.ctx,
            &out,
            &json!({"target": "nodes", "id_range": [1, 1000]}),
        )
        .unwrap();
    assert_eq!(q.summary["matched"], 0);
    // Flange volume now belongs to the renamed body group (assign is resolved before the rename).
    let q = f.query(&t.ctx, &out, &json!({"group": "main"})).unwrap();
    let base = inspect(&r, &t, &src);
    assert_eq!(
        q.summary["matched"].as_u64().unwrap(),
        kind_count(&base, "tet4")
    );

    // Binary input is rewritten as ASCII and still checks.
    let out2 = t.ctx.out_dir.join("bin-edited.msh");
    f.edit(
        &t.ctx,
        &fx("bracket-4.1-bin.msh"),
        &json!({"renumber": {"node_offset": 7}, "out": out2}),
    )
    .unwrap();
    assert_eq!(
        inspect(&r, &t, &out2)["counts"]["nodes"],
        base["counts"]["nodes"]
    );
    assert!(
        f.edit(
            &t.ctx,
            &src,
            &json!({"rename_sets": {"nope": "x"}, "out": t.ctx.out_dir.join("x.msh")})
        )
        .is_err()
    );

    // Diff: move one node and drop one element.
    let text = String::from_utf8(orig).unwrap();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let start = lines.iter().position(|l| l == "$Nodes").unwrap();
    let block_hdr = start + 2;
    let n: usize = lines[block_hdr]
        .split_whitespace()
        .nth(3)
        .unwrap()
        .parse()
        .unwrap();
    let first_coord = block_hdr + 1 + n;
    let first_id = lines[block_hdr + 1].clone();
    lines[first_coord] = "0.5 -0.5 0.25".into();
    let moved = t.ctx.out_dir.join("bracket-moved.msh");
    std::fs::write(&moved, lines.join("\n") + "\n").unwrap();
    let d = f.diff(&t.ctx, &src, &moved, &json!({})).unwrap();
    assert_eq!(d.summary["nodes"]["moved"], 1);
    assert_eq!(
        d.summary["nodes"]["moved_list"][0]["id"].to_string(),
        first_id
    );
    assert_eq!(d.summary["elements"]["added"], 0);
    assert_png(&d, Some("before"));
    assert_png(&d, Some("after"));
    let same = f
        .diff(&t.ctx, &src, &fx("bracket-4.1-bin.msh"), &json!({}))
        .unwrap();
    assert_eq!(same.summary["identical"], true);
    // Cross-format diff: renumbered edit shows every id added and removed.
    let d = f
        .diff(&t.ctx, &src, &out, &json!({"images": false}))
        .unwrap();
    assert_eq!(d.summary["nodes"]["removed"], base["counts"]["nodes"]);
}

// ------------------------------------------------------------------ Abaqus

#[test]
fn abaqus_inspect_parts_sets_materials_steps() {
    let r = reg();
    let t = ctx();
    let s = inspect(&r, &t, &fx("UUea.inp"));
    assert_eq!(s["counts"]["parts"], 1);
    assert_eq!(s["counts"]["instances"], 1);
    assert_eq!(s["counts"]["steps"], 2);
    assert!(
        s["materials"]["Material-1"].get("permeability").is_some(),
        "{}",
        s["materials"]
    );
    assert_eq!(s["sections_or_properties"][0]["material"], "Material-1");
    assert!(s["counts"]["elements"].as_u64().unwrap() > 0);
    assert!(
        s["node_sets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["name"] == "_PickedSet7" && n["count"].as_u64().unwrap() > 0)
    );
    assert!(s.get("dangling_node_references").is_none());
    assert_eq!(s["steps"][0]["name"], "Step-1");

    let s = inspect(&r, &t, &fx("element_elset.inp"));
    assert_eq!(s["counts"]["nodes"], 4);
    assert_eq!(kind_count(&s, "tri3"), 2);
    let all = s["element_sets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "all")
        .unwrap();
    assert_eq!(all["count"], 2);

    let s = inspect(&r, &t, &fx("wInclude_main.inp"));
    assert_eq!(s["includes"][0], "wInclude_bulk.inp");
    assert!(s["counts"]["nodes"].as_u64().unwrap() > 0);

    let s = inspect(&r, &t, &fx("nle1xf3c.inp"));
    assert!(kind_count(&s, "tri3") > 0);
    assert_eq!(s["elements_by_type"]["CPS3"], s["counts"]["elements"]);
    assert!(s["meta"]["heading"].as_str().unwrap().contains("NAFEMS"));
}

#[test]
fn abaqus_query_render_convert() {
    let r = reg();
    let t = ctx();
    let f = r.get("abaqus_inp").unwrap();
    let p = fx("UUea.inp");
    let q = f
        .query(
            &t.ctx,
            &p,
            &json!({"target": "nodes", "set": "_PickedSet7", "part": "Part-1"}),
        )
        .unwrap();
    assert!(q.summary["matched"].as_u64().unwrap() > 0);
    let q = f.query(&t.ctx, &p, &json!({"set": "_PickedSet2"})).unwrap();
    assert!(
        q.summary["rows"][0]["property"] == "Material-1",
        "{}",
        q.summary
    );
    let o = f
        .render(&t.ctx, &p, &json!({"view": "top", "color_by": "property"}))
        .unwrap();
    assert_png(&o, Some("top"));
    let o = f.convert(&t.ctx, &p, "msh", &json!({})).unwrap();
    let base = inspect(&r, &t, &p);
    let s = inspect(&r, &t, &o.outputs[0].path);
    assert_eq!(s["counts"]["elements"], base["counts"]["elements"]);
    let o = f.convert(&t.ctx, &p, "inp", &json!({})).unwrap();
    let s = inspect(&r, &t, &o.outputs[0].path);
    assert_eq!(s["counts"]["elements"], base["counts"]["elements"]);
    assert!(s["materials"].get("Material-1").is_some());
}

#[test]
fn abaqus_edit_and_diff() {
    let r = reg();
    let t = ctx();
    let f = r.get("abaqus_inp").unwrap();
    let p = fx("UUea.inp");
    let out = t.ctx.out_dir.join("UUea-edited.inp");
    let o = f
        .edit(&t.ctx, &p, &json!({"rename_sets": {"_PickedSet2": "SOIL"}, "assign": [{"elset": "SOIL", "material": "Clay"}], "renumber": {"node_offset": 100, "element_offset": 200}, "out": out}))
        .unwrap();
    assert_eq!(o.summary["reparse_check"]["ok"], true, "{}", o.summary);
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(
        text.contains("elset=SOIL, material=Clay")
            || text.contains("elset=SOIL,material=Clay")
            || text
                .to_ascii_lowercase()
                .contains("elset=soil, material=clay"),
        "section line rewritten"
    );
    let s = inspect(&r, &t, &out);
    assert_eq!(s["sections_or_properties"][0]["material"], "Clay");
    let base = inspect(&r, &t, &p);
    assert_eq!(
        s["node_sets"].as_array().unwrap().len(),
        base["node_sets"].as_array().unwrap().len()
    );
    let d = f.diff(&t.ctx, &p, &out, &json!({})).unwrap();
    assert_eq!(d.summary["elements"]["removed"], base["counts"]["elements"]);
    assert!(
        d.summary["element_sets"]["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"].as_str().unwrap().ends_with("SOIL"))
    );
    assert_png(&d, Some("after"));
    // Includes are inlined into the edited copy.
    let out2 = t.ctx.out_dir.join("winc.inp");
    let o = f
        .edit(
            &t.ctx,
            &fx("wInclude_main.inp"),
            &json!({"renumber": {"node_offset": 10}, "out": out2}),
        )
        .unwrap();
    assert_eq!(o.summary["includes_inlined"][0], "wInclude_bulk.inp");
    assert!(
        !std::fs::read_to_string(&out2)
            .unwrap()
            .lines()
            .any(|l| l.to_ascii_uppercase().starts_with("*INCLUDE"))
    );
    assert!(f.edit(&t.ctx, &p, &json!({"assign": [{"elset": "missing", "material": "x"}], "out": t.ctx.out_dir.join("y.inp")})).is_err());
}

// ------------------------------------------------------------------ Nastran

#[test]
fn nastran_inspect_cards_include_coords() {
    let r = reg();
    let t = ctx();
    let s = inspect(&r, &t, &fx("static_solid_shell_bar.bdf"));
    assert_eq!(s["includes"][0], "geom.inc");
    assert_eq!(kind_count(&s, "tri3"), 8);
    assert_eq!(kind_count(&s, "quad4"), 4);
    assert_eq!(s["elements_by_type"]["CTETRA"], 2);
    assert_eq!(s["elements_by_type"]["CPENTA"], 2);
    assert_eq!(s["meta"]["case_control"]["sol"], "101");
    assert!(s["materials"]["MAT1 1"]["E"].as_f64().unwrap() > 2.8e7);
    assert!(s.get("dangling_node_references").is_none(), "{s}");

    let s = inspect(&r, &t, &fx("rigid_rbe2.bdf"));
    assert_eq!(s["elements_by_type"]["CHEXA"], 128);
    assert_eq!(s["elements_by_type"]["RBE2"], 2);
    assert_eq!(s["counts"]["nodes"], 252);
    assert_eq!(s["units"]["length"], "m");

    let s = inspect(&r, &t, &fx("solid_bending.bdf"));
    assert_eq!(s["elements_by_type"]["CTETRA"], 186);
    assert!(solid_volume(&s) > 0.0);

    let s = inspect(&r, &t, &fx("cylinder.fem"));
    assert_eq!(s["counts"]["nodes"], 33);
    assert_eq!(s["elements_by_type"]["CPYRA"], 18);
    assert_eq!(s["counts"]["elements"], 17 + 18 + 18 + 63 + 4);
    assert!(s.get("dangling_node_references").is_none());
    // "2.06-15" style exponents parse.
    let b = &s["bounds"];
    assert!(
        b["max"][0].as_f64().unwrap() <= 1.0001 && b["min"][0].as_f64().unwrap() >= -1.0001,
        "{b}"
    );
}

#[test]
fn nastran_query_render_convert() {
    let r = reg();
    let t = ctx();
    let f = r.get("nastran_bdf").unwrap();
    let p = fx("rigid_rbe2.bdf");
    let q = f.query(&t.ctx, &p, &json!({"kind": "rigid"})).unwrap();
    assert_eq!(q.summary["matched"], 2);
    let q = f.query(&t.ctx, &p, &json!({"set": "PID 1"})).unwrap();
    assert!(q.summary["matched"].as_u64().unwrap() > 0);
    let o = f.render(&t.ctx, &p, &json!({"color_by": "type"})).unwrap();
    assert_png(&o, Some("iso"));
    let o = f
        .render(
            &t.ctx,
            &fx("static_solid_shell_bar.bdf"),
            &json!({"view": "front", "wireframe": true}),
        )
        .unwrap();
    assert_png(&o, Some("front"));
    let base = inspect(&r, &t, &fx("solid_bending.bdf"));
    for to in ["msh", "inp", "bdf"] {
        let o = f
            .convert(&t.ctx, &fx("solid_bending.bdf"), to, &json!({}))
            .unwrap();
        let s = inspect(&r, &t, &o.outputs[0].path);
        assert_eq!(s["counts"]["elements"], base["counts"]["elements"], "{to}");
        assert!(
            (solid_volume(&s) - solid_volume(&base)).abs() < 1e-6 * solid_volume(&base),
            "{to}"
        );
    }
}

#[test]
fn nastran_edit_and_diff() {
    let r = reg();
    let t = ctx();
    let f = r.get("nastran_bdf").unwrap();
    let p = fx("rigid_rbe2.bdf");
    let base = inspect(&r, &t, &p);
    let out = t.ctx.out_dir.join("rbe2-edited.bdf");
    let o = f
        .edit(&t.ctx, &p, &json!({"renumber": {"node_offset": 10000, "element_offset": 20000}, "assign": [{"property": 1, "material": 5}], "out": out}))
        .unwrap();
    assert_eq!(o.summary["reparse_check"]["ok"], true, "{}", o.summary);
    let s = inspect(&r, &t, &out);
    assert_eq!(s["elements_by_type"], base["elements_by_type"]);
    assert!(s.get("dangling_node_references").is_none());
    assert!(
        s["sections_or_properties"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["pid"] == 1 && p["mid"] == 5)
    );
    let q = f.query(&t.ctx, &out, &json!({"kind": "rigid"})).unwrap();
    assert!(
        q.summary["rows"][0]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n.as_u64().unwrap() > 10000)
    );

    // Property renumber and element reassignment on the shell/solid/bar deck (with INCLUDE).
    let out2 = t.ctx.out_dir.join("ssb.bdf");
    let o = f
        .edit(
            &t.ctx,
            &fx("static_solid_shell_bar.bdf"),
            &json!({"rename_sets": {"SPC 2": 9}, "out": out2}),
        )
        .unwrap();
    assert_eq!(o.summary["includes_inlined"][0], "geom.inc");
    let txt = std::fs::read_to_string(&out2).unwrap();
    assert!(
        txt.contains("SPC = 9") || txt.contains("SPC= 9"),
        "case control updated"
    );

    // Diff the plate against a copy with one GRID moved and one CQUAD4 removed.
    let plate = std::fs::read_to_string(fx("plate.bdf")).unwrap();
    let mut lines: Vec<String> = plate.lines().map(String::from).collect();
    let quad = lines.iter().position(|l| l.starts_with("CQUAD4")).unwrap();
    let quad_id: u64 = lines[quad][8..16].trim().parse().unwrap();
    lines.remove(quad);
    let moved = t.ctx.out_dir.join("plate-mod.bdf");
    std::fs::write(&moved, lines.join("\n") + "\n").unwrap();
    let d = f
        .diff(&t.ctx, &fx("plate.bdf"), &moved, &json!({}))
        .unwrap();
    assert_eq!(d.summary["elements"]["removed"], 1);
    assert_eq!(d.summary["elements"]["removed_ids"][0], quad_id);
    assert_png(&d, Some("before"));
    assert!(f.edit(&t.ctx, &p, &json!({"assign": [{"property": 999, "to_property": 1}], "out": t.ctx.out_dir.join("z.bdf")})).is_err());
}

#[test]
fn nastran_tabs_free_field_and_variable_cards() {
    let r = reg();
    let t = ctx();
    let s = inspect(&r, &t, &fx("elements/static_elements.bdf"));
    for (card, n) in [
        ("CHEXA", 1),
        ("CQUAD8", 1),
        ("CTRIA6", 1),
        ("CONROD", 1),
        ("CBEAM", 1),
        ("CBAR", 1),
        ("CTETRA", 2),
        ("CPENTA", 2),
    ] {
        assert_eq!(
            s["elements_by_type"][card], n,
            "{card}: {}",
            s["elements_by_type"]
        );
    }
    assert!(s.get("dangling_node_references").is_none(), "{s}");
    // Free-field PCOMP with ",..." continuations: the first ply's material lands in field 9.
    let pcomp = s["sections_or_properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["card"] == "PCOMP" && p["pid"] == 6)
        .unwrap();
    assert_eq!(pcomp["mid"], 1);
    assert_eq!(pcomp["plies"], 4);
    // CQUAD8/CTRIA6 with blank mid-side grids fall back to their corner kinds.
    assert_eq!(kind_count(&s, "quad8"), 0);

    // RBE3 and RBE2 (with an ALPHA real) in free field.
    let deck = t.ctx.out_dir.join("rbe3.bdf");
    std::fs::write(
        &deck,
        "BEGIN BULK\nGRID,1,,0.,0.,0.\nGRID,2,,1.,0.,0.\nGRID,3,,1.,1.,0.\nGRID,4,,0.,1.,0.\nGRID,5,,.5,.5,1.\nRBE3,10,,5,123456,1.0,123,1,2,+\n+,3,4\nRBE2,11,5,123,1,2,1.-5\nENDDATA\n",
    )
    .unwrap();
    let f = r.get("nastran_bdf").unwrap();
    let q = f.query(&t.ctx, &deck, &json!({"kind": "rigid"})).unwrap();
    assert_eq!(q.summary["rows"][0]["nodes"], json!([5, 1, 2, 3, 4]));
    assert_eq!(q.summary["rows"][1]["nodes"], json!([5, 1, 2]));
}

#[test]
fn nastran_large_field_isat_optional() {
    let p = Path::new("/tmp/pynastran-src/models/iSat/ISat_Launch_Sm_Rgd.dat");
    if !p.exists() {
        eprintln!("skipping: {} not present", p.display());
        return;
    }
    let r = reg();
    let t = ctx();
    let s = inspect(&r, &t, p);
    assert_eq!(s["elements_by_type"]["CQUAD4"], 4580);
    assert!(s["meta"]["wide_fields"].as_bool().unwrap());
    let o = r
        .get("nastran_bdf")
        .unwrap()
        .render(&t.ctx, p, &json!({"color_by": "property"}))
        .unwrap();
    assert_png(&o, None);
}
