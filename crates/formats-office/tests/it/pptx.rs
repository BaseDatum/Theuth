//! PowerPoint lane: create (ppt-rs and template), registry read ops, edit ops, malformed input.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use formats::{Ctx, Registry};
use formats_office::{OfficeKind, create};
use serde_json::{Value, json};

const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

fn fmt() -> Registry {
    let mut r = Registry::new();
    formats_office::pptx::register(&mut r);
    r
}

fn ctx(dir: &Path) -> Ctx {
    Ctx::new(dir.join("out"), Duration::from_secs(60)).unwrap()
}

fn png(dir: &Path) -> PathBuf {
    let p = dir.join("dot.png");
    std::fs::write(
        &p,
        base64::engine::general_purpose::STANDARD
            .decode(PNG_1X1)
            .unwrap(),
    )
    .unwrap();
    p
}

const TITLES: [&str; 7] = [
    "Plan 2027",
    "Goals",
    "Trade-offs",
    "Architecture",
    "Budget",
    "Growth",
    "Wrap-up",
];

fn acceptance_spec(img: &Path) -> Value {
    json!({
        "properties": {"title": "Plan 2027", "author": "theuth tests"},
        "size": "16:9",
        "slides": [
            {"layout": "title", "title": TITLES[0], "subtitle": "Draft for {{customer}}", "notes": "Open with the headline."},
            {"layout": "bullets", "title": TITLES[1], "bullets": ["Ship", {"text": "Measure weekly", "level": 1}, "Learn"]},
            {"layout": "two_column", "title": TITLES[2], "left": ["Fast", "Simple"], "right": ["Cheap"]},
            {"layout": "image", "title": TITLES[3], "image": img.display().to_string()},
            {"layout": "table", "title": TITLES[4], "table": [["Item", "Cost"], ["Infra", "10k"], ["People", 42]], "notes": "Costs are estimates."},
            {"layout": "chart", "title": TITLES[5], "chart": {"type": "column", "categories": ["Q1", "Q2", "Q3"],
              "series": [{"name": "Users", "values": [10, 20, 35]}, {"name": "Teams", "values": [1, 3, 4]}]}},
            {"title": TITLES[6], "bullets": ["Questions?"]}
        ],
        "fill": {"customer": "Acme"}
    })
}

fn zip_parts(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut out = BTreeMap::new();
    for i in 0..z.len() {
        let mut f = z.by_index(i).unwrap();
        let mut b = Vec::new();
        f.read_to_end(&mut b).unwrap();
        out.insert(f.name().unwrap().to_string(), b);
    }
    out
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let k = format!(" {name}=\"");
    let s = tag.find(&k)? + k.len();
    Some(&tag[s..s + tag[s..].find('"')?])
}

fn tags<'a>(xml: &'a str, open: &str) -> Vec<&'a str> {
    let mut v = Vec::new();
    let mut i = 0;
    while let Some(o) = xml[i..].find(open) {
        let s = i + o;
        let e = s + xml[s..].find('>').unwrap() + 1;
        v.push(&xml[s..e]);
        i = e;
    }
    v
}

/// §9c: every part named in [Content_Types].xml and every relationship target exists; all XML parts parse.
fn structure_check(bytes: &[u8]) {
    let parts = zip_parts(bytes);
    let ct = String::from_utf8(parts["[Content_Types].xml"].clone()).unwrap();
    for t in tags(&ct, "<Override ") {
        let pn = attr(t, "PartName").unwrap().trim_start_matches('/');
        assert!(
            parts.contains_key(pn),
            "content type names missing part {pn}"
        );
    }
    for (name, data) in &parts {
        if name.ends_with(".xml") || name.ends_with(".rels") {
            let mut r = quick_xml::Reader::from_reader(data.as_slice());
            let mut buf = Vec::new();
            loop {
                match r.read_event_into(&mut buf) {
                    Ok(quick_xml::events::Event::Eof) => break,
                    Ok(_) => {}
                    Err(e) => panic!("{name} does not parse: {e}"),
                }
                buf.clear();
            }
        }
        if let Some(src) = name.strip_suffix(".rels") {
            let src = src.replace("_rels/", "");
            let dir = src
                .rsplit_once('/')
                .map(|(d, _)| d.to_string())
                .unwrap_or_default();
            let xml = String::from_utf8(data.clone()).unwrap();
            for t in tags(&xml, "<Relationship ") {
                if attr(t, "TargetMode") == Some("External") {
                    continue;
                }
                let target = attr(t, "Target").unwrap();
                let resolved = if let Some(a) = target.strip_prefix('/') {
                    a.to_string()
                } else {
                    let mut segs: Vec<&str> = if dir.is_empty() {
                        vec![]
                    } else {
                        dir.split('/').collect()
                    };
                    for s in target.split('/') {
                        match s {
                            ".." => {
                                segs.pop();
                            }
                            "." => {}
                            s => segs.push(s),
                        }
                    }
                    segs.join("/")
                };
                assert!(
                    parts.contains_key(&resolved),
                    "{name}: target {target} ({resolved}) is missing"
                );
            }
        }
    }
}

fn validate(bytes: &[u8]) {
    let report = ppt_rs::validate_package_bytes(bytes);
    assert!(report.is_valid(), "ppt-rs validation: {:#?}", report.issues);
    structure_check(bytes);
}

fn theuth_markdown(bytes: Vec<u8>) -> String {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(tools::doc::to_markdown(bytes, tools::doc::Format::Pptx))
        .unwrap()
}

fn inspect(path: &Path) -> Value {
    let dir = path.parent().unwrap();
    fmt()
        .get("pptx")
        .unwrap()
        .inspect(&ctx(dir), path, &json!({}))
        .unwrap()
        .summary
}

fn titles(path: &Path) -> Vec<String> {
    inspect(path)["slide_list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["title"].as_str().unwrap_or("").to_string())
        .collect()
}

fn make_acceptance(dir: &Path) -> PathBuf {
    let out = dir.join("acceptance.pptx");
    let img = png(dir);
    let rep = create(OfficeKind::Pptx, &acceptance_spec(&img), &out).unwrap();
    assert!(rep.warnings.is_empty(), "warnings: {:?}", rep.warnings);
    out
}

#[test]
fn acceptance_deck_reads_back_everywhere() {
    let dir = tempfile::tempdir().unwrap();
    let out = make_acceptance(dir.path());
    let bytes = std::fs::read(&out).unwrap();
    if let Ok(dir) = std::env::var("OFFICE_EVIDENCE_DIR") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(&out, Path::new(&dir).join("acceptance.pptx")).unwrap();
    }
    validate(&bytes);

    // ppt-rs import
    let texts = ppt_rs::extract_slide_texts_from_bytes(&bytes).unwrap();
    assert_eq!(texts.len(), TITLES.len());
    for (t, s) in TITLES.iter().zip(&texts) {
        assert!(
            s.iter().any(|p| p.contains(t)),
            "ppt-rs import: slide {t:?} not in {s:?}"
        );
    }
    // theuth's reader
    let md = theuth_markdown(bytes.clone());
    for t in TITLES {
        assert!(md.contains(t), "tools::doc::to_markdown lacks {t:?}:\n{md}");
    }
    assert!(
        md.contains("Draft for Acme"),
        "fill did not reach the subtitle:\n{md}"
    );
    // the registry format
    let s = inspect(&out);
    assert_eq!(s["slides"], 7);
    assert_eq!(s["aspect"], "16:9");
    assert_eq!(s["tables"], 1);
    assert_eq!(s["charts"], 1);
    assert_eq!(s["images"], 1);
    assert_eq!(s["notes"], 2);
    assert_eq!(s["has_macros"], false);
    assert_eq!(s["properties"]["author"], "theuth tests");
    assert_eq!(titles(&out), TITLES);
}

/// An element of a parsed XML part (qualified names as written).
#[derive(Debug, Default)]
struct El {
    name: String,
    attrs: BTreeMap<String, String>,
    kids: Vec<El>,
    /// Non-whitespace text directly inside this element.
    text: String,
}

impl El {
    fn parse(xml: &[u8]) -> El {
        use quick_xml::events::{BytesStart, Event};
        let open = |e: &BytesStart| El {
            name: e.name().as_ref().to_string(),
            attrs: e
                .attributes()
                .map(|a| {
                    let a = a.unwrap();
                    (a.key.as_ref().to_string(), a.value.to_string())
                })
                .collect(),
            ..El::default()
        };
        let mut r = quick_xml::Reader::from_reader(xml);
        let mut buf = Vec::new();
        let mut stack = vec![El::default()];
        loop {
            match r.read_event_into(&mut buf).unwrap() {
                Event::Start(e) => stack.push(open(&e)),
                Event::Empty(e) => {
                    let el = open(&e);
                    stack.last_mut().unwrap().kids.push(el);
                }
                Event::End(_) => {
                    let mut el = stack.pop().unwrap();
                    el.text = el.text.trim().to_string();
                    stack.last_mut().unwrap().kids.push(el);
                }
                Event::Text(t) => stack.last_mut().unwrap().text.push_str(&t),
                Event::GeneralRef(g) => {
                    let c = match g.as_ref() {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "quot" => '"',
                        "apos" => '\'',
                        _ => g.resolve_char_ref().unwrap().expect("a known entity"),
                    };
                    stack.last_mut().unwrap().text.push(c);
                }
                Event::Eof => break,
                _ => {}
            }
            buf.clear();
        }
        stack.pop().unwrap().kids.pop().expect("a root element")
    }

    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a El> + 'a {
        self.kids.iter().filter(move |k| k.name == name)
    }

    fn one(&self, name: &str) -> &El {
        let mut it = self.kids.iter().filter(|k| k.name == name);
        let el = it
            .next()
            .unwrap_or_else(|| panic!("<{}> has no <{name}>", self.name));
        assert!(it.next().is_none(), "<{}> has two <{name}>", self.name);
        el
    }

    fn val(&self) -> &str {
        &self.attrs["val"]
    }

    /// Every descendant named `name`.
    fn deep<'a>(&'a self, name: &str, out: &mut Vec<&'a El>) {
        for k in &self.kids {
            if k.name == name {
                out.push(k);
            }
            k.deep(name, out);
        }
    }
}

/// A `c:strCache` / `c:numCache`: `ptCount` matches and the points are `idx` 0, 1, 2, ...
fn check_cache(cache: &El, want: usize, at: &str) {
    assert_eq!(cache.one("c:ptCount").val(), want.to_string(), "{at}");
    let idx: Vec<String> = cache.all("c:pt").map(|p| p.attrs["idx"].clone()).collect();
    let seq: Vec<String> = (0..want).map(|i| i.to_string()).collect();
    assert_eq!(idx, seq, "{at}: point idx must be sequential and unique");
}

#[test]
fn every_chart_type_writes_a_valid_chart_part() {
    let schema = formats_office::spec_schema(OfficeKind::Pptx);
    let kinds: Vec<String> = schema["properties"]["slides"]["items"]["properties"]["chart"]
        ["properties"]["type"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k.as_str().unwrap().to_string())
        .collect();
    assert!(kinds.len() >= 7, "{kinds:?}");
    let cats = ["North_East", "South & West", "<Central>"];
    let series = [
        ("Plan_2027", [12.5, 20.0, 35.0]),
        ("Actual", [1.0, -3.0, 4.0]),
    ];
    let slides: Vec<Value> = kinds
        .iter()
        .map(|k| {
            json!({"layout": "chart", "title": k, "chart": {"type": k, "title": k, "categories": cats,
                "series": series.iter().map(|(n, v)| json!({"name": n, "values": v})).collect::<Vec<_>>()}})
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("charts.pptx");
    let rep = create(
        OfficeKind::Pptx,
        &json!({"size": "16:9", "slides": slides}),
        &out,
    )
    .unwrap();
    assert_eq!(
        rep.warnings,
        ["slides[3].chart: a pie shows one series; only `Plan_2027` is drawn"],
        "{kinds:?}"
    );
    let bytes = std::fs::read(&out).unwrap();
    if let Ok(dir) = std::env::var("OFFICE_EVIDENCE_DIR") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(Path::new(&dir).join("charts.pptx"), &bytes).unwrap();
    }
    validate(&bytes);
    assert_eq!(inspect(&out)["charts"], kinds.len());

    let parts = zip_parts(&bytes);
    let mut seen = Vec::new();
    for (name, data) in parts
        .iter()
        .filter(|(n, _)| n.starts_with("ppt/charts/chart") && n.ends_with(".xml"))
    {
        let space = El::parse(data);
        assert_eq!(space.name, "c:chartSpace", "{name}");
        let chart = space.one("c:chart");
        let mut texts = Vec::new();
        chart.one("c:title").deep("a:t", &mut texts);
        let kind = texts[0].text.clone();
        let at = format!("{name} ({kind})");
        let plot = chart.one("c:plotArea");
        let types: Vec<&El> = plot
            .kids
            .iter()
            .filter(|k| k.name.ends_with("Chart"))
            .collect();
        assert_eq!(types.len(), 1, "{at}: one chart-type element");
        let ty = types[0];
        let want_ty = match kind.as_str() {
            "column" | "bar" | "stacked_column" => "c:barChart",
            "line" => "c:lineChart",
            "pie" => "c:pieChart",
            "doughnut" => "c:doughnutChart",
            "area" => "c:areaChart",
            other => panic!("{at}: no expectation for chart type {other}"),
        };
        assert_eq!(ty.name, want_ty, "{at}");

        // No element with children carries stray text (ppt-rs 0.2.39 wrote a `b` before `<c:crossAx>`).
        fn no_stray_text(e: &El, at: &str) {
            assert!(
                e.kids.is_empty() || e.text.is_empty(),
                "{at}: stray text {:?} in <{}>",
                e.text,
                e.name
            );
            for k in &e.kids {
                no_stray_text(k, at);
            }
        }
        no_stray_text(&space, &at);

        // Series: sequential unique idx/order; categories in c:cat before c:val; caches indexed 0..n.
        let sers: Vec<&El> = ty.all("c:ser").collect();
        let want_sers = if kind == "pie" { 1 } else { series.len() };
        assert_eq!(sers.len(), want_sers, "{at}");
        for (i, s) in sers.iter().enumerate() {
            assert_eq!(s.one("c:idx").val(), i.to_string(), "{at}: series idx");
            assert_eq!(s.one("c:order").val(), i.to_string(), "{at}: series order");
            let mut names = Vec::new();
            s.one("c:tx").deep("c:v", &mut names);
            assert_eq!(names[0].text, series[i].0, "{at}: series name in c:tx");
            let order: Vec<&str> = s.kids.iter().map(|k| k.name.as_str()).collect();
            let (ci, vi) = (
                order.iter().position(|n| *n == "c:cat").expect("c:cat"),
                order.iter().position(|n| *n == "c:val").expect("c:val"),
            );
            assert!(ci < vi, "{at}: c:cat must precede c:val: {order:?}");
            let cat = s.one("c:cat").one("c:strRef").one("c:strCache");
            check_cache(cat, cats.len(), &at);
            let got: Vec<String> = cat.all("c:pt").map(|p| p.one("c:v").text.clone()).collect();
            assert_eq!(got, cats, "{at}: category labels");
            let val = s.one("c:val").one("c:numRef").one("c:numCache");
            check_cache(val, series[i].1.len(), &at);
        }

        // Axes: siblings of the chart-type element, never inside it, cross-referenced by axId.
        for ax in ["c:catAx", "c:valAx", "c:dateAx", "c:serAx"] {
            let mut inside = Vec::new();
            ty.deep(ax, &mut inside);
            assert!(inside.is_empty(), "{at}: <{ax}> nested in <{}>", ty.name);
        }
        let ids: Vec<&str> = ty.all("c:axId").map(El::val).collect();
        if matches!(kind.as_str(), "pie" | "doughnut") {
            assert!(ids.is_empty(), "{at}: no axes");
            assert_eq!(plot.all("c:catAx").count() + plot.all("c:valAx").count(), 0);
        } else {
            let (cat_ax, val_ax) = (plot.one("c:catAx"), plot.one("c:valAx"));
            let (c, v) = (cat_ax.one("c:axId").val(), val_ax.one("c:axId").val());
            assert_ne!(c, v, "{at}");
            assert_eq!(ids, [c, v], "{at}: chart axId must name both axes");
            assert_eq!(cat_ax.one("c:crossAx").val(), v, "{at}");
            assert_eq!(val_ax.one("c:crossAx").val(), c, "{at}");
            let pos = |e: &El| plot.kids.iter().position(|k| std::ptr::eq(k, e)).unwrap();
            assert!(
                pos(ty) < pos(cat_ax) && pos(cat_ax) < pos(val_ax),
                "{at}: axes follow the chart"
            );
        }
        assert!(chart.all("c:legend").count() == 1, "{at}");
        space.one("c:externalData");

        // The embedded workbook holds the same data.
        let rels = String::from_utf8(
            parts[&name
                .replace("charts/", "charts/_rels/")
                .replace(".xml", ".xml.rels")]
                .clone(),
        )
        .unwrap();
        let target = attr(tags(&rels, "<Relationship ")[0], "Target").unwrap();
        let book = &parts[&format!("ppt/{}", target.trim_start_matches("../"))];
        let mut wb: calamine::Xlsx<_> =
            calamine::open_workbook_from_rs(std::io::Cursor::new(book.clone())).unwrap();
        let sheet = calamine::Reader::worksheet_range(&mut wb, "Sheet1").unwrap();
        assert_eq!(
            sheet.get_value((0, 1)),
            Some(&calamine::Data::String(series[0].0.into())),
            "{at}"
        );
        assert_eq!(
            sheet.get_value((1, 0)),
            Some(&calamine::Data::String(cats[0].into())),
            "{at}"
        );
        assert_eq!(
            sheet.get_value((2, 2)),
            Some(&calamine::Data::Float(-3.0)),
            "{at}"
        );
        seen.push(kind);
    }
    seen.sort();
    let mut want = kinds.clone();
    want.sort();
    assert_eq!(seen, want, "one chart part per type");
}

#[test]
fn four_by_three_and_output_kinds() {
    let dir = tempfile::tempdir().unwrap();
    let spec = json!({"size": "4:3", "slides": [{"title": "One", "bullets": ["a"]}]});
    for (ext, kind) in [
        ("pptx", "presentation"),
        ("potx", "template"),
        ("ppsx", "slideshow"),
    ] {
        let out = dir.path().join(format!("d.{ext}"));
        create(OfficeKind::Pptx, &spec, &out).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        structure_check(&bytes);
        let s = inspect(&out);
        assert_eq!(s["kind"], kind, "{ext}");
        assert_eq!(s["aspect"], "4:3");
    }
}

#[test]
fn registry_query_convert_diff() {
    let dir = tempfile::tempdir().unwrap();
    let out = make_acceptance(dir.path());
    let f = fmt();
    let det = f.detect(&out).unwrap();
    assert_eq!(det.info().id, "pptx");
    let c = ctx(dir.path());
    let q = det
        .query(&c, &out, &json!({"contains": "infra"}))
        .unwrap()
        .summary;
    assert_eq!(q["slides"].as_array().unwrap().len(), 1);
    assert_eq!(q["slides"][0]["title"], "Budget");
    assert_eq!(q["slides"][0]["tables"][0][1][0], "Infra");
    assert_eq!(q["slides"][0]["notes"], "Costs are estimates.");
    let q = det.query(&c, &out, &json!({"slide": 2})).unwrap().summary;
    assert_eq!(
        q["slides"][0]["text"],
        json!(["Ship", "Measure weekly", "Learn"])
    );
    assert!(det.query(&c, &out, &json!({"slide": 99})).is_err());

    let md = det.convert(&c, &out, "md", &json!({})).unwrap();
    let text = std::fs::read_to_string(&md.outputs[0].path).unwrap();
    for t in TITLES {
        assert!(text.contains(&format!("## {t}")), "{t} missing in\n{text}");
    }
    assert!(text.contains("  - Measure weekly"));
    assert!(text.contains("| Infra | 10k |"));
    for to in ["txt", "json"] {
        let r = det.convert(&c, &out, to, &json!({})).unwrap();
        assert!(
            std::fs::read_to_string(&r.outputs[0].path)
                .unwrap()
                .contains("Trade-offs")
        );
    }
    assert!(det.convert(&c, &out, "pdf", &json!({})).is_err());

    let edited = dir.path().join("edited.pptx");
    det.edit(
        &c,
        &out,
        &json!({"out": edited, "ops": [{"op": "replace", "find": "Ship", "replace": "Launch"}]}),
    )
    .unwrap();
    let d = det.diff(&c, &out, &edited, &json!({})).unwrap().summary;
    assert_eq!(d["changed"], 1);
    assert_eq!(d["changes"][0]["slide"], 2);
    assert_eq!(d["changes"][0]["added"], json!(["Launch"]));
    assert_eq!(d["changes"][0]["removed"], json!(["Ship"]));
}

#[test]
fn template_fill_and_placeholders() {
    let dir = tempfile::tempdir().unwrap();
    // A brand template (.potx) with a {{customer}} cover slide.
    let potx = dir.path().join("brand.potx");
    create(
        OfficeKind::Pptx,
        &json!({"slides": [{"layout": "title", "title": "Proposal for {{customer}}", "subtitle": "{{date}}", "notes": "Prepared for {{customer}}"}]}),
        &potx,
    )
    .unwrap();
    assert_eq!(inspect(&potx)["kind"], "template");
    let layouts: Vec<String> = inspect(&potx)["layouts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        layouts.iter().any(|l| l == "Title and Content"),
        "layouts: {layouts:?}"
    );

    let img = png(dir.path());
    let out = dir.path().join("from-template.pptx");
    let rep = create(
        OfficeKind::Pptx,
        &json!({
            "template": potx,
            "properties": {"title": "Acme proposal"},
            "fill": {"customer": "Acme", "date": "2027-01-04"},
            "slides": [
                {"layout": "Title and Content", "placeholders": {"title": "From the template", "body": ["alpha", {"text": "beta", "level": 1}]}, "notes": "speak {{customer}}"},
                {"layout": "two_column", "title": "Columns", "left": ["L1"], "right": ["R1", "R2"]},
                {"layout": "table", "title": "Numbers", "table": [["k", "v"], ["a", "1"]]},
                {"layout": "image", "title": "Picture", "image": img.display().to_string()}
            ]
        }),
        &out,
    )
    .unwrap();
    assert!(rep.warnings.is_empty(), "{:?}", rep.warnings);
    let bytes = std::fs::read(&out).unwrap();
    if let Ok(dir) = std::env::var("OFFICE_EVIDENCE_DIR") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(&potx, Path::new(&dir).join("brand.potx")).unwrap();
        std::fs::copy(&out, Path::new(&dir).join("from-template.pptx")).unwrap();
    }
    validate(&bytes);
    let s = inspect(&out);
    assert_eq!(s["kind"], "presentation");
    assert_eq!(s["slides"], 5);
    assert_eq!(
        titles(&out),
        [
            "Proposal for Acme",
            "From the template",
            "Columns",
            "Numbers",
            "Picture"
        ]
    );
    assert_eq!(s["slide_list"][1]["layout"], "Title and Content");
    assert_eq!(s["tables"], 1);
    assert_eq!(s["images"], 1);
    let f = fmt();
    let det = f.get("pptx").unwrap();
    let c = ctx(dir.path());
    let q = det.query(&c, &out, &json!({})).unwrap().summary;
    assert_eq!(q["slides"][0]["notes"], "Prepared for Acme");
    assert_eq!(q["slides"][0]["text"], json!(["2027-01-04"]));
    assert_eq!(q["slides"][1]["text"], json!(["alpha", "beta"]));
    assert_eq!(q["slides"][1]["notes"], "speak Acme");
    assert_eq!(q["slides"][2]["text"], json!(["L1", "R1", "R2"]));
    let md = theuth_markdown(bytes);
    assert!(
        md.contains("From the template") && md.contains("Proposal for Acme"),
        "{md}"
    );
    assert!(!md.contains("{{customer}}"));
    // The template's theme and master come through unchanged.
    let (a, b) = (
        zip_parts(&std::fs::read(&potx).unwrap()),
        zip_parts(&std::fs::read(&out).unwrap()),
    );
    assert_eq!(a["ppt/theme/theme1.xml"], b["ppt/theme/theme1.xml"]);
    assert_eq!(
        a["ppt/slideMasters/slideMaster1.xml"],
        b["ppt/slideMasters/slideMaster1.xml"]
    );

    // Without the template's own slides.
    let out2 = dir.path().join("only-new.pptx");
    create(
        OfficeKind::Pptx,
        &json!({"template": potx, "keep_template_slides": false, "slides": [{"layout": "bullets", "title": "Only", "bullets": ["x"]}]}),
        &out2,
    )
    .unwrap();
    validate(&std::fs::read(&out2).unwrap());
    assert_eq!(titles(&out2), ["Only"]);
}

fn edit(path: &Path, out: &Path, ops: Value) -> Result<Value, formats::FmtError> {
    let dir = path.parent().unwrap();
    fmt()
        .get("pptx")
        .unwrap()
        .edit(&ctx(dir), path, &json!({"out": out, "ops": ops}))
        .map(|r| r.summary)
}

#[test]
fn edit_ops() {
    let dir = tempfile::tempdir().unwrap();
    let src = make_acceptance(dir.path());
    let before = std::fs::read(&src).unwrap();
    let out = dir.path().join("e.pptx");

    // replace keeps untouched parts byte for byte (raw entries copied).
    let s = edit(
        &src,
        &out,
        json!([{"op": "replace", "find": "Fast", "replace": "Quick"}]),
    )
    .unwrap();
    assert_eq!(s["ops"][0]["count"], 1);
    let after = std::fs::read(&out).unwrap();
    validate(&after);
    let (pa, pb) = (zip_parts(&before), zip_parts(&after));
    let changed: Vec<&String> = pa.keys().filter(|k| pa[*k] != pb[*k]).collect();
    assert_eq!(changed, ["ppt/slides/slide3.xml"]);
    assert_eq!(std::fs::read(&src).unwrap(), before, "input modified");
    {
        let mut za = zip::ZipArchive::new(std::io::Cursor::new(&before)).unwrap();
        let mut zb = zip::ZipArchive::new(std::io::Cursor::new(&after)).unwrap();
        let (ra, rb) = (
            za.by_name("ppt/theme/theme1.xml").unwrap(),
            zb.by_name("ppt/theme/theme1.xml").unwrap(),
        );
        assert_eq!(
            (ra.crc32(), ra.compressed_size()),
            (rb.crc32(), rb.compressed_size())
        );
    }

    // fill
    let tpl = dir.path().join("tpl.pptx");
    create(
        OfficeKind::Pptx,
        &json!({"slides": [{"title": "Hi {{who}}", "bullets": ["{{who}} and {{what}}"]}]}),
        &tpl,
    )
    .unwrap();
    let s = edit(
        &tpl,
        &out,
        json!([{"op": "fill", "values": {"who": "Ada", "what": "Bob", "nope": "x"}}]),
    )
    .unwrap();
    assert_eq!(s["ops"][0]["count"]["who"], 2);
    assert_eq!(s["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(titles(&out), ["Hi Ada"]);
    assert!(edit(&tpl, &out, json!([{"op": "fill", "values": {"nope": "x"}}])).is_ok());
    let strict = fmt().get("pptx").unwrap().edit(&ctx(dir.path()), &tpl, &json!({"out": out, "strict": true, "ops": [{"op": "replace", "find": "zzz", "replace": "y"}]}));
    assert!(strict.is_err());

    // add_slide at 2
    edit(&src, &out, json!([{"op": "add_slide", "at": 2, "slide": {"layout": "bullets", "title": "Inserted", "bullets": ["new"], "notes": "n"}}])).unwrap();
    validate(&std::fs::read(&out).unwrap());
    let t = titles(&out);
    assert_eq!(t.len(), 8);
    assert_eq!(t[1], "Inserted");
    assert_eq!(t[2], "Goals");

    // remove_slide
    edit(&src, &out, json!([{"op": "remove_slide", "index": 5}])).unwrap();
    validate(&std::fs::read(&out).unwrap());
    let t = titles(&out);
    assert_eq!(t.len(), 6);
    assert!(!t.contains(&"Budget".to_string()));
    assert_eq!(inspect(&out)["notes"], 1);

    // move_slide
    edit(
        &src,
        &out,
        json!([{"op": "move_slide", "from": 1, "to": 3}]),
    )
    .unwrap();
    validate(&std::fs::read(&out).unwrap());
    assert_eq!(&titles(&out)[..3], ["Goals", "Trade-offs", "Plan 2027"]);

    // set_notes: new notes slide and replacing existing notes
    edit(&src, &out, json!([{"op": "set_notes", "index": 2, "text": "line one\nline two"}, {"op": "set_notes", "index": 1, "text": "replaced"}])).unwrap();
    validate(&std::fs::read(&out).unwrap());
    let q = fmt()
        .get("pptx")
        .unwrap()
        .query(&ctx(dir.path()), &out, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(q["slides"][1]["notes"], "line one\nline two");
    assert_eq!(q["slides"][0]["notes"], "replaced");

    // all-or-nothing: a failing op leaves no output
    let none = dir.path().join("none.pptx");
    assert!(edit(&src, &none, json!([{"op": "replace", "find": "Ship", "replace": "x"}, {"op": "remove_slide", "index": 99}])).is_err());
    assert!(!none.exists());
    assert!(edit(&src, &none, json!([{"op": "explode"}])).is_err());
}

#[test]
fn pptm_macros_survive_edit() {
    let dir = tempfile::tempdir().unwrap();
    let src = make_acceptance(dir.path());
    // Turn the deck into a .pptm with a vbaProject.bin.
    let parts = {
        let mut z = zip::ZipArchive::new(std::fs::File::open(&src).unwrap()).unwrap();
        let mut v = Vec::new();
        for i in 0..z.len() {
            let mut f = z.by_index(i).unwrap();
            let mut b = Vec::new();
            f.read_to_end(&mut b).unwrap();
            v.push((f.name().unwrap().to_string(), b));
        }
        v
    };
    let vba: Vec<u8> = (0..4096u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    let pptm = dir.path().join("macro.pptm");
    {
        let mut w = zip::ZipWriter::new(std::fs::File::create(&pptm).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        for (n, b) in &parts {
            let mut b = b.clone();
            if n == "[Content_Types].xml" {
                let s = String::from_utf8(b).unwrap()
                    .replace("presentationml.presentation.main+xml", "PLACEHOLDER")
                    .replace("application/vnd.openxmlformats-officedocument.PLACEHOLDER", "application/vnd.ms-powerpoint.presentation.macroEnabled.main+xml")
                    .replace("</Types>", "<Default Extension=\"bin\" ContentType=\"application/vnd.ms-office.vbaProject\"/></Types>");
                b = s.into_bytes();
            }
            if n == "ppt/_rels/presentation.xml.rels" {
                b = String::from_utf8(b).unwrap().replace("</Relationships>", "<Relationship Id=\"rIdVba\" Type=\"http://schemas.microsoft.com/office/2006/relationships/vbaProject\" Target=\"vbaProject.bin\"/></Relationships>").into_bytes();
            }
            w.start_file(n.as_str(), o).unwrap();
            w.write_all(&b).unwrap();
        }
        w.start_file("ppt/vbaProject.bin", o).unwrap();
        w.write_all(&vba).unwrap();
        w.finish().unwrap();
    }
    assert_eq!(inspect(&pptm)["has_macros"], true);
    let out = dir.path().join("macro.edited.pptm");
    edit(&pptm, &out, json!([{"op": "replace", "find": "Goals", "replace": "Aims"}, {"op": "add_slide", "slide": {"title": "More"}}])).unwrap();
    let after = zip_parts(&std::fs::read(&out).unwrap());
    assert_eq!(after["ppt/vbaProject.bin"], vba);
    assert!(
        String::from_utf8(after["[Content_Types].xml"].clone())
            .unwrap()
            .contains("macroEnabled.main+xml")
    );
    let s = inspect(&out);
    assert_eq!(s["has_macros"], true);
    assert_eq!(s["slides"], 8);
    structure_check(&std::fs::read(&out).unwrap());
}

#[test]
fn malformed_input_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let f = fmt();
    let det = f.get("pptx").unwrap();
    let c = ctx(dir.path());
    let junk = dir.path().join("junk.pptx");
    std::fs::write(&junk, b"PK\x03\x04 not really a zip").unwrap();
    assert!(det.inspect(&c, &junk, &json!({})).is_err());
    assert!(det.edit(&c, &junk, &json!({"ops": []})).is_err());
    // A zip that is not a deck.
    let other = dir.path().join("other.pptx");
    {
        let mut w = zip::ZipWriter::new(std::fs::File::create(&other).unwrap());
        w.start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        w.write_all(b"<w:document/>").unwrap();
        w.finish().unwrap();
    }
    assert!(det.inspect(&c, &other, &json!({})).is_err());
    // A deck whose slide XML is broken.
    let src = make_acceptance(dir.path());
    let broken = dir.path().join("broken.pptx");
    {
        let mut z = zip::ZipArchive::new(std::fs::File::open(&src).unwrap()).unwrap();
        let mut w = zip::ZipWriter::new(std::fs::File::create(&broken).unwrap());
        for i in 0..z.len() {
            let mut fl = z.by_index(i).unwrap();
            let name = fl.name().unwrap().to_string();
            let mut b = Vec::new();
            fl.read_to_end(&mut b).unwrap();
            if name == "ppt/slides/slide2.xml" {
                b = b"<p:sld><p:cSld><a:t>unclosed".to_vec();
            }
            w.start_file(name.as_str(), zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(&b).unwrap();
        }
        w.finish().unwrap();
    }
    assert!(det.inspect(&c, &broken, &json!({})).is_err());

    // Bad specs.
    let out = dir.path().join("bad.pptx");
    assert!(create(OfficeKind::Pptx, &json!([]), &out).is_err());
    assert!(create(OfficeKind::Pptx, &json!({"slides": "nope"}), &out).is_err());
    assert!(create(OfficeKind::Pptx, &json!({"slides": []}), &out).is_err());
    assert!(
        create(
            OfficeKind::Pptx,
            &json!({"slides": [{"chart": {"series": []}}]}),
            &out
        )
        .is_err()
    );
    assert!(
        create(
            OfficeKind::Pptx,
            &json!({"slides": [{"title": "x"}], "size": "21:9"}),
            &out
        )
        .is_err()
    );
    assert!(
        create(
            OfficeKind::Pptx,
            &json!({"slides": [{"title": "x"}]}),
            &dir.path().join("x.docx")
        )
        .is_err()
    );
    assert!(
        create(
            OfficeKind::Pptx,
            &json!({"template": "/nonexistent/t.potx", "slides": []}),
            &out
        )
        .is_err()
    );
    // Unknown keys warn.
    let r = create(
        OfficeKind::Pptx,
        &json!({"slides": [{"title": "x", "colour": "red"}], "bogus": 1}),
        &out,
    )
    .unwrap();
    assert_eq!(r.warnings.len(), 2);
}

#[test]
fn spec_schema_is_real() {
    let s = formats_office::spec_schema(OfficeKind::Pptx);
    assert!(s["properties"]["slides"]["items"]["properties"]["chart"].is_object());
    assert!(s["properties"]["template"].is_object());
}
