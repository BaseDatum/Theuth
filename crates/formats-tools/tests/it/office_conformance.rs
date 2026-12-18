//! Contract §9 conformance through the agent tools: `office_create` writes the three acceptance files (an xlsx with
//! formulas, formats and a chart; a docx with headings, a table and an image; a pptx of seven slides), then
//! file_inspect / file_query / file_convert / file_edit run on each, theuth's own reader (`tools::doc::to_markdown`)
//! reads each back, and each package passes the structure check. `OFFICE_EVIDENCE_DIR=<dir>` keeps the files.
#![cfg(feature = "formats-office")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use formats_tools::office::OfficeCreateTool;
use formats_tools::{
    FileConvertTool, FileEditTool, FileInspectTool, FileQueryTool, build_registry,
};
use runtime::SessionId;
use serde_json::{Value, json};
use tools::{ErasedTool, SessionResources, ToolCx, ToolOutput};

struct Env {
    _tmp: tempfile::TempDir,
    out: PathBuf,
    reg: Arc<formats::Registry>,
    n: usize,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let out = std::env::var_os("OFFICE_EVIDENCE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| tmp.path().join("out"));
        std::fs::create_dir_all(&out).unwrap();
        Self {
            _tmp: tmp,
            out,
            reg: Arc::new(build_registry()),
            n: 0,
        }
    }

    async fn call(&mut self, tool: &dyn ErasedTool, args: Value) -> ToolOutput {
        self.n += 1;
        let cx = ToolCx {
            session: SessionId::new(),
            call_id: format!("{}-{}", tool.spec().name, self.n),
            quiet: true,
            resources: SessionResources::durable_arc(self._tmp.path()),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };
        let out = tool.call(args.clone(), cx).await.unwrap();
        assert!(
            !out.is_error,
            "{} {args}: {}",
            tool.spec().name,
            out.content
        );
        out
    }

    async fn create(&mut self, kind: &str, name: &str, spec: Value) -> (PathBuf, Value) {
        let path = self.out.join(name);
        let out = self
            .call(
                &OfficeCreateTool,
                json!({"kind": kind, "spec": spec, "path": path, "overwrite": true}),
            )
            .await;
        let v = out.structured.unwrap();
        assert_eq!(v["path"], json!(path));
        assert!(
            v["warnings"].as_array().unwrap().is_empty(),
            "{kind} warnings: {}",
            v["warnings"]
        );
        let bytes = std::fs::read(&path).unwrap();
        formats_office::check_package(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        (path, v["summary"].clone())
    }

    async fn inspect(&mut self, p: &Path) -> Value {
        let tool = FileInspectTool {
            reg: self.reg.clone(),
        };
        self.call(&tool, json!({"path": p}))
            .await
            .structured
            .unwrap()
    }

    /// Convert `p` to `to`; returns the text of the first output.
    async fn convert(&mut self, p: &Path, to: &str) -> String {
        let tool = FileConvertTool {
            reg: self.reg.clone(),
        };
        let v = self
            .call(&tool, json!({"path": p, "to": to}))
            .await
            .structured
            .unwrap();
        let out = PathBuf::from(v["outputs"][0]["path"].as_str().unwrap());
        assert!(
            out.extension().is_some_and(|e| e == to),
            "{}",
            out.display()
        );
        std::fs::read_to_string(out).unwrap()
    }
}

async fn markdown(p: &Path, f: tools::doc::Format) -> String {
    tools::doc::to_markdown(std::fs::read(p).unwrap(), f)
        .await
        .unwrap()
}

fn picture(dir: &Path) -> PathBuf {
    let p = dir.join("architecture.png");
    formats::render::svg_to_png(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="240" viewBox="0 0 480 240">
             <rect width="480" height="240" fill="#F4F7FB"/>
             <rect x="30" y="80" width="120" height="80" rx="10" fill="#4472C4"/>
             <rect x="180" y="80" width="120" height="80" rx="10" fill="#ED7D31"/>
             <rect x="330" y="80" width="120" height="80" rx="10" fill="#70AD47"/>
             <path d="M150 120 H180 M300 120 H330" stroke="#333" stroke-width="4"/>
           </svg>"##,
        &p,
        480,
    )
    .unwrap();
    p
}

fn xlsx_spec() -> Value {
    let regions = [
        "North", "South", "East", "West", "Central", "Coast", "Hills", "Islands",
    ];
    let mut rows = vec![json!(["Region", "Q1", "Q2", "Total", "Share"])];
    for (i, r) in regions.iter().enumerate() {
        let n = i + 2;
        rows.push(
            json!([r, 10 + i as i64, 12.5 + i as f64, format!("=SUM(B{n}:C{n})"),
                         {"v": format!("=D{n}/SUM($D$2:$D$9)"), "format": "0.0%"}]),
        );
    }
    json!({
        "properties": {"title": "Integration workbook", "author": "theuth"},
        "sheets": [{
            "name": "Sales", "rows": rows,
            "cells": [{"ref": "G1", "value": "Average total", "style": {"bold": true}},
                      {"ref": "H1", "value": "=AVERAGE(D2:D9)", "format": "0.00", "style": {"bold": true, "bg_color": "#FFF2CC", "border": "thin"}}],
            "columns": [{"col": "A", "width": 16}, {"col": "B:D", "width": 12, "format": "#,##0.00"}, {"col": "G", "width": 16}],
            "header_style": {"bold": true, "bg_color": "#DDEBF7", "border": "thin", "align": "center"},
            "freeze": {"row": 1, "col": 0},
            "tables": [{"range": "A1:E9", "name": "SalesTable", "style": "TableStyleMedium9"}],
            "charts": [{"type": "column", "title": "By quarter", "categories": "A2:A9",
                        "series": [{"name": "Q1", "values": "B2:B9"}, {"name": "Q2", "values": "C2:C9"}],
                        "anchor": "G4", "size": [480, 288], "x_title": "Region", "y_title": "Units"}]
        }]
    })
}

fn docx_spec(img: &Path) -> Value {
    json!({
        "properties": {"title": "Integration report", "author": "theuth"},
        "page": {"size": "a4", "margins_mm": 20},
        "header": "theuth — integration evidence",
        "footer": "Page {page} of {pages}",
        "blocks": [
            {"heading": "Overview", "level": 1},
            {"paragraph": [{"text": "This report was written by ", "bold": false}, {"text": "office_create", "code": true},
                           {"text": " for {{customer}}."}]},
            {"list": ["Headings", "A table", {"text": "An image", "children": ["with a caption"]}], "ordered": true},
            {"heading": "Figures", "level": 2},
            {"table": {"rows": [["Region", "Units"], ["North", "22.5"], ["Islands", "36.5"]], "header": true,
                       "widths_pct": [60, 40], "style": "grid"}},
            {"image": {"path": img, "width_px": 400, "caption": "Figure 1: architecture"}},
            {"heading": "Appendix", "level": 1},
            {"paragraph": "DRAFT: remove before sending."}
        ]
    })
}

const SLIDES: [&str; 7] = [
    "Integration deck",
    "Goals",
    "Trade-offs",
    "Architecture",
    "Budget",
    "Growth",
    "Next steps",
];

fn pptx_spec(img: &Path) -> Value {
    json!({
        "properties": {"title": "Integration deck", "author": "theuth"},
        "size": "16:9",
        "slides": [
            {"layout": "title", "title": SLIDES[0], "subtitle": "office_create conformance", "notes": "Opening."},
            {"layout": "bullets", "title": SLIDES[1], "bullets": ["Create", {"text": "xlsx, docx, pptx", "level": 1}, "Read back", "Edit"]},
            {"layout": "two_column", "title": SLIDES[2], "left": ["Native Rust", "Every OS"], "right": ["No render engine", "Fewer features"]},
            {"layout": "image", "title": SLIDES[3], "image": img},
            {"layout": "table", "title": SLIDES[4], "table": [["Item", "Cost"], ["Infra", "10k"], ["People", "90k"]]},
            {"layout": "chart", "title": SLIDES[5], "chart": {"type": "column", "categories": ["Q1", "Q2", "Q3"],
                "series": [{"name": "Users", "values": [10, 20, 35]}]}},
            {"layout": "bullets", "title": SLIDES[6], "bullets": ["Land", "Ship"], "notes": "Close."}
        ]
    })
}

#[tokio::test]
async fn acceptance_files_through_the_tools() {
    let mut env = Env::new();
    let img = picture(env._tmp.path());

    // xlsx: formulas, formats, a table and a chart.
    let (x, sum) = env
        .create("xlsx", "integ-acceptance.xlsx", xlsx_spec())
        .await;
    assert_eq!(sum["charts"], 1, "{sum}");
    let i = env.inspect(&x).await;
    assert_eq!(i["format"], "xlsx");
    let md = markdown(&x, tools::doc::Format::Excel).await;
    for want in ["Region", "North", "Islands", "22.5", "Average total"] {
        assert!(md.contains(want), "xlsx markdown lacks {want:?}:\n{md}");
    }
    let csv = env.convert(&x, "csv").await;
    assert!(csv.starts_with("Region,Q1,Q2,Total,Share"), "{csv}");
    let q = env
        .call(
            &FileQueryTool {
                reg: env.reg.clone(),
            },
            json!({"path": x, "args": {"sheet": "Sales", "limit": 2}}),
        )
        .await;
    assert!(q.content.contains("North"), "{}", q.content);

    // docx: headings, a table, an image.
    let (d, _) = env
        .create("docx", "integ-acceptance.docx", docx_spec(&img))
        .await;
    assert_eq!(env.inspect(&d).await["format"], "docx");
    let md = markdown(&d, tools::doc::Format::Docx).await;
    for want in [
        "Overview",
        "Figures",
        "Appendix",
        "Region",
        "Islands",
        "office_create",
    ] {
        assert!(md.contains(want), "docx markdown lacks {want:?}:\n{md}");
    }
    assert!(
        md.contains("# Overview"),
        "headings are Heading styles:\n{md}"
    );
    let conv = env.convert(&d, "md").await;
    assert!(
        conv.contains("Overview") && conv.contains("Islands"),
        "{conv}"
    );

    // file_edit on the docx: fill, delete a paragraph, append a second image. Drawing ids stay unique.
    let edited = env.out.join("integ-acceptance.edited.docx");
    let ops = json!([
        {"op": "fill", "values": {"customer": "Acme"}},
        {"op": "delete_paragraphs", "containing": "DRAFT"},
        {"op": "append", "blocks": [{"heading": "Added", "level": 1}, {"image": {"path": img, "width_px": 200}}]}
    ]);
    env.call(
        &FileEditTool {
            reg: env.reg.clone(),
        },
        json!({"path": d, "out": edited, "args": {"ops": ops}}),
    )
    .await;
    let bytes = std::fs::read(&edited).unwrap();
    formats_office::check_package(&bytes).unwrap();
    let doc = String::from_utf8(
        formats_office::xlsx::pkg::part(std::io::Cursor::new(&bytes), "word/document.xml").unwrap(),
    )
    .unwrap();
    let ids: Vec<&str> = doc
        .match_indices("<wp:docPr ")
        .map(|(i, _)| {
            doc[i..]
                .split(" id=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
        })
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert_ne!(ids[0], ids[1], "duplicate wp:docPr ids");
    let md = markdown(&edited, tools::doc::Format::Docx).await;
    assert!(
        md.contains("for Acme") && md.contains("Added") && !md.contains("DRAFT"),
        "{md}"
    );

    // pptx: seven slides of every built-in layout.
    let (p, _) = env
        .create("pptx", "integ-acceptance.pptx", pptx_spec(&img))
        .await;
    let i = env.inspect(&p).await;
    assert_eq!(i["summary"]["slides"], 7, "{i}");
    let md = markdown(&p, tools::doc::Format::Pptx).await;
    for t in SLIDES {
        assert!(md.contains(t), "pptx markdown lacks {t:?}:\n{md}");
    }
    let conv = env.convert(&p, "md").await;
    assert!(SLIDES.iter().all(|t| conv.contains(t)), "{conv}");
}
