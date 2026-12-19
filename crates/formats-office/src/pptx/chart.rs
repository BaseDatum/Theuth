//! Native chart parts for decks created without a template.
//!
//! ppt-rs 0.2.39 writes the slide's graphic frame and wires `ppt/charts/chartN.xml` to an embedded
//! workbook, but its chart XML is not DrawingML: the axes sit inside the plot element, every data
//! point has `idx="0"`, categories live in the axis, and a stray character precedes `<c:crossAx>`.
//! PowerPoint and LibreOffice refuse the whole deck. [`apply`] replaces each chart part, and the
//! fixed reference workbook ppt-rs embeds, with ones written here from the slide spec.

use rust_xlsxwriter::Workbook;

use formats::FmtError;

use super::pkg::{self, Pkg};
use super::slides::{ChartSpec, SlideSpec};
use crate::xlsx::a1::col_name;

const REL_CHART: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart";
const REL_PACKAGE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/package";
/// The embedded workbook's sheet; the part's formulas point into it.
const SHEET: &str = "Sheet1";
const CAT_AX: u32 = 500_000_001;
const VAL_AX: u32 = 500_000_002;

/// The chart kinds `create` offers (schema enum in `mod.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Column,
    Bar,
    Line,
    Pie,
    Doughnut,
    Area,
    StackedColumn,
}

impl Kind {
    /// Parse the spec's `type`; unknown names fall back to column with a warning.
    pub fn parse(kind: &str, warn: &mut Vec<String>) -> Kind {
        match kind.to_ascii_lowercase().as_str() {
            "column" | "col" => Kind::Column,
            "bar" => Kind::Bar,
            "line" => Kind::Line,
            "pie" => Kind::Pie,
            "doughnut" => Kind::Doughnut,
            "area" => Kind::Area,
            "stacked_column" => Kind::StackedColumn,
            other => {
                warn.push(format!(
                    "chart type `{other}` unknown; column used (column, bar, line, pie, doughnut, area, stacked_column)"
                ));
                Kind::Column
            }
        }
    }

    fn has_axes(self) -> bool {
        !matches!(self, Kind::Pie | Kind::Doughnut)
    }
}

/// Replace the chart part and embedded workbook of every slide in `specs` that has a chart.
/// Slide `i` of the package is `specs[i]` (ppt-rs writes one slide per spec, in order).
pub fn apply(p: &mut Pkg, specs: &[SlideSpec], warn: &mut Vec<String>) -> Result<(), FmtError> {
    let slides = p.slides()?;
    for (i, spec) in specs.iter().enumerate() {
        let Some(ch) = &spec.chart else { continue };
        let at = format!("slides[{i}].chart");
        let slide = &slides
            .get(i)
            .ok_or_else(|| FmtError::Other(format!("{at}: slide {} missing", i + 1)))?
            .2;
        let part = p
            .rel_target(slide, REL_CHART)
            .ok_or_else(|| FmtError::Other(format!("{at}: {slide} has no chart part")))?;
        let Some(data) = p
            .rels(&part)
            .into_iter()
            .find(|r| r.typ == REL_PACKAGE && !r.external)
        else {
            return Err(FmtError::Other(format!(
                "{at}: {part} has no embedded workbook"
            )));
        };
        let book = pkg::resolve(&part, &data.target);
        let kind = Kind::parse(&ch.kind, warn);
        if kind == Kind::Pie && ch.series.len() > 1 {
            warn.push(format!(
                "{at}: a pie shows one series; only `{}` is drawn",
                ch.series[0].0
            ));
        }
        let title = ch
            .title
            .as_deref()
            .or(spec.title.as_deref())
            .unwrap_or_default();
        p.write(&part, chart_xml(title, kind, ch, &data.id));
        p.write(&book, workbook(ch)?);
    }
    Ok(())
}

/// The data sheet behind a chart: categories in A2.., series names in row 1 from B.
fn workbook(ch: &ChartSpec) -> Result<Vec<u8>, FmtError> {
    let xerr = |e: rust_xlsxwriter::XlsxError| FmtError::Other(format!("chart workbook: {e}"));
    let mut wb = Workbook::new();
    let ws = wb.add_worksheet();
    ws.set_name(SHEET).map_err(xerr)?;
    for (r, c) in ch.categories.iter().enumerate() {
        ws.write_string(r as u32 + 1, 0, c).map_err(xerr)?;
    }
    for (s, (name, vals)) in ch.series.iter().enumerate() {
        let col = s as u16 + 1;
        ws.write_string(0, col, name).map_err(xerr)?;
        for (r, v) in vals.iter().enumerate() {
            ws.write_number(r as u32 + 1, col, *v).map_err(xerr)?;
        }
    }
    wb.save_to_buffer().map_err(xerr)
}

/// `ppt/charts/chartN.xml` for `ch` (CT_ChartSpace, ECMA-376 Part 1 §21.2); `data_rid` is the
/// part's relationship to its embedded workbook.
fn chart_xml(title: &str, kind: Kind, ch: &ChartSpec, data_rid: &str) -> String {
    let series: &[(String, Vec<f64>)] = if kind == Kind::Pie {
        &ch.series[..ch.series.len().min(1)]
    } else {
        &ch.series
    };
    let mut x = String::with_capacity(4096);
    x.push_str(concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        "\n",
        r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
        r#"<c:date1904 val="0"/><c:lang val="en-US"/><c:roundedCorners val="0"/><c:chart>"#
    ));
    if !title.is_empty() {
        x.push_str(&format!(
            r#"<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:pPr><a:defRPr sz="1800" b="0"/></a:pPr><a:r><a:rPr lang="en-US" sz="1800" b="0"/><a:t>{}</a:t></a:r></a:p></c:rich></c:tx><c:overlay val="0"/></c:title>"#,
            pkg::xml_escape(title)
        ));
    }
    x.push_str(&format!(
        r#"<c:autoTitleDeleted val="{}"/><c:plotArea><c:layout/>"#,
        u8::from(title.is_empty())
    ));
    let (open, head, tail) = match kind {
        Kind::Column | Kind::Bar | Kind::StackedColumn => {
            let dir = if kind == Kind::Bar { "bar" } else { "col" };
            let (grouping, overlap) = if kind == Kind::StackedColumn {
                ("stacked", r#"<c:overlap val="100"/>"#)
            } else {
                ("clustered", "")
            };
            (
                "barChart",
                format!(
                    r#"<c:barDir val="{dir}"/><c:grouping val="{grouping}"/><c:varyColors val="0"/>"#
                ),
                format!(r#"<c:gapWidth val="150"/>{overlap}"#),
            )
        }
        Kind::Line => (
            "lineChart",
            r#"<c:grouping val="standard"/><c:varyColors val="0"/>"#.to_string(),
            r#"<c:marker val="1"/>"#.to_string(),
        ),
        Kind::Area => (
            "areaChart",
            r#"<c:grouping val="standard"/><c:varyColors val="0"/>"#.to_string(),
            String::new(),
        ),
        Kind::Pie => (
            "pieChart",
            r#"<c:varyColors val="1"/>"#.to_string(),
            r#"<c:firstSliceAng val="0"/>"#.to_string(),
        ),
        Kind::Doughnut => (
            "doughnutChart",
            r#"<c:varyColors val="1"/>"#.to_string(),
            r#"<c:firstSliceAng val="0"/><c:holeSize val="50"/>"#.to_string(),
        ),
    };
    x.push_str(&format!("<c:{open}>{head}"));
    let n = ch.categories.len();
    let cats = format!("{SHEET}!$A$2:$A${}", n + 1);
    for (i, (name, vals)) in series.iter().enumerate() {
        let col = col_name(i as u32 + 1);
        x.push_str(&format!(
            r#"<c:ser><c:idx val="{i}"/><c:order val="{i}"/><c:tx><c:strRef><c:f>{SHEET}!${col}$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>{}</c:v></c:pt></c:strCache></c:strRef></c:tx>"#,
            pkg::xml_escape(name)
        ));
        match kind {
            Kind::Column | Kind::Bar | Kind::StackedColumn => {
                x.push_str(r#"<c:invertIfNegative val="0"/>"#)
            }
            Kind::Line => x.push_str(r#"<c:marker><c:symbol val="circle"/></c:marker>"#),
            _ => {}
        }
        x.push_str(&format!(
            r#"<c:cat><c:strRef><c:f>{cats}</c:f><c:strCache><c:ptCount val="{n}"/>"#
        ));
        for (j, c) in ch.categories.iter().enumerate() {
            x.push_str(&format!(
                r#"<c:pt idx="{j}"><c:v>{}</c:v></c:pt>"#,
                pkg::xml_escape(c)
            ));
        }
        x.push_str(&format!(
            r#"</c:strCache></c:strRef></c:cat><c:val><c:numRef><c:f>{SHEET}!${col}$2:${col}${}</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="{}"/>"#,
            vals.len() + 1,
            vals.len()
        ));
        for (j, v) in vals.iter().enumerate() {
            x.push_str(&format!(r#"<c:pt idx="{j}"><c:v>{v}</c:v></c:pt>"#));
        }
        x.push_str("</c:numCache></c:numRef></c:val>");
        if kind == Kind::Line {
            x.push_str(r#"<c:smooth val="0"/>"#);
        }
        x.push_str("</c:ser>");
    }
    x.push_str(&tail);
    if kind.has_axes() {
        x.push_str(&format!(
            r#"<c:axId val="{CAT_AX}"/><c:axId val="{VAL_AX}"/>"#
        ));
    }
    x.push_str(&format!("</c:{open}>"));
    if kind.has_axes() {
        let (cat_pos, val_pos) = if kind == Kind::Bar {
            ("l", "b")
        } else {
            ("b", "l")
        };
        let between = if kind == Kind::Area {
            "midCat"
        } else {
            "between"
        };
        x.push_str(&format!(
            concat!(
                r#"<c:catAx><c:axId val="{cat}"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/>"#,
                r#"<c:axPos val="{cat_pos}"/><c:numFmt formatCode="General" sourceLinked="1"/><c:majorTickMark val="out"/>"#,
                r#"<c:minorTickMark val="none"/><c:tickLblPos val="nextTo"/><c:crossAx val="{val}"/><c:crosses val="autoZero"/>"#,
                r#"<c:auto val="1"/><c:lblAlgn val="ctr"/><c:lblOffset val="100"/><c:noMultiLvlLbl val="0"/></c:catAx>"#,
                r#"<c:valAx><c:axId val="{val}"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/>"#,
                r#"<c:axPos val="{val_pos}"/><c:majorGridlines/><c:numFmt formatCode="General" sourceLinked="1"/>"#,
                r#"<c:majorTickMark val="out"/><c:minorTickMark val="none"/><c:tickLblPos val="nextTo"/><c:crossAx val="{cat}"/>"#,
                r#"<c:crosses val="autoZero"/><c:crossBetween val="{between}"/></c:valAx>"#
            ),
            cat = CAT_AX,
            val = VAL_AX,
            cat_pos = cat_pos,
            val_pos = val_pos,
            between = between,
        ));
    }
    x.push_str(&format!(
        concat!(
            r#"</c:plotArea><c:legend><c:legendPos val="r"/><c:overlay val="0"/></c:legend>"#,
            r#"<c:plotVisOnly val="1"/><c:dispBlanksAs val="gap"/></c:chart>"#,
            r#"<c:externalData r:id="{}"><c:autoUpdate val="0"/></c:externalData></c:chartSpace>"#
        ),
        pkg::xml_escape(data_rid)
    ));
    x
}
