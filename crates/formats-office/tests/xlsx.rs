//! Lane xlsx: create (acceptance workbook), registry ops on xlsx/xls/xlsb, edit ops, malformed input.

use std::collections::HashSet;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use calamine::{Data, Reader, Xlsx, open_workbook};
use formats::{Ctx, Format, Op, Registry};
use formats_office::{OfficeKind, create, spec_schema};
use serde_json::{Value, json};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/xlsx")
        .join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_office::xlsx::register(&mut r);
    r
}

fn ctx(dir: &Path) -> Ctx {
    Ctx::new(dir.join("out"), Duration::from_secs(120)).unwrap()
}

fn acceptance_spec() -> Value {
    let regions = [
        "North", "South", "East", "West", "Central", "Coast", "Hills", "Islands",
    ];
    let mut rows = vec![json!(["Region", "Q1", "Q2", "Total", "Share"])];
    for (i, r) in regions.iter().enumerate() {
        let n = i + 2;
        rows.push(json!([r, 10 + i as i64, 12.5 + i as f64, format!("=SUM(B{n}:C{n})"), {"v": format!("=D{n}/SUM($D$2:$D$9)"), "format": "0.0%"}]));
    }
    json!({
        "properties": {"title": "Q4 acceptance", "author": "theuth", "company": "BaseDatum"},
        "sheets": [
            {"name": "Sales", "rows": rows,
             "cells": [{"ref": "G1", "value": "Average total", "style": {"bold": true}},
                       {"ref": "H1", "value": "=AVERAGE(D2:D9)", "format": "0.00", "style": {"bold": true, "bg_color": "#FFF2CC", "border": "thin"}},
                       {"ref": "G2", "value": "Report date"},
                       {"ref": "H2", "value": {"v": "2026-12-17", "type": "date"}}],
             "columns": [{"col": "A", "width": 18}, {"col": "B:D", "width": 12, "format": "#,##0.00"}, {"col": "G", "width": 16}],
             "header_style": {"bold": true, "bg_color": "#DDEBF7", "border": "thin", "align": "center"},
             "freeze": {"row": 1, "col": 0},
             "merge": [{"range": "A11:E11", "value": "Figures are illustrative", "style": {"italic": true, "align": "center"}}],
             "tables": [{"range": "A1:E9", "name": "SalesTable", "style": "TableStyleMedium9"}],
             "charts": [{"type": "column", "title": "By quarter", "categories": "A2:A9",
                         "series": [{"name": "Q1", "values": "B2:B9"}, {"name": "Q2", "values": "C2:C9"}],
                         "anchor": "G4", "size": [480, 288], "x_title": "Region", "y_title": "Units"}]},
            {"name": "Notes", "rows": [["Key", "Value"], ["Source", "acceptance test"], ["Rows", 8]],
             "charts": [{"type": "pie", "title": "Q1 share", "categories": "Sales!A2:A9", "series": [{"values": "Sales!B2:B9"}]}]}
        ]
    })
}

/// Every part named in [Content_Types].xml and every internal relationship target exists; all XML parses.
fn structure_check(bytes: &[u8]) {
    let mut z = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let names: HashSet<String> = z.file_names().map(|s| s.unwrap().into_owned()).collect();
    let mut read = |n: &str| {
        let mut s = String::new();
        z.by_name(n).unwrap().read_to_string(&mut s).unwrap();
        s
    };
    let ct = read("[Content_Types].xml");
    let mut all_xml = Vec::new();
    for n in &names {
        if n.ends_with(".xml") || n.ends_with(".rels") {
            all_xml.push((n.clone(), read(n)));
        }
    }
    for (n, x) in &all_xml {
        let mut r = quick_xml::Reader::from_str(x);
        loop {
            match r.read_event() {
                Ok(quick_xml::events::Event::Eof) => break,
                Ok(_) => {}
                Err(e) => panic!("{n} does not parse: {e}"),
            }
        }
    }
    for part in ct.split("PartName=\"").skip(1) {
        let p = part.split('"').next().unwrap().trim_start_matches('/');
        assert!(names.contains(p), "content type names missing part {p}");
    }
    for (n, x) in all_xml.iter().filter(|(n, _)| n.ends_with(".rels")) {
        let base = n
            .replace("_rels/", "")
            .trim_end_matches(".rels")
            .to_string();
        let dir = Path::new(&base)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        for rel in x.split("<Relationship ").skip(1) {
            if rel.contains("TargetMode=\"External\"") {
                continue;
            }
            let t = rel
                .split("Target=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap();
            let full = if let Some(abs) = t.strip_prefix('/') {
                abs.to_string()
            } else {
                normalize(&format!("{dir}/{t}"))
            };
            assert!(
                names.contains(&full),
                "{n}: relationship target {t} ({full}) missing"
            );
        }
    }
}

fn normalize(p: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

fn evidence_dir() -> Option<PathBuf> {
    std::env::var_os("OFFICE_EVIDENCE_DIR").map(PathBuf::from)
}

#[tokio::test]
async fn acceptance_workbook_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("acceptance.xlsx");
    let rep = create(OfficeKind::Xlsx, &acceptance_spec(), &out).unwrap();
    assert_eq!(rep.summary["charts"], 2);
    assert_eq!(rep.summary["tables"], 1);
    assert!(rep.warnings.is_empty(), "{:?}", rep.warnings);
    if let Some(ev) = evidence_dir() {
        std::fs::create_dir_all(&ev).unwrap();
        std::fs::copy(&out, ev.join("acceptance.xlsx")).unwrap();
    }
    let bytes = std::fs::read(&out).unwrap();
    structure_check(&bytes);

    // (a) calamine
    let mut wb: Xlsx<_> = open_workbook(&out).unwrap();
    assert_eq!(
        wb.sheet_names(),
        vec!["Sales".to_string(), "Notes".to_string()]
    );
    let r = wb.worksheet_range("Sales").unwrap();
    assert_eq!(r.get_value((0, 0)), Some(&Data::String("Region".into())));
    assert_eq!(r.get_value((1, 3)), Some(&Data::Float(22.5)));
    assert_eq!(
        r.get_value((10, 0)),
        Some(&Data::String("Figures are illustrative".into()))
    );
    let total: f64 = (0..8).map(|i| 22.5 + 2.0 * f64::from(i)).sum();
    match r.get_value((0, 7)) {
        Some(Data::Float(v)) => assert!((v - total / 8.0).abs() < 1e-9, "average {v}"),
        o => panic!("H1 {o:?}"),
    }
    assert!(matches!(r.get_value((1, 7)), Some(Data::DateTime(_))));
    let f = wb.worksheet_formula("Sales").unwrap();
    assert_eq!(f.get_value((1, 3)).map(String::as_str), Some("SUM(B2:C2)"));

    // (b) theuth's reader
    let md = tools::doc::to_markdown(bytes.clone(), tools::doc::Format::Excel)
        .await
        .unwrap();
    for want in [
        "Region",
        "North",
        "Islands",
        "22.5",
        "Figures are illustrative",
        "acceptance test",
    ] {
        assert!(md.contains(want), "markdown lacks {want:?}:\n{md}");
    }

    // registry: inspect / query / render / convert
    let reg = reg();
    let f = reg.detect(&out).unwrap();
    assert_eq!(f.info().id, "xlsx");
    let c = ctx(dir.path());
    let i = f.inspect(&c, &out, &json!({})).unwrap().summary;
    assert_eq!(i["sheet_count"], 2);
    assert_eq!(i["charts"], 2);
    assert_eq!(i["has_macros"], false);
    assert_eq!(i["tables"][0]["name"], "SalesTable");
    assert_eq!(i["properties"]["title"], "Q4 acceptance");
    assert_eq!(i["sheets"][0]["dimensions"], "A1:H11");
    assert_eq!(i["sheets"][0]["formulas"], 17);
    let q = f
        .query(
            &c,
            &out,
            &json!({"sheet": "Sales", "range": "A1:D9", "limit": 3}),
        )
        .unwrap();
    assert!(q.truncated);
    assert_eq!(q.summary["rows"][0]["Region"], "North");
    assert_eq!(q.summary["rows"][0]["Total"], 22.5);
    assert_eq!(q.summary["total_rows"], 8);
    let rr = f.render(&c, &out, &json!({"range": "A1:E9"})).unwrap();
    assert!(std::fs::metadata(&rr.outputs[0].path).unwrap().len() > 2000);
    if let Some(ev) = evidence_dir() {
        std::fs::copy(&rr.outputs[0].path, ev.join("acceptance-render.png")).unwrap();
    }
    for to in ["csv", "json", "xlsx", "png"] {
        let o = f.convert(&c, &out, to, &json!({})).unwrap();
        assert!(!o.outputs.is_empty(), "{to}");
        for out in &o.outputs {
            assert!(std::fs::metadata(&out.path).unwrap().len() > 0);
        }
    }
    let csv = f
        .convert(&c, &out, "csv", &json!({"sheet": "Sales"}))
        .unwrap();
    let text = std::fs::read_to_string(&csv.outputs[0].path).unwrap();
    assert!(
        text.starts_with("Region,Q1,Q2,Total,Share,,Average total,29.5\nNorth,10,12.5,22.5,0.0953"),
        "{text}"
    );
}

#[test]
fn xltx_template_and_schema() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("t.xltx");
    create(
        OfficeKind::Xlsx,
        &json!({"sheets": [{"rows": [["a", 1]]}]}),
        &out,
    )
    .unwrap();
    let bytes = std::fs::read(&out).unwrap();
    structure_check(&bytes);
    let ct = formats_office::xlsx::pkg::part(Cursor::new(&bytes), "[Content_Types].xml").unwrap();
    let ct = String::from_utf8(ct).unwrap();
    assert!(ct.contains("spreadsheetml.template.main+xml"), "{ct}");
    let mut wb: Xlsx<_> = open_workbook(&out).unwrap();
    assert_eq!(
        wb.worksheet_range("Sheet1").unwrap().get_value((0, 1)),
        Some(&Data::Float(1.0))
    );
    assert_eq!(reg().detect(&out).unwrap().info().id, "xlsx");

    let s = spec_schema(OfficeKind::Xlsx);
    assert_eq!(s["required"], json!(["sheets"]));
    assert!(s["properties"]["sheets"]["items"]["properties"]["charts"]["items"]["properties"]["type"]["enum"].as_array().unwrap().len() == 7);
}

#[test]
fn bad_specs_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("x.xlsx");
    for spec in [
        json!({}),
        json!([1, 2]),
        json!({"sheets": []}),
        json!({"sheets": [{"rows": "nope"}]}),
        json!({"sheets": [{"cells": [{"ref": "A0", "value": 1}]}]}),
        json!({"sheets": [{"rows": [["a"]], "charts": [{"type": "radar", "series": [{"values": "A1:A2"}]}]}]}),
        json!({"sheets": [{"rows": [["a"]], "charts": [{"type": "line"}]}]}),
        json!({"sheets": [{"name": "bad[name]"}]}),
        json!({"sheets": [{"name": "A"}, {"name": "A"}]}),
        json!({"sheets": [{"rows": [["a"]], "tables": [{"range": "A1:B1:C"}]}]}),
    ] {
        assert!(create(OfficeKind::Xlsx, &spec, &out).is_err(), "{spec}");
    }
    assert!(
        create(
            OfficeKind::Xlsx,
            &json!({"sheets": [{}]}),
            &dir.path().join("x.xlsm")
        )
        .is_err()
    );
    let r = create(
        OfficeKind::Xlsx,
        &json!({"sheets": [{"rows": [[1]], "colour": 1}], "extra": 2}),
        &out,
    )
    .unwrap();
    assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
}

#[test]
fn legacy_and_binary_fixtures() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let reg = reg();
    for (file, id) in [
        ("date.xls", "xls"),
        ("issues.xls", "xls"),
        ("date.xlsb", "xlsb"),
        ("issues.xlsb", "xlsb"),
        ("vba.xlsm", "xlsx"),
    ] {
        let p = fx(file);
        let f = reg.detect(&p).unwrap();
        assert_eq!(f.info().id, id, "{file}");
        let i = f.inspect(&c, &p, &json!({})).unwrap().summary;
        assert!(i["sheet_count"].as_u64().unwrap() >= 1, "{file}: {i}");
        let q = f
            .query(&c, &p, &json!({"header": false, "limit": 5}))
            .unwrap()
            .summary;
        assert!(q["rows"].as_array().is_some(), "{file}");
        let png = f.render(&c, &p, &json!({})).unwrap();
        assert!(
            std::fs::metadata(&png.outputs[0].path).unwrap().len() > 200,
            "{file}"
        );
        for to in ["csv", "json", "xlsx", "png"] {
            let o = f.convert(&c, &p, to, &json!({})).unwrap();
            assert!(!o.outputs.is_empty(), "{file} → {to}");
        }
        let d = f.diff(&c, &p, &p, &json!({})).unwrap().summary;
        assert_eq!(d["changed_cells"], 0, "{file}");
        if id != "xlsx" {
            assert!(f.info().ops.iter().all(|o| *o != Op::Edit));
            assert!(
                f.edit(
                    &c,
                    &p,
                    &json!({"ops": [{"op": "set", "sheet": "x", "ref": "A1", "value": 1}]})
                )
                .is_err()
            );
        }
    }
    // date.xls and date.xlsb hold the same dates: their values-only xlsx round-trips equal through calamine.
    let a = reg
        .get("xls")
        .unwrap()
        .query(&c, &fx("date.xls"), &json!({"header": false}))
        .unwrap()
        .summary;
    let b = reg
        .get("xlsb")
        .unwrap()
        .query(&c, &fx("date.xlsb"), &json!({"header": false}))
        .unwrap()
        .summary;
    let text = |v: &Value| {
        v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                r.as_array()
                    .unwrap()
                    .iter()
                    .map(|c| match c {
                        Value::Number(n) => n.as_f64().unwrap().to_string(),
                        o => o.to_string(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(text(&a), text(&b));
    assert_eq!(a["rows"][0][0], "2021-01-01", "dates come back as ISO text");
    // xlsm → xlsx warns about macros.
    let x = reg
        .get("xlsx")
        .unwrap()
        .convert(&c, &fx("vba.xlsm"), "xlsx", &json!({}))
        .unwrap();
    assert!(x.summary["warnings"].to_string().contains("macros"));
    let i = reg
        .get("xlsx")
        .unwrap()
        .inspect(&c, &fx("vba.xlsm"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(i["has_macros"], true);
}

/// A base workbook with a styled cell, a defined name and two sheets, written by rust_xlsxwriter.
fn base_workbook(path: &Path) {
    use rust_xlsxwriter::{Color, Format as XF, Workbook};
    let mut wb = Workbook::new();
    let bold = XF::new()
        .set_bold()
        .set_background_color(Color::RGB(0xFFC000));
    let ws = wb.add_worksheet();
    ws.set_name("Data").unwrap();
    ws.write_string_with_format(0, 0, "Item", &bold).unwrap();
    ws.write_string_with_format(0, 1, "Qty", &bold).unwrap();
    for i in 0..5u32 {
        ws.write_string(i + 1, 0, format!("item{i}")).unwrap();
        ws.write_number(i + 1, 1, f64::from(i + 1)).unwrap();
    }
    ws.write_formula(6, 1, "=SUM(B2:B6)").unwrap();
    let ws2 = wb.add_worksheet();
    ws2.set_name("Other").unwrap();
    ws2.write_string(0, 0, "keep me").unwrap();
    wb.define_name("Quantities", "=Data!$B$2:$B$6").unwrap();
    wb.save(path).unwrap();
}

fn umya(path: &Path) -> umya_spreadsheet::Workbook {
    umya_spreadsheet::reader::xlsx::read(path).unwrap()
}

#[test]
fn edit_ops_keep_styles_names_and_sheets() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let src = dir.path().join("base.xlsx");
    base_workbook(&src);
    let before = std::fs::read(&src).unwrap();
    let f = reg();
    let f = f.get("xlsx").unwrap();
    let ops = json!([
        {"op": "set", "sheet": "Data", "ref": "C1", "value": "Note"},
        {"op": "set", "sheet": "Data", "ref": "C2", "value": "=B2*2"},
        {"op": "set_range", "sheet": "Data", "start": "D1", "rows": [["Flag"], [true], [null]]},
        {"op": "append_rows", "sheet": "Data", "rows": [["appended", 99]]},
        {"op": "insert_rows", "sheet": "Data", "at": 2, "count": 1},
        {"op": "set", "sheet": "Data", "ref": "A2", "value": "inserted"},
        {"op": "delete_rows", "sheet": "Data", "at": 4, "count": 1},
        {"op": "add_sheet", "name": "Added", "rows": [["x", 1], ["y", 2]]},
        {"op": "format", "sheet": "Data", "range": "B2:B5", "num_format": "0.00", "style": {"italic": true}},
        {"op": "column_width", "sheet": "Data", "col": "A:B", "width": 22},
        {"op": "rename_sheet", "from": "Data", "to": "Stock 2026"}
    ]);
    let r = f.edit(&c, &src, &json!({"ops": ops})).unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), before, "input untouched");
    let out = dir.path().join("base.edited.xlsx");
    assert_eq!(r.outputs[0].path, out);
    assert_eq!(r.summary["ops"].as_array().unwrap().len(), 11);
    structure_check(&std::fs::read(&out).unwrap());

    let book = umya(&out);
    let names: Vec<&str> = book
        .sheet_collection_no_check()
        .iter()
        .map(|w| w.name())
        .collect();
    assert_eq!(names, ["Stock 2026", "Other", "Added"]);
    let ws = book.sheet_by_name("Stock 2026").unwrap();
    // Untouched styled header keeps bold + fill.
    let a1 = ws.style((1, 1));
    assert!(a1.font().unwrap().bold());
    assert!(
        a1.background_color()
            .map(|c| c.argb_str().to_string())
            .unwrap_or_default()
            .ends_with("FFC000")
    );
    // Formatted cells: italic + number format; their values kept.
    let b3 = ws.style((2, 3));
    assert!(b3.font().unwrap().italic());
    assert_eq!(
        b3.number_format()
            .map(|n| n.format_code().to_string())
            .as_deref(),
        Some("0.00")
    );
    assert_eq!(ws.column_dimension("A").unwrap().width(), 22.0);
    // Defined name followed the rename and the row insert.
    // umya files a global name that points at one sheet under that sheet; look in both places.
    let dn = book
        .defined_names()
        .iter()
        .chain(
            book.sheet_collection_no_check()
                .iter()
                .flat_map(|w| w.defined_names().iter()),
        )
        .find(|d| d.name() == "Quantities")
        .expect("defined name kept");
    assert!(dn.address().contains("'Stock 2026'!"), "{}", dn.address());
    assert_eq!(book.sheet_by_name("Other").unwrap().value("A1"), "keep me");

    let mut wb: Xlsx<_> = open_workbook(&out).unwrap();
    let r = wb.worksheet_range("Stock 2026").unwrap();
    let col_a: Vec<String> = (0..8)
        .map(|i| {
            r.get_value((i, 0))
                .map(ToString::to_string)
                .unwrap_or_default()
        })
        .collect();
    // Row 2 inserted ("inserted"), old row 3 (item1) deleted, appended row at the end.
    assert_eq!(
        col_a,
        [
            "Item", "inserted", "item0", "item2", "item3", "item4", "", "appended"
        ]
    );
    assert_eq!(r.get_value((0, 2)), Some(&Data::String("Note".into())));
    assert_eq!(r.get_value((0, 3)), Some(&Data::String("Flag".into())));
    let fm = wb.worksheet_formula("Stock 2026").unwrap();
    assert!(
        fm.used_cells().any(|(_, _, s)| s.contains("SUM(B")),
        "SUM formula survives"
    );
    let added = wb.worksheet_range("Added").unwrap();
    assert_eq!(added.get_value((1, 1)), Some(&Data::Float(2.0)));

    // Registry diff sees the edits.
    let d = f.diff(&c, &src, &out, &json!({})).unwrap().summary;
    assert!(d["changed_cells"].as_u64().unwrap() > 5);
    assert_eq!(d["sheets_added"], json!(["Added", "Stock 2026"]));
    assert_eq!(d["sheets_removed"], json!(["Data"]));
    let d = f
        .diff(&c, &src, &out, &json!({"sheet": "Other"}))
        .unwrap()
        .summary;
    assert_eq!(d["changed_cells"], 0);
}

#[test]
fn edit_is_all_or_nothing_and_targets() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let src = dir.path().join("base.xlsx");
    base_workbook(&src);
    let f = reg();
    let f = f.get("xlsx").unwrap();
    let bad = json!({"ops": [{"op": "set", "sheet": "Data", "ref": "A1", "value": "x"}, {"op": "set", "sheet": "Nope", "ref": "A1", "value": 1}]});
    assert!(f.edit(&c, &src, &bad).is_err());
    assert!(!dir.path().join("base.edited.xlsx").exists());
    for ops in [
        json!([]),
        json!([{"op": "explode"}]),
        json!([{"op": "format", "sheet": "Data", "range": "A1"}]),
        json!([{"op": "rename_sheet", "from": "Data", "to": "Other"}]),
        json!([{"op": "insert_rows", "sheet": "Data", "at": 0}]),
        json!([{"op": "set_range", "sheet": "Data", "start": "A1", "rows": [[1, {"x": 1}]]}]),
    ] {
        assert!(f.edit(&c, &src, &json!({"ops": ops})).is_err(), "{ops}");
    }
    let strict =
        json!({"ops": [{"op": "append_rows", "sheet": "Data", "rows": []}], "strict": true});
    assert!(f.edit(&c, &src, &strict).is_err());
    let lax = f
        .edit(
            &c,
            &src,
            &json!({"ops": [{"op": "append_rows", "sheet": "Data", "rows": []}]}),
        )
        .unwrap();
    assert!(
        lax.summary["warnings"]
            .to_string()
            .contains("changed nothing")
    );

    // out → .xltx is a template package; in_place rewrites the input.
    let tpl = dir.path().join("t.xltx");
    f.edit(
        &c,
        &src,
        &json!({"ops": [{"op": "set", "sheet": "Data", "ref": "A1", "value": "T"}], "out": tpl}),
    )
    .unwrap();
    let ct =
        formats_office::xlsx::pkg::part(std::fs::File::open(&tpl).unwrap(), "[Content_Types].xml")
            .unwrap();
    assert!(String::from_utf8_lossy(&ct).contains("template.main+xml"));
    f.edit(&c, &src, &json!({"ops": [{"op": "set", "sheet": "Data", "ref": "A1", "value": "IP"}], "in_place": true})).unwrap();
    assert_eq!(umya(&src).sheet_by_name("Data").unwrap().value("A1"), "IP");
}

#[test]
fn xlsm_edit_keeps_vba_project() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let src = dir.path().join("vba.xlsm");
    std::fs::copy(fx("vba.xlsm"), &src).unwrap();
    let vba = |p: &Path| {
        formats_office::xlsx::pkg::part(std::fs::File::open(p).unwrap(), "xl/vbaProject.bin")
            .expect("vbaProject.bin")
    };
    let orig = vba(&src);
    let f = reg();
    let f = f.get("xlsx").unwrap();
    let sheet = umya(&src).sheet_collection_no_check()[0].name().to_string();
    let r = f
        .edit(
            &c,
            &src,
            &json!({"ops": [{"op": "set", "sheet": sheet, "ref": "Z1", "value": 42}]}),
        )
        .unwrap();
    let out = &r.outputs[0].path;
    assert_eq!(formats::ext_of(out), "xlsm");
    assert_eq!(vba(out), orig, "vbaProject.bin byte for byte");
    let ct =
        formats_office::xlsx::pkg::part(std::fs::File::open(out).unwrap(), "[Content_Types].xml")
            .unwrap();
    assert!(String::from_utf8_lossy(&ct).contains("macroEnabled.main+xml"));
    structure_check(&std::fs::read(out).unwrap());
    // Writing the macro workbook as .xlsx drops the VBA project with a warning.
    let plain = dir.path().join("plain.xlsx");
    let r = f
        .edit(
            &c,
            &src,
            &json!({"ops": [{"op": "set", "sheet": sheet, "ref": "Z1", "value": 1}], "out": plain}),
        )
        .unwrap();
    assert!(r.summary["warnings"].to_string().contains("macros"));
    assert!(
        formats_office::xlsx::pkg::part(std::fs::File::open(&plain).unwrap(), "xl/vbaProject.bin")
            .is_none()
    );
}

#[test]
fn malformed_input_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    let reg = reg();
    let good = std::fs::read(fx("issues.xlsb")).unwrap();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("junk.xlsx", b"PK\x03\x04 this is not a zip at all".to_vec()),
        ("trunc.xlsb", good[..good.len() / 2].to_vec()),
        (
            "junk.xls",
            [&[0xD0u8, 0xCF, 0x11, 0xE0][..], &[7u8; 600][..]].concat(),
        ),
        ("empty.xlsx", Vec::new()),
    ];
    for (name, bytes) in cases {
        let p = dir.path().join(name);
        std::fs::write(&p, &bytes).unwrap();
        let id = match formats::ext_of(&p).as_str() {
            "xlsb" => "xlsb",
            "xls" => "xls",
            _ => "xlsx",
        };
        let f: &dyn Format = reg.get(id).unwrap();
        assert!(f.inspect(&c, &p, &json!({})).is_err(), "{name} inspect");
        assert!(f.query(&c, &p, &json!({})).is_err(), "{name} query");
        assert!(
            f.convert(&c, &p, "csv", &json!({})).is_err(),
            "{name} convert"
        );
        if id == "xlsx" {
            assert!(
                f.edit(
                    &c,
                    &p,
                    &json!({"ops": [{"op": "set", "sheet": "S", "ref": "A1", "value": 1}]})
                )
                .is_err(),
                "{name} edit"
            );
        }
    }
    let ok = dir.path().join("ok.xlsx");
    create(
        OfficeKind::Xlsx,
        &json!({"sheets": [{"rows": [["a"]]}]}),
        &ok,
    )
    .unwrap();
    let f = reg.get("xlsx").unwrap();
    assert!(f.query(&c, &ok, &json!({"sheet": "missing"})).is_err());
    assert!(f.query(&c, &ok, &json!({"range": "ZZZZ1"})).is_err());
    assert!(f.convert(&c, &ok, "pdf", &json!({})).is_err());
}
