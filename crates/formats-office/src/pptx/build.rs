//! Create a deck without a template: ppt-rs's generator (default theme), then package-level touches (slide size,
//! document properties, content type for .potx/.ppsx).

use ppt_rs::{
    BulletPoint, ChartBuilder, ChartSeries, ChartType, Image, Shape, ShapeType, SlideContent,
    SlideLayout, Table, create_pptx_with_content,
};

use formats::FmtError;

use super::pkg::{self, Pkg};
use super::slides::SlideSpec;

/// 4:3 slide size ppt-rs writes.
pub const W43: u64 = 9_144_000;
/// 16:9 width.
pub const W169: u64 = 12_192_000;
/// Height of both.
pub const H: u64 = 6_858_000;

fn chart_type(kind: &str, warn: &mut Vec<String>) -> ChartType {
    match kind.to_ascii_lowercase().as_str() {
        "column" | "col" => ChartType::Bar,
        "bar" => ChartType::BarHorizontal,
        "line" => ChartType::Line,
        "pie" => ChartType::Pie,
        "doughnut" => ChartType::Doughnut,
        "area" => ChartType::Area,
        "stacked_column" => ChartType::BarStacked,
        other => {
            warn.push(format!(
                "chart type `{other}` unknown; column used (column, bar, line, pie, doughnut, area)"
            ));
            ChartType::Bar
        }
    }
}

fn with_bullets(mut c: SlideContent, items: &[(u32, String)]) -> SlideContent {
    for (lvl, t) in items {
        c.content.push(t.clone());
        c.bullets.push(BulletPoint::new(t).with_level(*lvl));
    }
    c
}

/// Build the ppt-rs slide for one spec.
fn slide(spec: &SlideSpec, idx: usize, warn: &mut Vec<String>) -> Result<SlideContent, FmtError> {
    let at = format!("slides[{idx}]");
    let title = spec.title.clone().unwrap_or_default();
    let mut c = SlideContent::new(&title);
    let kind = spec.layout.to_ascii_lowercase();
    if !spec.placeholders.is_empty() {
        warn.push(format!(
            "{at}: `placeholders` needs a template; written as bullets"
        ));
    }
    let mut body: Vec<(u32, String)> = spec.bullets.clone();
    for (k, v) in &spec.placeholders {
        if k.eq_ignore_ascii_case("title") {
            if let Some((_, t)) = v.first() {
                c.title = t.clone();
            }
        } else {
            body.extend(v.iter().cloned());
        }
    }
    let content_box = (457_200u32, 1_600_200u32, 8_229_600u32, 4_525_963u32);
    match kind.as_str() {
        "title" | "section" => {
            c = c.layout(if kind == "title" {
                SlideLayout::CenteredTitle
            } else {
                SlideLayout::SectionHeader
            });
            // These ppt-rs layouts carry no body: the subtitle and any text go in a text box under the title.
            let mut lines: Vec<String> = spec.subtitle.iter().cloned().collect();
            lines.extend(body.into_iter().map(|b| b.1));
            if !lines.is_empty() {
                c = c.add_shape(
                    Shape::new(
                        ShapeType::Rectangle,
                        1_371_600,
                        3_886_200,
                        6_400_800,
                        1_143_000,
                    )
                    .with_text(&lines.join("\n")),
                );
            }
        }
        "blank" => c = c.layout(SlideLayout::Blank),
        "two_column" => {
            let n = spec.left.len().max(spec.right.len());
            let pad = |v: &[(u32, String)]| {
                let mut v = v.to_vec();
                v.resize(n, (0, String::new()));
                v
            };
            let mut items = pad(&spec.left);
            items.extend(pad(&spec.right));
            c = with_bullets(c.layout(SlideLayout::TwoColumn), &items);
        }
        "image" | "chart" | "title_only" => c = c.layout(SlideLayout::TitleOnly),
        // ppt-rs renders tables only on its title-and-content layout.
        "table" => c = with_bullets(c.layout(SlideLayout::TitleAndContent), &body),
        "bullets" | "content" | "" => {
            c = with_bullets(c.layout(SlideLayout::TitleAndContent), &body)
        }
        other => {
            warn.push(format!(
                "{at}: layout `{other}` is a template layout name; without a template `bullets` is used"
            ));
            c = with_bullets(c.layout(SlideLayout::TitleAndContent), &body);
        }
    }
    if let Some(sub) = &spec.subtitle
        && kind != "title"
        && kind != "section"
    {
        c = with_bullets(c, &[(0, sub.clone())]);
    }
    if let Some(path) = &spec.image {
        match std::fs::read(path) {
            Ok(bytes) => {
                let fmt = match super::slides::image_kind(&bytes) {
                    Some(("png", _)) => "PNG",
                    Some(("jpeg", _)) => "JPEG",
                    Some(("gif", _)) => "GIF",
                    _ => {
                        warn.push(format!(
                            "{at}: image {} is not PNG/JPEG/GIF; skipped",
                            path.display()
                        ));
                        ""
                    }
                };
                if !fmt.is_empty() {
                    let (iw, ih) = match Image::from_path(path) {
                        Ok(i) => (i.width.max(1) as u64, i.height.max(1) as u64),
                        Err(_) => (4, 3),
                    };
                    let (bx, by, bw, bh) = (
                        content_box.0 as u64,
                        content_box.1 as u64,
                        content_box.2 as u64,
                        content_box.3 as u64,
                    );
                    let (mut cx, mut cy) = (bw, bw * ih / iw);
                    if cy > bh {
                        cy = bh;
                        cx = bh * iw / ih;
                    }
                    let img = Image::from_bytes(bytes, cx as u32, cy as u32, fmt)
                        .position((bx + (bw - cx) / 2) as u32, (by + (bh - cy) / 2) as u32);
                    c = c.add_image(img);
                }
            }
            Err(e) => warn.push(format!("{at}: image {}: {e}; skipped", path.display())),
        }
    }
    if let Some(rows) = &spec.table {
        if rows.is_empty() {
            warn.push(format!("{at}: empty table skipped"));
        } else {
            let ncols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
            let data: Vec<Vec<&str>> = rows
                .iter()
                .map(|r| {
                    (0..ncols)
                        .map(|i| r.get(i).map(String::as_str).unwrap_or(""))
                        .collect()
                })
                .collect();
            let w = content_box.2 / ncols as u32;
            c = c.table(Table::from_data(
                data,
                vec![w; ncols],
                content_box.0,
                content_box.1,
            ));
        }
    }
    if let Some(ch) = &spec.chart {
        let mut b = ChartBuilder::new(
            ch.title.as_deref().unwrap_or(&title),
            chart_type(&ch.kind, warn),
        )
        .categories(ch.categories.iter().map(String::as_str).collect())
        .position(content_box.0, content_box.1)
        .size(content_box.2, content_box.3);
        for (name, vals) in &ch.series {
            b = b.add_series(ChartSeries::new(name, vals.clone()));
        }
        let chart = b
            .build()
            .map_err(|e| FmtError::Args(format!("{at}.chart: {e}")))?;
        c = c.add_chart(chart);
    }
    if let Some(n) = &spec.notes {
        c = c.notes(n);
    }
    Ok(c)
}

/// Create the deck bytes with ppt-rs.
pub fn create(
    title: &str,
    specs: &[SlideSpec],
    wide: bool,
    author: Option<&str>,
    ext: &str,
    warn: &mut Vec<String>,
) -> Result<Vec<u8>, FmtError> {
    let mut contents = Vec::with_capacity(specs.len());
    for (i, s) in specs.iter().enumerate() {
        contents.push(slide(s, i, warn)?);
    }
    let bytes = create_pptx_with_content(title, contents)
        .map_err(|e| FmtError::Other(format!("ppt-rs: {e}")))?;
    let mut p = Pkg::open(bytes)?;
    if wide {
        widen(&mut p)?;
    }
    set_properties(
        &mut p,
        Some(title).filter(|t| !t.is_empty()),
        Some(author.unwrap_or("theuth")),
    )?;
    p.set_main_content_type(ext);
    p.finish()
}

/// Make a 4:3 ppt-rs deck 16:9: set `sldSz` and stretch shape x positions/widths by 4/3 on the master, layouts and
/// slides (pictures keep their aspect and are centred on the stretched box).
fn widen(p: &mut Pkg) -> Result<(), FmtError> {
    let pres = p.read_str("ppt/presentation.xml")?;
    let pres = pres.replace(
        &format!("<p:sldSz cx=\"{W43}\" cy=\"{H}\" type=\"screen4x3\"/>"),
        &format!("<p:sldSz cx=\"{W169}\" cy=\"{H}\"/>"),
    );
    p.write("ppt/presentation.xml", pres);
    for name in p.part_names() {
        let scale = (name.starts_with("ppt/slides/")
            || name.starts_with("ppt/slideLayouts/")
            || name.starts_with("ppt/slideMasters/"))
            && name.ends_with(".xml")
            && !name.contains("/_rels/");
        if !scale {
            continue;
        }
        let xml = p.read_str(&name)?;
        p.write(&name, stretch(&xml));
    }
    Ok(())
}

fn stretch(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len() + 64);
    let mut i = 0;
    let mut in_pic = 0i32;
    let mut pic_dx: Option<u64> = None;
    let num = |tag: &str, a: &str| pkg::attr(tag, a).and_then(|v| v.parse::<u64>().ok());
    while let Some(off) = xml[i..].find('<') {
        let s = i + off;
        out.push_str(&xml[i..s]);
        let Some(e) = xml[s..].find('>').map(|e| e + s + 1) else {
            i = s;
            break;
        };
        let tag = &xml[s..e];
        i = e;
        if tag.starts_with("<p:pic>") || tag.starts_with("<p:pic ") {
            in_pic += 1;
        } else if tag.starts_with("</p:pic>") {
            in_pic -= 1;
        }
        if tag.starts_with("<a:off ") {
            if let Some(x) = num(tag, "x") {
                // Pictures: keep width, centre in the stretched box (needs its cx: looked up from the next ext).
                let nx = if in_pic > 0 {
                    let cx = pkg::elements(&xml[e..], "ext")
                        .first()
                        .and_then(|t| num(t, "cx"))
                        .unwrap_or(0);
                    pic_dx = Some(cx);
                    x * 4 / 3 + (cx * 4 / 3 - cx) / 2
                } else {
                    x * 4 / 3
                };
                out.push_str(&tag.replacen(&format!(" x=\"{x}\""), &format!(" x=\"{nx}\""), 1));
                continue;
            }
        } else if (tag.starts_with("<a:chOff ") || tag.starts_with("<a:chExt "))
            && let Some((k, v)) = num(tag, "x")
                .map(|v| ("x", v))
                .or_else(|| num(tag, "cx").map(|v| ("cx", v)))
        {
            // Group child space scales with the group.
            out.push_str(&tag.replacen(
                &format!(" {k}=\"{v}\""),
                &format!(" {k}=\"{}\"", v * 4 / 3),
                1,
            ));
            continue;
        } else if tag.starts_with("<a:ext ")
            && let Some(cx) = num(tag, "cx")
        {
            if in_pic > 0 && pic_dx.take().is_some() {
                out.push_str(tag);
            } else {
                out.push_str(&tag.replacen(
                    &format!(" cx=\"{cx}\""),
                    &format!(" cx=\"{}\"", cx * 4 / 3),
                    1,
                ));
            }
            continue;
        }
        out.push_str(tag);
    }
    out.push_str(&xml[i..]);
    out
}

/// Set `dc:title` / `dc:creator` in docProps/core.xml (only elements that exist or can be added).
pub fn set_properties(
    p: &mut Pkg,
    title: Option<&str>,
    author: Option<&str>,
) -> Result<(), FmtError> {
    let Some(mut core) = p.try_str("docProps/core.xml") else {
        return Ok(());
    };
    for (q, v) in [("dc:title", title), ("dc:creator", author)] {
        let Some(v) = v else { continue };
        let el = format!("<{q}>{}</{q}>", pkg::xml_escape(v));
        core = match pkg::section_span(&core, q) {
            Some((a, b)) => format!("{}{}{}", &core[..a], el, &core[b..]),
            None => match core.rfind("</cp:coreProperties>") {
                Some(pos) => format!("{}{}{}", &core[..pos], el, &core[pos..]),
                None => core,
            },
        };
    }
    p.write("docProps/core.xml", core);
    Ok(())
}
