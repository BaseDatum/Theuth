//! Windows metafiles: EMF (MS-EMF, with EMF+ comments) and WMF (MS-WMF) through `emf-core` / its re-exported
//! `wmf-core`: inspect the header and records, render to SVG (and PNG through `formats::render`).

use crate::{arg_usize, guarded, stem};
use emf_core::parser::RecordType as EmrType;
use emf_core::wmf_core::parser::RecordType as WmfType;
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// Enhanced metafile (.emf).
pub struct Emf;
/// Windows metafile (.wmf).
pub struct Wmf;

static EMF_INFO: FormatInfo = FormatInfo {
    id: "emf",
    name: "Enhanced Metafile (.emf)",
    family: "office",
    extensions: &["emf"],
    used_for: "Windows vector pictures (Office clip art, pasted charts): header bounds, record counts; render to SVG/PNG",
    ops: &[Op::Inspect, Op::Render, Op::Convert],
    convert_to: &["svg", "png"],
};

static WMF_INFO: FormatInfo = FormatInfo {
    id: "wmf",
    name: "Windows Metafile (.wmf)",
    family: "office",
    extensions: &["wmf"],
    used_for: "Legacy Windows vector pictures (Office clip art): header bounds, record counts; render to SVG/PNG",
    ops: &[Op::Inspect, Op::Render, Op::Convert],
    convert_to: &["svg", "png"],
};

/// EMR records emf-core 0.1.2's SVG player skips ("not implemented"), so their drawing is missing from the SVG.
const EMR_UNSUPPORTED: &[&str] = &[
    "EMR_ANGLEARC",
    "EMR_ARC",
    "EMR_ARCTO",
    "EMR_CHORD",
    "EMR_COLORCORRECTPALETTE",
    "EMR_COLORMATCHTOTARGETW",
    "EMR_CREATECOLORSPACE",
    "EMR_CREATECOLORSPACEW",
    "EMR_CREATEPALETTE",
    "EMR_DELETECOLORSPACE",
    "EMR_DRAWESCAPE",
    "EMR_EXCLUDECLIPRECT",
    "EMR_EXTESCAPE",
    "EMR_EXTFLOODFILL",
    "EMR_EXTSELECTCLIPRGN",
    "EMR_EXTTEXTOUTA",
    "EMR_FILLRGN",
    "EMR_FRAMERGN",
    "EMR_GLSBOUNDEDRECORD",
    "EMR_GLSRECORD",
    "EMR_GRADIENTFILL",
    "EMR_INTERSECTCLIPRECT",
    "EMR_INVERTRGN",
    "EMR_MASKBLT",
    "EMR_NAMEDESCAPE",
    "EMR_OFFSETCLIPRGN",
    "EMR_PAINTRGN",
    "EMR_PIE",
    "EMR_PLGBLT",
    "EMR_POLYDRAW",
    "EMR_POLYDRAW16",
    "EMR_POLYPOLYGON",
    "EMR_POLYTEXTOUTA",
    "EMR_POLYTEXTOUTW",
    "EMR_REALIZEPALETTE",
    "EMR_RESIZEPALETTE",
    "EMR_ROUNDRECT",
    "EMR_SELECTCLIPPATH",
    "EMR_SELECTPALETTE",
    "EMR_SETCOLORSPACE",
    "EMR_SETDIBITSTODEVICE",
    "EMR_SETICMPROFILEA",
    "EMR_SETICMPROFILEW",
    "EMR_SETMETARGN",
    "EMR_SETPALETTEENTRIES",
    "EMR_SETPIXELV",
    "EMR_SMALLTEXTOUT",
    "EMR_STRETCHBLT",
    "EMR_TRANSPARENTBLT",
    "EMR_WIDENPATH",
];

/// WMF records wmf-core 0.1.3's SVG player skips.
const WMF_UNSUPPORTED: &[&str] = &["META_SETRELABS"];

/// Placeable WMF key (`0x9AC6CDD7`, little-endian).
const WMF_PLACEABLE: [u8; 4] = [0xD7, 0xCD, 0xC6, 0x9A];
/// Largest file read (metafiles are small; this bounds a hostile one).
const MAX_BYTES: u64 = 256 << 20;
/// Default PNG width.
const DEFAULT_WIDTH: usize = 1200;

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn i32_at(b: &[u8], o: usize) -> Option<i32> {
    u32_at(b, o).map(|v| v as i32)
}
fn i16_at(b: &[u8], o: usize) -> Option<i16> {
    u16_at(b, o).map(|v| v as i16)
}

fn is_emf(head: &[u8]) -> bool {
    u32_at(head, 0) == Some(1) && head.get(40..44) == Some(b" EMF")
}

/// A placeable WMF, or a standard one (type 1 memory / 2 disk, header size 9 words).
fn is_wmf(head: &[u8]) -> bool {
    head.starts_with(&WMF_PLACEABLE)
        || (matches!(u16_at(head, 0), Some(1 | 2))
            && u16_at(head, 2) == Some(9)
            && matches!(u16_at(head, 4), Some(0x0100 | 0x0300)))
}

fn read(path: &Path) -> Result<Vec<u8>, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; metafiles over {MAX_BYTES} bytes are refused"
        )));
    }
    Ok(std::fs::read(path)?)
}

fn rect(b: &[u8], o: usize) -> Value {
    match (
        i32_at(b, o),
        i32_at(b, o + 4),
        i32_at(b, o + 8),
        i32_at(b, o + 12),
    ) {
        (Some(l), Some(t), Some(r), Some(bt)) => {
            json!({"left": l, "top": t, "right": r, "bottom": bt})
        }
        _ => Value::Null,
    }
}

/// EMF header and record census.
fn inspect_emf(ctx: &Ctx, b: &[u8]) -> Result<Value, FmtError> {
    if !is_emf(b) {
        return Err(FmtError::Parse(
            "not an EMF: no EMR_HEADER with the ` EMF` signature".into(),
        ));
    }
    let header_size = u32_at(b, 4).unwrap_or(0) as usize;
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut unsupported: BTreeMap<String, u64> = BTreeMap::new();
    let mut emf_plus = false;
    let mut total = 0u64;
    let mut off = 0usize;
    let mut ended = false;
    while off + 8 <= b.len() {
        ctx.check_deadline()?;
        let (Some(ty), Some(size)) = (u32_at(b, off), u32_at(b, off + 4)) else {
            break;
        };
        let size = size as usize;
        if size < 8 || !size.is_multiple_of(4) || off + size > b.len() {
            return Err(FmtError::Parse(format!(
                "EMF record at byte {off} has a bad size {size}"
            )));
        }
        total += 1;
        let name = EmrType::from_repr(ty)
            .map_or_else(|| format!("unknown 0x{ty:08X}"), |t| format!("{t:?}"));
        // EMR_COMMENT carrying EMF+ records: CommentIdentifier "EMF+" (0x2B464D45) after the DataSize field.
        if ty == 0x46 && u32_at(b, off + 12) == Some(0x2B46_4D45) {
            emf_plus = true;
        }
        if EMR_UNSUPPORTED.contains(&name.as_str()) || name.starts_with("unknown") {
            *unsupported.entry(name.clone()).or_default() += 1;
        }
        *counts.entry(name).or_default() += 1;
        off += size;
        if ty == 0x0E {
            ended = true;
            break;
        }
    }
    let desc_len = u32_at(b, 60).unwrap_or(0) as usize;
    let desc_off = u32_at(b, 64).unwrap_or(0) as usize;
    let description = if desc_len > 0 && header_size >= 88 {
        b.get(desc_off..desc_off.saturating_add(desc_len.saturating_mul(2)))
            .map(|d| {
                let u: Vec<u16> = d
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect();
                String::from_utf16_lossy(&u)
                    .trim_end_matches('\0')
                    .replace('\0', " | ")
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    if !ended {
        return Err(FmtError::Parse(format!(
            "EMF is truncated: no EMR_EOF after {total} records"
        )));
    }
    Ok(json!({
        "kind": "emf",
        "bounds_px": rect(b, 8),
        "frame_0_01mm": rect(b, 24),
        "version": u32_at(b, 44).map(|v| format!("0x{v:08X}")),
        "bytes": u32_at(b, 48),
        "records_declared": u32_at(b, 52),
        "handles": u16_at(b, 56),
        "palette_entries": u32_at(b, 68),
        "device_px": [i32_at(b, 72), i32_at(b, 76)],
        "device_mm": [i32_at(b, 80), i32_at(b, 84)],
        "description": description,
        "records": total,
        "eof_seen": ended,
        "emf_plus": emf_plus,
        "record_types": counts,
        "unsupported_records": unsupported,
    }))
}

/// WMF header and record census.
fn inspect_wmf(ctx: &Ctx, b: &[u8]) -> Result<Value, FmtError> {
    if !is_wmf(b) {
        return Err(FmtError::Parse(
            "not a WMF: no placeable key and no META_HEADER".into(),
        ));
    }
    let placeable = b.starts_with(&WMF_PLACEABLE);
    let (bounds, inch, h) = if placeable {
        let bb = match (i16_at(b, 6), i16_at(b, 8), i16_at(b, 10), i16_at(b, 12)) {
            (Some(l), Some(t), Some(r), Some(bt)) => {
                json!({"left": l, "top": t, "right": r, "bottom": bt})
            }
            _ => Value::Null,
        };
        (bb, u16_at(b, 14), 22)
    } else {
        (Value::Null, None, 0)
    };
    let header_words = u16_at(b, h + 2).unwrap_or(9) as usize;
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut unsupported: BTreeMap<String, u64> = BTreeMap::new();
    let mut total = 0u64;
    let mut off = h + header_words * 2;
    let mut ended = false;
    while off + 6 <= b.len() {
        ctx.check_deadline()?;
        let (Some(words), Some(func)) = (u32_at(b, off), u16_at(b, off + 4)) else {
            break;
        };
        let size = (words as usize).saturating_mul(2);
        if size < 6 || off + size > b.len() {
            return Err(FmtError::Parse(format!(
                "WMF record at byte {off} has a bad size {size}"
            )));
        }
        total += 1;
        let name = WmfType::from_repr(func)
            .map_or_else(|| format!("unknown 0x{func:04X}"), |t| format!("{t:?}"));
        if WMF_UNSUPPORTED.contains(&name.as_str()) || name.starts_with("unknown") {
            *unsupported.entry(name.clone()).or_default() += 1;
        }
        *counts.entry(name).or_default() += 1;
        off += size;
        if func == 0 {
            ended = true;
            break;
        }
    }
    if !ended {
        return Err(FmtError::Parse(format!(
            "WMF is truncated: no META_EOF after {total} records"
        )));
    }
    Ok(json!({
        "kind": "wmf",
        "placeable": placeable,
        "bounds_logical": bounds,
        "units_per_inch": inch,
        "type": u16_at(b, h).map(|t| if t == 2 { "disk" } else { "memory" }),
        "version": u16_at(b, h + 4).map(|v| format!("0x{v:04X}")),
        "size_words": u32_at(b, h + 6),
        "objects": u16_at(b, h + 10),
        "max_record_words": u32_at(b, h + 12),
        "records": total,
        "eof_seen": ended,
        "record_types": counts,
        "unsupported_records": unsupported,
    }))
}

/// The metafile as SVG text.
fn to_svg(b: &[u8]) -> Result<String, FmtError> {
    let svg = guarded("metafile", || {
        emf_core::converter::convert_to_svg(b)
            .map_err(|e| FmtError::Parse(format!("metafile: {e}")))
    })?;
    String::from_utf8(svg).map_err(|_| FmtError::Parse("metafile: SVG output is not UTF-8".into()))
}

/// Write the SVG and/or PNG for `want` ("svg", "png", or both for render).
fn draw(
    ctx: &Ctx,
    path: &Path,
    b: &[u8],
    args: &Value,
    svg: bool,
    png: bool,
) -> Result<OpResult, FmtError> {
    let text = to_svg(b)?;
    let st = stem(path);
    let width = arg_usize(args, "width")?
        .unwrap_or(DEFAULT_WIDTH)
        .clamp(16, 8192) as u32;
    let mut outputs = Vec::new();
    let mut summary = json!({"svg_bytes": text.len()});
    if svg {
        let p = ctx.out_path(&st, "svg");
        std::fs::write(&p, &text)?;
        summary["svg"] = json!(p.display().to_string());
        outputs.push(Output::file(&p));
    }
    if png {
        let p = ctx.out_path(&st, "png");
        formats::render::svg_to_png(&text, &p, width)?;
        summary["png"] = json!(p.display().to_string());
        summary["width"] = json!(width);
        outputs.push(Output::file(&p));
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated: false,
    })
}

fn render_schema() -> Value {
    json!({"type": "object", "properties": {
        "width": {"type": "integer", "minimum": 16, "maximum": 8192, "description": "PNG width in pixels (default 1200)"}}})
}

fn convert_common(
    ctx: &Ctx,
    path: &Path,
    to: &str,
    args: &Value,
    b: &[u8],
) -> Result<OpResult, FmtError> {
    match to
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "svg" => draw(ctx, path, b, args, true, false),
        "png" => draw(ctx, path, b, args, false, true),
        other => Err(FmtError::Unsupported(format!(
            "metafiles convert to svg, png; not `{other}`"
        ))),
    }
}

impl Format for Emf {
    fn info(&self) -> &'static FormatInfo {
        &EMF_INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if is_emf(head) { 95 } else { 0 }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Render | Op::Convert => render_schema(),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let b = read(path)?;
        Ok(OpResult {
            summary: inspect_emf(ctx, &b)?,
            outputs: vec![],
            truncated: false,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let b = read(path)?;
        if !is_emf(&b) {
            return Err(FmtError::Parse("not an EMF".into()));
        }
        draw(ctx, path, &b, args, true, true)
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let b = read(path)?;
        if !is_emf(&b) {
            return Err(FmtError::Parse("not an EMF".into()));
        }
        convert_common(ctx, path, to, args, &b)
    }
}

impl Format for Wmf {
    fn info(&self) -> &'static FormatInfo {
        &WMF_INFO
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        if head.starts_with(&WMF_PLACEABLE) {
            95
        } else if is_wmf(head) {
            40
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Render | Op::Convert => render_schema(),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let b = read(path)?;
        Ok(OpResult {
            summary: inspect_wmf(ctx, &b)?,
            outputs: vec![],
            truncated: false,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let b = read(path)?;
        if !is_wmf(&b) {
            return Err(FmtError::Parse("not a WMF".into()));
        }
        draw(ctx, path, &b, args, true, true)
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let b = read(path)?;
        if !is_wmf(&b) {
            return Err(FmtError::Parse("not a WMF".into()));
        }
        convert_common(ctx, path, to, args, &b)
    }
}
