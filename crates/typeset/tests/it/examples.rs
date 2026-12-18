//! The starter data templates (design 250 §6, `examples/`): each compiles with its sample data
//! the two ways `typst_render` hands data over, on A4 by default and US Letter on request, and a
//! missing `data.json` is a located error, not a blank page. Every example in the `typst` skill
//! compiles too.
//!
//! `TYPST_PROOF_DIR=/tmp cargo test -p typeset --test it -- examples::` also writes page 1 of each as
//! `typst-proof-template-<name>.png` into that directory.

use std::collections::BTreeMap;

use typeset::{
    CompileRequest, ExportFormat, Layout, TEMPLATES, Template, Theme, VirtualFile, compile, skill,
};

const A4_PT: (f64, f64) = (595.28, 841.89);
const LETTER_PT: (f64, f64) = (612.0, 792.0);

fn with_file(t: &Template) -> CompileRequest {
    CompileRequest {
        source: t.source.into(),
        layout: Layout::Paged,
        files: vec![VirtualFile {
            path: "data.json".into(),
            text: Some(t.sample.into()),
            base64: None,
        }],
        ..CompileRequest::default()
    }
}

fn assert_size(name: &str, got: (f64, f64), want: (f64, f64)) {
    assert!(
        (got.0 - want.0).abs() < 0.5 && (got.1 - want.1).abs() < 0.5,
        "{name}: page is {got:?} pt, want {want:?}"
    );
}

#[test]
fn every_template_renders_its_sample_on_one_clean_a4_page() {
    assert_eq!(TEMPLATES.map(|t| t.name), ["report", "invoice", "status"]);
    for t in &TEMPLATES {
        let out = compile(&with_file(t));
        assert!(out.ok, "{}: {:?}", t.name, out.diagnostics);
        assert!(
            out.diagnostics.is_empty(),
            "{}: {:?}",
            t.name,
            out.diagnostics
        );
        assert_eq!(out.pages.len(), 1, "{}", t.name);
        let p = &out.pages[0];
        assert_size(t.name, (p.width_pt, p.height_pt), A4_PT);
        assert!(p.svg.starts_with("<svg"), "{}", t.name);
    }
}

#[test]
fn data_through_sys_inputs_renders_the_same_page_as_data_json() {
    for t in &TEMPLATES {
        let file = compile(&with_file(t));
        let input = compile(&CompileRequest {
            source: t.source.into(),
            inputs: BTreeMap::from([("data".into(), t.sample.into())]),
            ..CompileRequest::default()
        });
        assert!(input.ok, "{}: {:?}", t.name, input.diagnostics);
        assert_eq!(
            input.pages.iter().map(|p| &p.hash).collect::<Vec<_>>(),
            file.pages.iter().map(|p| &p.hash).collect::<Vec<_>>(),
            "{}",
            t.name
        );
    }
}

#[test]
fn paper_input_switches_to_us_letter() {
    for t in &TEMPLATES {
        let mut req = with_file(t);
        req.inputs.insert("paper".into(), "us-letter".into());
        let out = compile(&req);
        assert!(out.ok, "{}: {:?}", t.name, out.diagnostics);
        let p = &out.pages[0];
        assert_size(t.name, (p.width_pt, p.height_pt), LETTER_PT);
    }
}

#[test]
fn missing_data_is_a_located_error_naming_data_json() {
    for t in &TEMPLATES {
        let out = compile(&CompileRequest {
            source: t.source.into(),
            ..CompileRequest::default()
        });
        assert!(!out.ok, "{} compiled without data", t.name);
        let d = &out.diagnostics[0];
        assert!(d.message.contains("data.json"), "{}: {d:?}", t.name);
        assert!(d.file.is_none() && d.line > 0, "{}: {d:?}", t.name);
    }
}

#[test]
fn page_one_exports_as_png() {
    let dir = std::env::var_os("TYPST_PROOF_DIR").map(std::path::PathBuf::from);
    for t in &TEMPLATES {
        let pages = typeset::export(&with_file(t), ExportFormat::Png, 2.0)
            .unwrap_or_else(|e| panic!("{}: {e:#}", t.name));
        assert_eq!(pages.len(), 1, "{}", t.name);
        assert!(pages[0].starts_with(b"\x89PNG\r\n\x1a\n"), "{}", t.name);
        if let Some(dir) = &dir {
            let path = dir.join(format!("typst-proof-template-{}.png", t.name));
            std::fs::write(&path, &pages[0]).unwrap();
        }
    }
}

/// Every top-level ```typst example in the `typst` skill compiles as a themed chat block: a model
/// copying one copies something that renders.
#[test]
fn every_skill_example_compiles() {
    let skill = skill();
    let mut blocks = 0;
    let mut rest = skill.as_str();
    while let Some(start) = rest.find("\n```typst\n") {
        let body = &rest[start + "\n```typst\n".len()..];
        let end = body.find("\n```\n").expect("closed fence");
        let out = compile(&CompileRequest {
            source: body[..end].into(),
            layout: Layout::Inline,
            theme: Some(Theme::light()),
            ..CompileRequest::default()
        });
        assert!(out.ok, "{}\n{:?}", &body[..end], out.diagnostics);
        blocks += 1;
        rest = &body[end..];
    }
    assert_eq!(
        blocks, 4,
        "skill examples: math, themed table, document, deck"
    );
}
