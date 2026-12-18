//! OpenType / TrueType fonts and collections (`ttf otf ttc otc`), WOFF and WOFF2 (unwrapped by `wuff`), read
//! with `skrifa` / `read-fonts`: names, metrics, axes and instances, OpenType features and scripts, cmap
//! coverage, colour and bitmap tables (listed, not rendered), a glyph sheet with a specimen line.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{Value, json};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::{FileRef, FontRef, TableProvider};
use skrifa::string::StringId;
use skrifa::{GlyphId, MetadataProvider};

use crate::{arg_usize, clip, read_capped};

static INFO: FormatInfo = FormatInfo {
    id: "font",
    name: "Font (TrueType, OpenType, collections, WOFF, WOFF2)",
    family: "font",
    extensions: &["ttf", "otf", "ttc", "otc", "woff", "woff2"],
    used_for: "font files: names, licence, metrics, axes, OpenType features/scripts, cmap coverage; glyph lookups; glyph sheet + specimen render",
    ops: &[Op::Inspect, Op::Query, Op::Render],
    convert_to: &[],
};

/// Largest font file read.
const MAX_FILE: u64 = 64 * 1024 * 1024;
/// Largest decompressed WOFF/WOFF2 accepted (from the header's totalSfntSize).
const MAX_SFNT: u32 = 128 * 1024 * 1024;
/// Faces described per collection.
const MAX_FACES: u32 = 64;
/// Coalesced cmap ranges listed.
const MAX_RANGES: usize = 64;
/// Longest name string shown.
const NAME_TEXT: usize = 600;
/// Glyphs drawn on a sheet at most.
const MAX_SHEET: usize = 512;

pub(crate) struct Font;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wrapper {
    Sfnt,
    Collection,
    Woff,
    Woff2,
}

fn wrapper(head: &[u8]) -> Option<Wrapper> {
    let tag = head.get(..4)?;
    match tag {
        b"wOFF" => Some(Wrapper::Woff),
        b"wOF2" => Some(Wrapper::Woff2),
        b"ttcf" => Some(Wrapper::Collection),
        [0, 1, 0, 0] | b"OTTO" | b"true" | b"typ1" => {
            // numTables sane and the first table tag printable: 00 01 00 00 alone is too weak.
            let n = u16::from_be_bytes([*head.get(4)?, *head.get(5)?]);
            let first = head.get(12..16)?;
            ((1..=200).contains(&n) && first.iter().all(|b| (0x20..0x7f).contains(b)))
                .then_some(Wrapper::Sfnt)
        }
        _ => None,
    }
}

/// The font bytes as sfnt (WOFF/WOFF2 unwrapped), and the wrapper it came in.
fn load(path: &Path) -> Result<(Vec<u8>, Wrapper), FmtError> {
    let data = read_capped(path, MAX_FILE)?;
    let w = wrapper(&data)
        .ok_or_else(|| FmtError::Parse("not a TrueType/OpenType/WOFF font".into()))?;
    let sfnt = match w {
        Wrapper::Woff | Wrapper::Woff2 => {
            let total = data
                .get(16..20)
                .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
            if total > MAX_SFNT {
                return Err(FmtError::TooLarge(format!(
                    "WOFF declares a {total}-byte font (limit {MAX_SFNT})"
                )));
            }
            let r = if w == Wrapper::Woff {
                wuff::decompress_woff1(&data)
            } else {
                wuff::decompress_woff2(&data)
            };
            r.map_err(|e| FmtError::Parse(format!("woff: {e:?}")))?
        }
        _ => data,
    };
    Ok((sfnt, w))
}

fn faces(data: &[u8]) -> Result<Vec<FontRef<'_>>, FmtError> {
    let file = FileRef::new(data).map_err(|e| FmtError::Parse(format!("font: {e}")))?;
    let all: Vec<FontRef<'_>> = match file {
        FileRef::Font(f) => vec![f],
        FileRef::Collection(c) => (0..c.len().min(MAX_FACES))
            .filter_map(|i| c.get(i).ok())
            .collect(),
    };
    if all.is_empty() {
        return Err(FmtError::Parse(
            "font collection has no readable face".into(),
        ));
    }
    Ok(all)
}

fn face<'a>(data: &'a [u8], args: &Value) -> Result<FontRef<'a>, FmtError> {
    let i = arg_usize(args, "face", 0, MAX_FACES as usize);
    faces(data)?
        .into_iter()
        .nth(i)
        .ok_or_else(|| FmtError::Args(format!("no face {i} in this file")))
}

fn name(f: &FontRef<'_>, id: StringId) -> Option<String> {
    f.localized_strings(id)
        .english_or_first()
        .map(|s| clip(&s.to_string(), NAME_TEXT))
}

fn tag_str(t: skrifa::Tag) -> String {
    String::from_utf8_lossy(&t.to_be_bytes())
        .trim_end()
        .to_string()
}

fn has(f: &FontRef<'_>, tag: &[u8; 4]) -> bool {
    f.table_data(skrifa::Tag::new(tag)).is_some()
}

/// GSUB / GPOS feature tags and script tags.
fn layout(f: &FontRef<'_>) -> (Vec<String>, Vec<String>) {
    let mut feats = BTreeSet::new();
    let mut scripts = BTreeSet::new();
    if let Ok(t) = f.gsub() {
        if let Ok(l) = t.feature_list() {
            feats.extend(l.feature_records().iter().map(|r| tag_str(r.feature_tag())));
        }
        if let Ok(l) = t.script_list() {
            scripts.extend(l.script_records().iter().map(|r| tag_str(r.script_tag())));
        }
    }
    if let Ok(t) = f.gpos() {
        if let Ok(l) = t.feature_list() {
            feats.extend(l.feature_records().iter().map(|r| tag_str(r.feature_tag())));
        }
        if let Ok(l) = t.script_list() {
            scripts.extend(l.script_records().iter().map(|r| tag_str(r.script_tag())));
        }
    }
    (feats.into_iter().collect(), scripts.into_iter().collect())
}

/// Mapped codepoint count and coalesced `U+XXXX–U+YYYY` ranges (first `MAX_RANGES`).
fn coverage(f: &FontRef<'_>) -> (usize, Vec<String>, bool) {
    let mut n = 0usize;
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for (cp, _) in f.charmap().mappings() {
        n += 1;
        match ranges.last_mut() {
            Some((_, end)) if *end + 1 == cp => *end = cp,
            _ => ranges.push((cp, cp)),
        }
    }
    let more = ranges.len() > MAX_RANGES;
    let shown = ranges
        .iter()
        .take(MAX_RANGES)
        .map(|&(a, b)| {
            if a == b {
                format!("U+{a:04X}")
            } else {
                format!("U+{a:04X}-U+{b:04X}")
            }
        })
        .collect();
    (n, shown, more)
}

fn embedding(fs_type: u16) -> &'static str {
    match fs_type & 0x000f {
        0 => "installable",
        2 => "restricted (no embedding)",
        4 => "preview & print",
        8 => "editable",
        _ => "mixed bits",
    }
}

fn describe(f: &FontRef<'_>) -> Value {
    let m = f.metrics(Size::unscaled(), LocationRef::default());
    let a = f.attributes();
    let (features, scripts) = layout(f);
    let (mapped, ranges, more_ranges) = coverage(f);
    let outlines = if has(f, b"glyf") {
        "TrueType (glyf)"
    } else if has(f, b"CFF2") {
        "CFF2"
    } else if has(f, b"CFF ") {
        "CFF"
    } else {
        "none (bitmap/colour only)"
    };
    let colour: Vec<&str> = [
        (b"COLR", "COLR"),
        (b"CPAL", "CPAL"),
        (b"sbix", "sbix"),
        (b"CBDT", "CBDT"),
        (b"SVG ", "SVG"),
        (b"EBDT", "EBDT"),
    ]
    .into_iter()
    .filter(|(t, _)| has(f, t))
    .map(|(_, n)| n)
    .collect();
    let axes: Vec<Value> = f
        .axes()
        .iter()
        .map(|x| json!({"tag": tag_str(x.tag()), "min": x.min_value(), "default": x.default_value(), "max": x.max_value()}))
        .collect();
    let instances: Vec<Value> = f
        .named_instances()
        .iter()
        .take(64)
        .map(|i| {
            let coords: Vec<f32> = i.user_coords().collect();
            json!({"name": name(f, i.subfamily_name_id()), "coords": coords})
        })
        .collect();
    let tables: Vec<Value> = f
        .table_directory()
        .table_records()
        .iter()
        .map(|r| json!({"tag": tag_str(r.tag()), "bytes": r.length()}))
        .collect();
    let os2 = f.os2().ok();
    json!({
        "family": name(f, StringId::FAMILY_NAME),
        "subfamily": name(f, StringId::SUBFAMILY_NAME),
        "typographic_family": name(f, StringId::TYPOGRAPHIC_FAMILY_NAME),
        "full_name": name(f, StringId::FULL_NAME),
        "postscript_name": name(f, StringId::POSTSCRIPT_NAME),
        "version": name(f, StringId::VERSION_STRING),
        "designer": name(f, StringId::DESIGNER),
        "manufacturer": name(f, StringId::MANUFACTURER),
        "copyright": name(f, StringId::COPYRIGHT_NOTICE),
        "trademark": name(f, StringId::TRADEMARK),
        "license": name(f, StringId::LICENSE_DESCRIPTION),
        "license_url": name(f, StringId::LICENSE_URL),
        "weight": a.weight.value(),
        "style": format!("{:?}", a.style),
        "stretch": a.stretch.ratio(),
        "embedding": os2.as_ref().map(|o| embedding(o.fs_type())),
        "outlines": outlines,
        "units_per_em": m.units_per_em,
        "glyphs": m.glyph_count,
        "ascent": m.ascent,
        "descent": m.descent,
        "cap_height": m.cap_height,
        "x_height": m.x_height,
        "variable": !axes.is_empty(),
        "axes": axes,
        "named_instances": instances,
        "colour_tables": colour,
        "features": features,
        "scripts": scripts,
        "mapped_codepoints": mapped,
        "cmap_ranges": ranges,
        "cmap_ranges_truncated": more_ranges,
        "tables": tables,
    })
}

impl Format for Font {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        match wrapper(head) {
            Some(Wrapper::Woff | Wrapper::Woff2 | Wrapper::Collection) => 95,
            Some(Wrapper::Sfnt) => 80,
            None => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let face = json!({"type": "integer", "description": "Face index inside a .ttc/.otc collection (default 0)."});
        match op {
            Op::Query => json!({"type": "object", "properties": {
                "face": face,
                "what": {"type": "string", "enum": ["cmap", "glyph", "names", "features"], "description": "cmap: codepoint→glyph rows (from/to); glyph: one glyph's advance and SVG path (char or glyph); names: every name-table record; features: GSUB/GPOS feature and script tags."},
                "from": {"type": "string", "description": "cmap: first codepoint, e.g. \"U+0400\" or \"0x400\" (default 0)."},
                "to": {"type": "string", "description": "cmap: last codepoint (default U+10FFFF)."},
                "char": {"type": "string", "description": "glyph: the character to look up (first char of the string)."},
                "glyph": {"type": "integer", "description": "glyph: a glyph id instead of `char`."}
            }, "required": ["what"]}),
            Op::Render => json!({"type": "object", "properties": {
                "face": face,
                "chars": {"type": "string", "description": "Characters to draw on the sheet (default: the first `count` mapped codepoints)."},
                "count": {"type": "integer", "description": "Glyphs on the sheet when `chars` is not given (default 96, max 512)."},
                "text": {"type": "string", "description": "Specimen line drawn above the sheet (default a pangram). Unshaped: cmap + advances only."},
                "width": {"type": "integer", "description": "PNG width in pixels (default 1200)."}
            }}),
            _ => json!({"type": "object", "properties": {"face": face}}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let (data, w) = load(path)?;
        let all = faces(&data)?;
        let mut out = Vec::new();
        for f in &all {
            ctx.check_deadline()?;
            out.push(describe(f));
        }
        let container = match w {
            Wrapper::Sfnt => "sfnt",
            Wrapper::Collection => "collection",
            Wrapper::Woff => "woff",
            Wrapper::Woff2 => "woff2",
        };
        let total = match FileRef::new(&data) {
            Ok(FileRef::Collection(c)) => c.len(),
            _ => 1,
        };
        let summary = json!({"format": "font", "container": container, "sfnt_bytes": data.len(), "face_count": total, "faces": out});
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated: total > MAX_FACES,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (data, _) = load(path)?;
        let f = face(&data, args)?;
        let what = args.get("what").and_then(Value::as_str).unwrap_or("cmap");
        let mut truncated = false;
        let summary = match what {
            "cmap" => {
                let from = codepoint(args.get("from")).unwrap_or(0);
                let to = codepoint(args.get("to")).unwrap_or(0x10_FFFF);
                let mut rows = Vec::new();
                for (cp, gid) in f
                    .charmap()
                    .mappings()
                    .filter(|(cp, _)| (from..=to).contains(cp))
                {
                    if rows.len() >= ctx.max_rows {
                        truncated = true;
                        break;
                    }
                    let ch = char::from_u32(cp)
                        .filter(|c| !c.is_control())
                        .map(String::from);
                    rows.push(
                        json!({"cp": format!("U+{cp:04X}"), "char": ch, "glyph": gid.to_u32()}),
                    );
                }
                json!({"what": "cmap", "rows": rows})
            }
            "glyph" => {
                let (gid, cp) = match args
                    .get("char")
                    .and_then(Value::as_str)
                    .and_then(|s| s.chars().next())
                {
                    Some(c) => (
                        f.charmap()
                            .map(c)
                            .ok_or_else(|| FmtError::Args(format!("{c:?} is not mapped")))?,
                        Some(c as u32),
                    ),
                    None => {
                        let g = args
                            .get("glyph")
                            .and_then(Value::as_u64)
                            .ok_or_else(|| FmtError::Args("give `char` or `glyph`".into()))?;
                        (GlyphId::new(u32::try_from(g).unwrap_or(u32::MAX)), None)
                    }
                };
                let gm = f.glyph_metrics(Size::unscaled(), LocationRef::default());
                let mut pen = SvgPen::default();
                let outline = f.outline_glyphs().get(gid);
                if let Some(o) = &outline {
                    o.draw(
                        DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                        &mut pen,
                    )
                    .map_err(|e| FmtError::Parse(format!("glyph {}: {e}", gid.to_u32())))?;
                }
                let mut d = pen.d;
                truncated = ctx.cap_text(&mut d);
                let bounds = gm
                    .bounds(gid)
                    .map(|b| json!([b.x_min, b.y_min, b.x_max, b.y_max]));
                json!({"what": "glyph", "glyph": gid.to_u32(), "cp": cp.map(|c| format!("U+{c:04X}")),
                       "advance": gm.advance_width(gid), "bounds": bounds, "has_outline": outline.is_some(),
                       "units_per_em": f.head().map(|h| h.units_per_em()).ok(), "svg_path_font_units": d})
            }
            "names" => {
                let table = f
                    .name()
                    .map_err(|e| FmtError::Parse(format!("name table: {e}")))?;
                let mut rows = Vec::new();
                for r in table.name_record() {
                    if rows.len() >= ctx.max_rows {
                        truncated = true;
                        break;
                    }
                    let text = r
                        .string(table.string_data())
                        .map(|s| s.chars().collect::<String>())
                        .unwrap_or_default();
                    rows.push(json!({"id": r.name_id().to_u16(), "platform": r.platform_id(), "language": r.language_id(), "text": clip(&text, NAME_TEXT)}));
                }
                json!({"what": "names", "records": rows})
            }
            "features" => {
                let (features, scripts) = layout(&f);
                json!({"what": "features", "features": features, "scripts": scripts})
            }
            other => {
                return Err(FmtError::Args(format!(
                    "unknown `what` {other:?}; use cmap, glyph, names or features"
                )));
            }
        };
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (data, _) = load(path)?;
        let f = face(&data, args)?;
        let cmap = f.charmap();
        let glyphs: Vec<(char, GlyphId)> = match args.get("chars").and_then(Value::as_str) {
            Some(s) => s
                .chars()
                .filter_map(|c| cmap.map(c).map(|g| (c, g)))
                .take(MAX_SHEET)
                .collect(),
            None => {
                let n = arg_usize(args, "count", 96, MAX_SHEET);
                cmap.mappings()
                    .filter_map(|(cp, g)| {
                        char::from_u32(cp)
                            .filter(|c| !c.is_control() && !c.is_whitespace())
                            .map(|c| (c, g))
                    })
                    .take(n)
                    .collect()
            }
        };
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("The quick brown fox jumps over the lazy dog 0123456789");
        let width = arg_usize(args, "width", 1200, 4096).max(200) as u32;
        let svg = sheet(ctx, &f, &glyphs, text)?;
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("font");
        let svg_path = ctx.out_path(&format!("{stem}-glyphs"), "svg");
        std::fs::write(&svg_path, &svg)?;
        let png_path = ctx.out_path(&format!("{stem}-glyphs"), "png");
        formats::render::svg_to_png(&svg, &png_path, width)?;
        let summary = json!({"family": name(&f, StringId::FAMILY_NAME), "glyphs_drawn": glyphs.len(),
                             "note": "default instance; colour/bitmap glyphs are drawn from outlines only; specimen is unshaped"});
        Ok(OpResult {
            summary,
            outputs: vec![Output::file(png_path), Output::file(svg_path)],
            truncated: false,
        })
    }
}

/// `"U+0041"`, `"0x41"`, `"65"` or a number.
fn codepoint(v: Option<&Value>) -> Option<u32> {
    match v? {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => {
            let s = s.trim();
            let hex = s
                .strip_prefix("U+")
                .or_else(|| s.strip_prefix("u+"))
                .or_else(|| s.strip_prefix("0x"));
            match hex {
                Some(h) => u32::from_str_radix(h, 16).ok(),
                None => s.parse().ok(),
            }
        }
        _ => None,
    }
}

/// SVG path data in font units (y up).
#[derive(Default)]
struct SvgPen {
    d: String,
}

impl OutlinePen for SvgPen {
    fn move_to(&mut self, x: f32, y: f32) {
        let _ = write!(self.d, "M{x:.1} {y:.1}");
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let _ = write!(self.d, "L{x:.1} {y:.1}");
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let _ = write!(self.d, "Q{cx0:.1} {cy0:.1} {x:.1} {y:.1}");
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let _ = write!(self.d, "C{cx0:.1} {cy0:.1} {cx1:.1} {cy1:.1} {x:.1} {y:.1}");
    }
    fn close(&mut self) {
        self.d.push('Z');
    }
}

fn glyph_path(f: &FontRef<'_>, gid: GlyphId) -> String {
    let mut pen = SvgPen::default();
    if let Some(o) = f.outline_glyphs().get(gid) {
        let _ = o.draw(
            DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
            &mut pen,
        );
    }
    pen.d
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The glyph sheet: a specimen line, then a 12-column grid of glyph cells labelled with their codepoints.
fn sheet(
    ctx: &Ctx,
    f: &FontRef<'_>,
    glyphs: &[(char, GlyphId)],
    text: &str,
) -> Result<String, FmtError> {
    const COLS: usize = 12;
    const CELL: f32 = 72.0;
    const LABEL: f32 = 16.0;
    const W: f32 = COLS as f32 * CELL;
    let m = f.metrics(Size::unscaled(), LocationRef::default());
    let upem = f32::from(m.units_per_em.max(16));
    let gm = f.glyph_metrics(Size::unscaled(), LocationRef::default());
    let cmap = f.charmap();
    let title = esc(&name(f, StringId::FULL_NAME)
        .or_else(|| name(f, StringId::FAMILY_NAME))
        .unwrap_or_default());

    // Specimen: unshaped run, scaled to fit one line.
    let run: Vec<(GlyphId, f32)> = text
        .chars()
        .take(200)
        .filter_map(|c| cmap.map(c))
        .map(|g| (g, gm.advance_width(g).unwrap_or(upem / 2.0)))
        .collect();
    let run_units: f32 = run.iter().map(|(_, a)| a).sum::<f32>().max(1.0);
    let spec_scale = (40.0 / upem).min((W - 24.0) / run_units);
    let spec_base = 34.0 + m.ascent * spec_scale;
    let top = spec_base + (-m.descent).max(0.0) * spec_scale + 12.0;
    let rows = glyphs.len().div_ceil(COLS);
    let h = top + rows as f32 * (CELL + LABEL) + 8.0;

    let mut svg = String::new();
    let _ = write!(
        svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{h}" viewBox="0 0 {W} {h}"><rect width="100%" height="100%" fill="#fff"/><text x="12" y="18" font-family="sans-serif" font-size="12" fill="#555">{title}</text>"##
    );
    let mut x = 12.0;
    for (g, adv) in &run {
        let d = glyph_path(f, *g);
        if !d.is_empty() {
            let _ = write!(
                svg,
                r##"<path transform="translate({x:.2} {spec_base:.2}) scale({spec_scale:.5} {neg:.5})" d="{d}"/>"##,
                neg = -spec_scale
            );
        }
        x += adv * spec_scale;
    }
    let s = CELL * 0.62 / upem;
    for (i, (c, g)) in glyphs.iter().enumerate() {
        ctx.check_deadline()?;
        let cx = (i % COLS) as f32 * CELL;
        let cy = top + (i / COLS) as f32 * (CELL + LABEL);
        let adv = gm.advance_width(*g).unwrap_or(upem / 2.0);
        let gx = cx + (CELL - adv * s) / 2.0;
        let base = cy + CELL * 0.78;
        let _ = write!(
            svg,
            r##"<rect x="{cx}" y="{cy}" width="{CELL}" height="{tot}" fill="none" stroke="#ddd"/>"##,
            tot = CELL + LABEL
        );
        let d = glyph_path(f, *g);
        if !d.is_empty() {
            let _ = write!(
                svg,
                r##"<path transform="translate({gx:.2} {base:.2}) scale({s:.5} {neg:.5})" d="{d}"/>"##,
                neg = -s
            );
        }
        let _ = write!(
            svg,
            r##"<text x="{lx}" y="{ly}" font-family="sans-serif" font-size="9" fill="#888" text-anchor="middle">U+{cp:04X}</text>"##,
            lx = cx + CELL / 2.0,
            ly = cy + CELL + LABEL - 5.0,
            cp = *c as u32
        );
    }
    svg.push_str("</svg>");
    Ok(svg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn newsreader() -> std::path::PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../artifact/fonts");
        std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "ttf"))
            .expect("a .ttf in crates/artifact/fonts")
    }

    #[test]
    fn inspect_reads_names_and_features() {
        let p = newsreader();
        let head = formats::read_head(&p).unwrap();
        assert_eq!(Font.sniff(&p, &head), 80);
        let d = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(d.path(), Duration::from_secs(20)).unwrap();
        let r = Font.inspect(&ctx, &p, &json!({})).unwrap();
        let f = &r.summary["faces"][0];
        assert!(f["family"].as_str().unwrap().contains("Newsreader"), "{f}");
        assert!(f["glyphs"].as_u64().unwrap() > 100);
        assert!(f["mapped_codepoints"].as_u64().unwrap() > 90);
        assert!(f["cmap_ranges"][0].as_str().unwrap().starts_with("U+"));
        let q = Font
            .query(&ctx, &p, &json!({"what": "glyph", "char": "A"}))
            .unwrap();
        assert!(
            q.summary["svg_path_font_units"]
                .as_str()
                .unwrap()
                .starts_with('M')
        );
        assert!(q.summary["advance"].as_f64().unwrap() > 0.0);
        let q = Font
            .query(
                &ctx,
                &p,
                &json!({"what": "cmap", "from": "U+0041", "to": "U+0043"}),
            )
            .unwrap();
        assert_eq!(q.summary["rows"].as_array().unwrap().len(), 3);
        assert_eq!(q.summary["rows"][0]["char"], "A");
        let q = Font.query(&ctx, &p, &json!({"what": "names"})).unwrap();
        assert!(!q.summary["records"].as_array().unwrap().is_empty());
    }

    #[test]
    fn render_draws_a_sheet() {
        let p = newsreader();
        let d = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(d.path(), Duration::from_secs(20)).unwrap();
        let r = Font.render(&ctx, &p, &json!({"count": 24})).unwrap();
        assert_eq!(r.summary["glyphs_drawn"], 24);
        let png = std::fs::read(&r.outputs[0].path).unwrap();
        assert!(png.starts_with(b"\x89PNG") && png.len() > 5000);
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        let d = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(d.path(), Duration::from_secs(5)).unwrap();
        for bytes in [
            &b"wOF2\0\0\0\0garbage-garbage-garbage"[..],
            b"ttcf\0\x01\0\0\xff\xff\xff\xff",
            b"\0\x01\0\0\0\x05ab",
        ] {
            let p = d.path().join("x.ttf");
            std::fs::write(&p, bytes).unwrap();
            assert!(Font.inspect(&ctx, &p, &json!({})).is_err());
        }
    }

    fn be16(b: &[u8], o: usize) -> u16 {
        u16::from_be_bytes([b[o], b[o + 1]])
    }
    fn be32(b: &[u8], o: usize) -> u32 {
        u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
    }

    /// `sfnt` wrapped as WOFF 1.0 with every table stored uncompressed (allowed by the spec).
    fn woff1(sfnt: &[u8]) -> Vec<u8> {
        let n = usize::from(be16(sfnt, 4));
        let recs: Vec<[u32; 4]> = (0..n)
            .map(|i| [0, 4, 8, 12].map(|k| be32(sfnt, 12 + 16 * i + k)))
            .collect();
        let total_sfnt: u32 =
            12 + 16 * n as u32 + recs.iter().map(|r| r[3].next_multiple_of(4)).sum::<u32>();
        let mut off = 44 + 20 * n;
        let mut dir = Vec::new();
        let mut body = Vec::new();
        for [tag, sum, at, len] in &recs {
            for v in [*tag, off as u32, *len, *len, *sum] {
                dir.extend(v.to_be_bytes());
            }
            body.extend(&sfnt[*at as usize..(*at + *len) as usize]);
            body.resize(body.len().next_multiple_of(4), 0);
            off = 44 + 20 * n + body.len();
        }
        let mut out = Vec::new();
        out.extend(b"wOFF");
        out.extend(be32(sfnt, 0).to_be_bytes());
        out.extend(((44 + dir.len() + body.len()) as u32).to_be_bytes());
        out.extend((n as u16).to_be_bytes());
        out.extend([0u8; 2]);
        out.extend(total_sfnt.to_be_bytes());
        out.extend([0, 1, 0, 0]);
        out.extend([0u8; 20]);
        out.extend(dir);
        out.extend(body);
        out
    }

    /// A TrueType collection of `fonts` (each font's table offsets rebased).
    fn ttc(fonts: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(b"ttcf");
        out.extend([0, 1, 0, 0]);
        out.extend((fonts.len() as u32).to_be_bytes());
        let mut base = 12 + 4 * fonts.len();
        let mut bodies = Vec::new();
        for f in fonts {
            out.extend((base as u32).to_be_bytes());
            let mut f = f.clone();
            for i in 0..usize::from(be16(&f, 4)) {
                let o = 12 + 16 * i + 8;
                let v = be32(&f, o) + base as u32;
                f[o..o + 4].copy_from_slice(&v.to_be_bytes());
            }
            f.resize(f.len().next_multiple_of(4), 0);
            base += f.len();
            bodies.push(f);
        }
        for b in bodies {
            out.extend(b);
        }
        out
    }

    #[test]
    fn woff_and_collections_unwrap() {
        let p = newsreader();
        let sfnt = std::fs::read(&p).unwrap();
        let italic = std::fs::read(p.with_file_name("Newsreader-Italic.ttf")).unwrap();
        let d = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(d.path().join("out"), Duration::from_secs(20)).unwrap();
        let w = d.path().join("n.woff");
        std::fs::write(&w, woff1(&sfnt)).unwrap();
        assert_eq!(Font.sniff(&w, &formats::read_head(&w).unwrap()), 95);
        let r = Font.inspect(&ctx, &w, &json!({})).unwrap();
        assert_eq!(r.summary["container"], "woff");
        assert!(r.summary["sfnt_bytes"].as_u64().unwrap() as usize >= sfnt.len() / 2);
        assert!(
            r.summary["faces"][0]["family"]
                .as_str()
                .unwrap()
                .contains("Newsreader")
        );
        let c = d.path().join("n.ttc");
        std::fs::write(&c, ttc(&[sfnt, italic])).unwrap();
        let r = Font.inspect(&ctx, &c, &json!({})).unwrap();
        assert_eq!(r.summary["face_count"], 2);
        assert_eq!(r.summary["faces"][1]["style"], "Italic");
        let q = Font
            .query(&ctx, &c, &json!({"face": 1, "what": "glyph", "char": "g"}))
            .unwrap();
        assert!(q.summary["has_outline"].as_bool().unwrap());
    }
}
