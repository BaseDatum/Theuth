//! Gerber and Excellon `Format`s: layer inspection, single-layer and composite (fab-coloured) board renders, SVG/PNG
//! conversion, and set-vs-set diffs by rendered pixel difference plus aperture/drill table comparison.

use crate::excellon::{self, Drill};
use crate::gerber::{self, aperture_signature, Layer, Obj, Seg};
use crate::kicad_pcb::BBox;
use crate::{
    arg_bool, arg_list, arg_str, arg_u32, f, file_stem, r4, read_text, write_csv, write_svg_png,
};
use formats::{Ctx, FmtError, FormatInfo, Op, OpResult, Output};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub struct GerberFormat;
pub struct ExcellonFormat;

static GERBER: FormatInfo = FormatInfo {
    id: "gerber",
    name: "Gerber RS-274X (X2/X3)",
    family: "electronics",
    extensions: &["gbr", "ger", "gtl", "gbl", "gts", "gbs", "gto", "gbo", "gtp", "gbp", "gko", "gm1", "gml", "gm", "g1", "g2", "g3", "g4", "gl2", "gl3", "gp1", "gp2", "pho", "art"],
    used_for: "PCB fabrication layers: layer function, units, apertures, extent; single-layer or composite board render with drills; set-vs-set visual diff",
    ops: &[Op::Inspect, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["svg", "png"],
};

static EXCELLON: FormatInfo = FormatInfo {
    id: "excellon",
    name: "Excellon NC drill",
    family: "electronics",
    extensions: &["drl", "xln", "exc", "drd", "txt", "nc"],
    used_for: "PCB drill files: tool table, hole and slot counts, plated/non-plated, extent; hole map render; hole list CSV; diff",
    ops: &[Op::Inspect, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["svg", "png", "csv"],
};

// ---------------------------------------------------------------------------------------------------------------
// Layer sets

pub(crate) struct LayerFile {
    pub path: PathBuf,
    pub key: String,
    pub gerber: Option<Layer>,
    pub drill: Option<Drill>,
}

impl LayerFile {
    fn name(&self) -> String {
        self.path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string()
    }
    fn bbox(&self) -> BBox {
        match (&self.gerber, &self.drill) {
            (Some(g), _) => g.bbox,
            (_, Some(d)) => d.bbox,
            _ => BBox::empty(),
        }
    }
}

fn is_gerber_text(head: &str) -> bool {
    head.contains("%FS") || head.contains("%MO") || (head.contains("G04") && head.contains("%AD"))
}

/// Layer key from the X2 file function, else the file name.
fn classify(
    path: &Path,
    attrs: Option<&BTreeMap<String, String>>,
    drill: Option<&Drill>,
) -> String {
    if let Some(d) = drill {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();
        return match d.plated {
            Some(false) => "drill_npth".into(),
            Some(true) => "drill_pth".into(),
            None if name.contains("npth")
                || name.contains("non-plated")
                || name.contains("nonplated") =>
            {
                "drill_npth".into()
            }
            None if name.contains("pth") || name.contains("plated") => "drill_pth".into(),
            None => "drill".into(),
        };
    }
    if let Some(ff) = attrs.and_then(|a| a.get("FileFunction")) {
        let p: Vec<&str> = ff.split(',').collect();
        let side = |s: Option<&&str>| match s.copied() {
            Some("Top") => "top",
            Some("Bot") => "bottom",
            _ => "top",
        };
        match p.first().copied() {
            Some("Copper") => {
                return match p.get(2).copied() {
                    Some("Top") => "copper_top".into(),
                    Some("Bot") => "copper_bottom".into(),
                    _ => format!(
                        "copper_in{}",
                        p.get(1)
                            .and_then(|l| l.trim_start_matches('L').parse::<u32>().ok())
                            .map(|n| n.saturating_sub(1))
                            .unwrap_or(1)
                    ),
                }
            }
            Some("Soldermask") => return format!("mask_{}", side(p.get(1))),
            Some("Legend") => return format!("silk_{}", side(p.get(1))),
            Some("Paste") => return format!("paste_{}", side(p.get(1))),
            Some("Profile") => return "outline".into(),
            Some("Plated") => return "drill_pth".into(),
            Some("NonPlated") => return "drill_npth".into(),
            _ => {}
        }
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    let ext = formats::ext_of(path);
    let by_ext = match ext.as_str() {
        "gtl" => Some("copper_top"),
        "gbl" => Some("copper_bottom"),
        "gts" => Some("mask_top"),
        "gbs" => Some("mask_bottom"),
        "gto" => Some("silk_top"),
        "gbo" => Some("silk_bottom"),
        "gtp" => Some("paste_top"),
        "gbp" => Some("paste_bottom"),
        "gko" | "gm1" | "gml" | "gm" => Some("outline"),
        "g1" | "gl2" | "g2" => Some("copper_in1"),
        "g3" | "gl3" => Some("copper_in2"),
        _ => None,
    };
    if let Some(k) = by_ext {
        return k.into();
    }
    let n = name.replace(['-', '.', ' '], "_");
    let has = |s: &[&str]| s.iter().any(|x| n.contains(x));
    if has(&["edge_cuts", "edgecuts", "outline", "profile", "board_edge"]) {
        "outline".into()
    } else if has(&["f_cu", "cutop", "top_copper", "copper_top", "toplayer"]) {
        "copper_top".into()
    } else if has(&[
        "b_cu",
        "cubottom",
        "bottom_copper",
        "copper_bottom",
        "bottomlayer",
    ]) {
        "copper_bottom".into()
    } else if let Some(i) = n.find("in").filter(|_| n.contains("_cu")) {
        let digits: String = n[i + 2..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        format!("copper_in{}", digits.parse::<u32>().unwrap_or(1))
    } else if has(&["f_mask", "masktop", "top_mask", "soldermask_top"]) {
        "mask_top".into()
    } else if has(&["b_mask", "maskbottom", "bottom_mask", "soldermask_bottom"]) {
        "mask_bottom".into()
    } else if has(&[
        "f_silk",
        "silktop",
        "top_silk",
        "silkscreen_top",
        "legend_top",
    ]) {
        "silk_top".into()
    } else if has(&[
        "b_silk",
        "silkbottom",
        "bottom_silk",
        "silkscreen_bottom",
        "legend_bottom",
    ]) {
        "silk_bottom".into()
    } else if has(&["f_paste", "pastetop", "top_paste"]) {
        "paste_top".into()
    } else if has(&["b_paste", "pastebottom", "bottom_paste"]) {
        "paste_bottom".into()
    } else {
        format!("other_{}", file_stem(path).to_lowercase())
    }
}

pub(crate) fn load_file(path: &Path, ctx: &Ctx) -> Result<LayerFile, FmtError> {
    let src = read_text(path)?;
    let head: String = src.chars().take(8192).collect();
    if is_gerber_text(&head) {
        let g = gerber::parse(&src, ctx.deadline)?;
        let key = classify(path, Some(&g.attrs), None);
        Ok(LayerFile {
            path: path.to_path_buf(),
            key,
            gerber: Some(g),
            drill: None,
        })
    } else if excellon::looks_like(&head) {
        let d = excellon::parse(&src)?;
        let key = classify(path, None, Some(&d));
        Ok(LayerFile {
            path: path.to_path_buf(),
            key,
            gerber: None,
            drill: Some(d),
        })
    } else {
        Err(FmtError::Parse(format!(
            "{} is neither a Gerber nor an Excellon file",
            path.display()
        )))
    }
}

/// All layer files of a set: a directory, or `path` plus `args.files`, or `path` plus its siblings when `composite`.
fn load_set(
    ctx: &Ctx,
    path: &Path,
    args: &Value,
    siblings: bool,
) -> Result<Vec<LayerFile>, FmtError> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let dir_of = |p: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(p)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    };
    if path.is_dir() {
        paths = dir_of(path);
    } else {
        paths.push(path.to_path_buf());
        if let Some(extra) = arg_list(args, "files") {
            let base = path.parent().unwrap_or(Path::new("."));
            for e in extra {
                let p = PathBuf::from(&e);
                paths.push(if p.is_absolute() || p.exists() {
                    p
                } else {
                    base.join(p)
                });
            }
        } else if siblings {
            if let Some(dir) = path.parent() {
                paths.extend(dir_of(dir).into_iter().filter(|p| p != path));
            }
        }
    }
    let mut out = Vec::new();
    for p in paths {
        ctx.check_deadline()?;
        let ext = formats::ext_of(&p);
        if matches!(
            ext.as_str(),
            "pdf"
                | "png"
                | "svg"
                | "zip"
                | "gbrjob"
                | "json"
                | "md"
                | "csv"
                | "pos"
                | "kicad_pcb"
                | "kicad_sch"
                | "kicad_pro"
        ) {
            continue;
        }
        match load_file(&p, ctx) {
            Ok(l) => out.push(l),
            Err(FmtError::Timeout) => return Err(FmtError::Timeout),
            Err(_) if path.is_dir() || siblings => {}
            Err(e) => return Err(e),
        }
    }
    if out.is_empty() {
        return Err(FmtError::Parse(format!(
            "no Gerber or Excellon files found at {}",
            path.display()
        )));
    }
    Ok(out)
}

fn set_bbox(set: &[LayerFile]) -> BBox {
    let mut bb = BBox::empty();
    if let Some(o) = set.iter().find(|l| l.key == "outline") {
        bb.union(&o.bbox());
    }
    if !bb.valid() {
        for l in set {
            bb.union(&l.bbox());
        }
    }
    if !bb.valid() {
        bb.add((0.0, 0.0));
        bb.add((10.0, 10.0));
    }
    bb
}

// ---------------------------------------------------------------------------------------------------------------
// SVG

fn single_color(key: &str) -> &'static str {
    match key {
        "copper_top" => "#C83434",
        "copper_bottom" => "#4D7FC4",
        k if k.starts_with("copper_in") => "#7FC87F",
        "mask_top" => "#D864FF",
        "mask_bottom" => "#02FFEE",
        "silk_top" => "#F2EDA1",
        "silk_bottom" => "#E8B2A7",
        "paste_top" | "paste_bottom" => "#B5A69A",
        "outline" => "#D0D2CD",
        k if k.starts_with("drill") => "#E8E8E8",
        _ => "#A0A0A0",
    }
}

const PAGE: &str = "#1E1E1E";

struct Svg {
    defs: String,
    body: String,
    ids: usize,
    frame: BBox,
    prefix: usize,
}

impl Svg {
    fn new(frame: BBox) -> Self {
        Self {
            defs: String::new(),
            body: String::new(),
            ids: 0,
            frame,
            prefix: 0,
        }
    }
    /// A layer's body in `color` (defs collected).
    fn layer(&mut self, l: &LayerFile, color: &str) -> String {
        self.prefix += 1;
        let p = format!("L{}_", self.prefix);
        if let Some(g) = &l.gerber {
            let (d, b) = g.svg(color, &p, &mut self.ids, &self.frame);
            self.defs.push_str(&d);
            b
        } else if let Some(d) = &l.drill {
            drill_svg(d, color)
        } else {
            String::new()
        }
    }
    fn finish(self, bottom: bool, marks: &[BBox]) -> String {
        let fr = self.frame;
        let m = (fr.w().max(fr.h()) * 0.04).max(0.5);
        let (x0, x1, y0, y1) = (fr.min.0 - m, fr.max.0 + m, fr.min.1 - m, fr.max.1 + m);
        let (w, h) = (x1 - x0, y1 - y0);
        // Gerber Y is up: flip; bottom view also mirrors X.
        let t = if bottom {
            format!("translate({} 0) scale(-1 -1)", f(x0 + x1))
        } else {
            "scale(1 -1)".to_string()
        };
        let mut o = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{} {} {} {}" width="{}mm" height="{}mm"><defs>{}</defs><rect x="{}" y="{}" width="{}" height="{}" fill="{PAGE}"/><g transform="{t}">{}"#,
            f(x0),
            f(-y1),
            f(w),
            f(h),
            f(w),
            f(h),
            self.defs,
            f(x0),
            f(-y1),
            f(w),
            f(h),
            self.body
        );
        let sw = (w.max(h) / 400.0).max(0.03);
        for b in marks {
            let pad = sw * 4.0;
            let _ = write!(
                o,
                r##"<rect x="{}" y="{}" width="{}" height="{}" fill="none" stroke="#FF3030" stroke-width="{}"/>"##,
                f(b.min.0 - pad),
                f(b.min.1 - pad),
                f(b.w() + 2.0 * pad),
                f(b.h() + 2.0 * pad),
                f(sw)
            );
        }
        o.push_str("</g></svg>");
        o
    }
}

fn drill_svg(d: &Drill, color: &str) -> String {
    let mut o = format!(r#"<g fill="{color}">"#);
    for (t, x, y) in &d.holes {
        let _ = write!(
            o,
            r#"<circle cx="{}" cy="{}" r="{}"/>"#,
            f(*x),
            f(*y),
            f((d.diameter(*t) / 2.0).max(0.05))
        );
    }
    o.push_str("</g>");
    for (t, a, b) in &d.slots {
        let _ = write!(
            o,
            r#"<path d="M {} {} L {} {}" stroke="{color}" stroke-width="{}" stroke-linecap="round" fill="none"/>"#,
            f(a.0),
            f(a.1),
            f(b.0),
            f(b.1),
            f(d.diameter(*t).max(0.1))
        );
    }
    o
}

/// Closed loops of the outline layer as an even-odd path, or None.
fn outline_path(l: &Layer) -> Option<String> {
    let mut segs: Vec<((f64, f64), Seg)> = l
        .objects
        .iter()
        .filter_map(|(_, o)| {
            if let Obj::Draw { from, seg, .. } = o {
                Some((*from, seg.clone()))
            } else {
                None
            }
        })
        .collect();
    if segs.is_empty() {
        return None;
    }
    let close = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 0.02 && (a.1 - b.1).abs() < 0.02;
    let mut d = String::new();
    let mut loops = 0;
    while let Some((start, first)) = segs.pop() {
        let mut path = format!(
            "M {} {} {}",
            f(start.0),
            f(start.1),
            gerber::seg_path(start, &first)
        );
        let mut cur = first.to;
        let mut ok = close(cur, start);
        while !ok {
            let Some(i) = segs
                .iter()
                .position(|(a, s)| close(*a, cur) || close(s.to, cur))
            else {
                break;
            };
            let (a, s) = segs.swap_remove(i);
            let (from, seg) = if close(a, cur) {
                (a, s)
            } else {
                (
                    s.to,
                    Seg {
                        to: a,
                        arc: s.arc.map(|(c, cw)| (c, !cw)),
                    },
                )
            };
            path.push(' ');
            path.push_str(&gerber::seg_path(from, &seg));
            cur = seg.to;
            ok = close(cur, start);
        }
        if ok {
            d.push_str(&path);
            d.push_str(" Z ");
            loops += 1;
        }
    }
    (loops > 0).then_some(d)
}

/// Fab-style composite of one side.
fn composite_svg(
    set: &[LayerFile],
    bottom: bool,
    frame: BBox,
    marks: &[BBox],
) -> (String, Vec<String>) {
    let side = if bottom { "bottom" } else { "top" };
    let find = |k: &str| set.iter().find(|l| l.key == k);
    let mut used = Vec::new();
    let mut s = Svg::new(frame);
    const MASK: &str = "#0F5A32";
    const CU_UNDER: &str = "#3C8F55";
    const SUBSTRATE: &str = "#A08C5B";
    const GOLD: &str = "#D9B44A";
    const SILK: &str = "#F5F5F5";
    // Board body.
    let outline = find("outline");
    let board_d = outline
        .and_then(|o| o.gerber.as_ref())
        .and_then(outline_path);
    let mut body = String::new();
    match &board_d {
        Some(d) => {
            let _ = write!(body, r#"<path d="{d}" fill="{MASK}" fill-rule="evenodd"/>"#);
        }
        None => {
            let _ = write!(
                body,
                r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{MASK}"/>"#,
                f(frame.min.0),
                f(frame.min.1),
                f(frame.w()),
                f(frame.h())
            );
        }
    }
    let cu = find(&format!("copper_{side}"));
    let mask = find(&format!("mask_{side}"));
    if let Some(c) = cu {
        used.push(c.name());
        body.push_str(&s.layer(c, if mask.is_some() { CU_UNDER } else { GOLD }));
    }
    if let Some(m) = mask {
        used.push(m.name());
        body.push_str(&s.layer(m, SUBSTRATE));
        if let Some(c) = cu {
            let white = s.layer(c, "white");
            s.ids += 1;
            let id = format!("cu{}", s.ids);
            let (x, y, w, h) = (
                frame.min.0 - 10.0,
                frame.min.1 - 10.0,
                frame.w() + 20.0,
                frame.h() + 20.0,
            );
            let _ = write!(
                s.defs,
                r#"<mask id="{id}" maskUnits="userSpaceOnUse" x="{}" y="{}" width="{}" height="{}">{white}</mask>"#,
                f(x),
                f(y),
                f(w),
                f(h)
            );
            let gold = s.layer(m, GOLD);
            let _ = write!(body, r#"<g mask="url(#{id})">{gold}</g>"#);
        }
    }
    if let Some(sk) = find(&format!("silk_{side}")) {
        used.push(sk.name());
        body.push_str(&s.layer(sk, SILK));
    }
    for d in set.iter().filter(|l| l.drill.is_some()) {
        used.push(d.name());
        body.push_str(&s.layer(d, PAGE));
    }
    if let Some(o) = outline {
        used.push(o.name());
        body.push_str(&s.layer(o, "#E6E6E6"));
    }
    s.body = body;
    (s.finish(bottom, marks), used)
}

fn single_svg(l: &LayerFile, frame: BBox, marks: &[BBox], color: Option<&str>) -> String {
    let mut s = Svg::new(frame);
    let b = s.layer(l, color.unwrap_or_else(|| single_color(&l.key)));
    s.body = b;
    s.finish(false, marks)
}

// ---------------------------------------------------------------------------------------------------------------
// Rasters for pixel diff

fn raster(svg: &str, width: u32) -> Result<Pixmap, FmtError> {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default())
        .map_err(|e| FmtError::Other(format!("svg: {e}")))?;
    let size = tree.size();
    let scale = width as f32 / size.width().max(1e-3);
    let h = ((size.height() * scale).ceil() as u32).clamp(1, 16384);
    let mut pm = Pixmap::new(width, h).ok_or_else(|| FmtError::TooLarge(format!("{width}x{h}")))?;
    resvg::render(&tree, Transform::from_scale(scale, scale), &mut pm.as_mut());
    Ok(pm)
}

struct PixDiff {
    added: usize,
    removed: usize,
    on_a: usize,
    on_b: usize,
    /// Changed regions in board mm.
    regions: Vec<BBox>,
    mask: Vec<u8>, // 0 none, 1 both on, 2 removed, 3 added
    w: u32,
    h: u32,
}

fn pixel_diff(a: &Pixmap, b: &Pixmap, frame: BBox) -> PixDiff {
    let (w, h) = (a.width().min(b.width()), a.height().min(b.height()));
    let mut mask = vec![0u8; (w * h) as usize];
    let (mut added, mut removed, mut on_a, mut on_b) = (0, 0, 0, 0);
    let (da, db) = (a.data(), b.data());
    for y in 0..h {
        for x in 0..w {
            let ia = ((y * a.width() + x) * 4) as usize;
            let ib = ((y * b.width() + x) * 4) as usize;
            let pa = da[ia] > 127;
            let pb = db[ib] > 127;
            let i = (y * w + x) as usize;
            on_a += pa as usize;
            on_b += pb as usize;
            mask[i] = match (pa, pb) {
                (true, true) => 1,
                (true, false) => {
                    removed += 1;
                    2
                }
                (false, true) => {
                    added += 1;
                    3
                }
                _ => 0,
            };
        }
    }
    // Changed cells → connected components → boxes.
    const CELL: u32 = 8;
    let (cw, ch) = (w.div_ceil(CELL), h.div_ceil(CELL));
    let mut cells = vec![false; (cw * ch) as usize];
    for y in 0..h {
        for x in 0..w {
            if mask[(y * w + x) as usize] >= 2 {
                cells[((y / CELL) * cw + x / CELL) as usize] = true;
            }
        }
    }
    let mut seen = vec![false; cells.len()];
    let mut boxes: Vec<(u32, u32, u32, u32)> = Vec::new();
    for start in 0..cells.len() {
        if !cells[start] || seen[start] {
            continue;
        }
        let mut stack = vec![start];
        seen[start] = true;
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        while let Some(c) = stack.pop() {
            let (cx, cy) = (c as u32 % cw, c as u32 / cw);
            x0 = x0.min(cx);
            y0 = y0.min(cy);
            x1 = x1.max(cx);
            y1 = y1.max(cy);
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let (nx, ny) = (cx as i32 + dx, cy as i32 + dy);
                    if nx < 0 || ny < 0 || nx >= cw as i32 || ny >= ch as i32 {
                        continue;
                    }
                    let n = (ny as u32 * cw + nx as u32) as usize;
                    if cells[n] && !seen[n] {
                        seen[n] = true;
                        stack.push(n);
                    }
                }
            }
        }
        boxes.push((
            x0 * CELL,
            y0 * CELL,
            ((x1 + 1) * CELL).min(w),
            ((y1 + 1) * CELL).min(h),
        ));
    }
    boxes.sort_by_key(|b| std::cmp::Reverse((b.2 - b.0) * (b.3 - b.1)));
    // Pixel → mm (top view: x right, y down from the frame's top).
    let fr = frame;
    let m = (fr.w().max(fr.h()) * 0.04).max(0.5);
    let (x0, y1) = (fr.min.0 - m, fr.max.1 + m);
    let mm_per_px = (fr.w() + 2.0 * m) / w as f64;
    let regions = boxes
        .iter()
        .map(|&(a, b, c, d)| BBox {
            min: (x0 + a as f64 * mm_per_px, y1 - d as f64 * mm_per_px),
            max: (x0 + c as f64 * mm_per_px, y1 - b as f64 * mm_per_px),
        })
        .collect();
    PixDiff {
        added,
        removed,
        on_a,
        on_b,
        regions,
        mask,
        w,
        h,
    }
}

fn overlay_png(diffs: &[&PixDiff], out: &Path) -> Result<(), FmtError> {
    let Some(first) = diffs.first() else {
        return Ok(());
    };
    let (w, h) = (first.w, first.h);
    let mut pm = Pixmap::new(w, h).ok_or_else(|| FmtError::TooLarge("overlay".into()))?;
    let data = pm.data_mut();
    for i in 0..(w * h) as usize {
        let mut px = [20u8, 20, 20, 255];
        for d in diffs {
            match d.mask.get(i) {
                Some(1) if px == [20, 20, 20, 255] => px = [85, 85, 85, 255],
                Some(2) => px = [235, 60, 60, 255],
                Some(3) => px = [60, 210, 90, 255],
                _ => {}
            }
        }
        data[i * 4..i * 4 + 4].copy_from_slice(&px);
    }
    let png = pm
        .encode_png()
        .map_err(|e| FmtError::Other(format!("png: {e}")))?;
    std::fs::write(out, png)?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Summaries

fn gerber_summary(l: &LayerFile, ctx: &Ctx) -> (Value, bool) {
    let g = l.gerber.as_ref().expect("gerber layer");
    let mut aps: Vec<Value> = g
        .apertures
        .values()
        .map(|a| {
            let (fl, dr) = g.usage.get(&a.code).copied().unwrap_or((0, 0));
            json!({"d": format!("D{}", a.code), "template": a.template, "params": a.params, "function": a.function, "flashes": fl, "draws": dr, "size_mm": r4(a.radius * 2.0)})
        })
        .collect();
    let truncated = aps.len() > ctx.max_rows;
    aps.truncate(ctx.max_rows);
    let bb = g.bbox;
    let side = if l.key.ends_with("top") {
        "top"
    } else if l.key.ends_with("bottom") {
        "bottom"
    } else if l.key.starts_with("copper_in") {
        "inner"
    } else {
        "n/a"
    };
    (
        json!({
            "file": l.name(),
            "layer": l.key,
            "side": side,
            "file_function": g.attrs.get("FileFunction"),
            "polarity": g.attrs.get("FilePolarity").cloned().unwrap_or_else(|| "Positive".into()),
            "generation_software": g.attrs.get("GenerationSoftware"),
            "creation_date": g.attrs.get("CreationDate"),
            "units": g.units,
            "coordinate_format": g.format,
            "extent_mm": if bb.valid() { json!({"min": [r4(bb.min.0), r4(bb.min.1)], "max": [r4(bb.max.0), r4(bb.max.1)], "width": r4(bb.w()), "height": r4(bb.h())}) } else { Value::Null },
            "counts": {"apertures": g.apertures.len(), "macros": g.macros.len(), "draws": g.counts.draws, "arcs": g.counts.arcs, "flashes": g.counts.flashes, "regions": g.counts.regions, "clear_polarity_objects": g.counts.clear_objects, "step_repeats": g.counts.step_repeats},
            "macros": g.macros,
            "apertures": aps,
            "attributes": g.attrs,
            "warnings": g.warnings,
        }),
        truncated,
    )
}

fn drill_summary(l: &LayerFile) -> Value {
    let d = l.drill.as_ref().expect("drill");
    let tools: Vec<Value> = d
        .tools
        .iter()
        .map(|(t, tool)| {
            json!({"tool": format!("T{t}"), "diameter_mm": r4(tool.diameter_mm), "function": tool.function,
                   "holes": d.holes.iter().filter(|h| h.0 == *t).count(), "slots": d.slots.iter().filter(|s| s.0 == *t).count()})
        })
        .collect();
    let bb = d.bbox;
    json!({
        "file": l.name(),
        "layer": l.key,
        "units": d.units,
        "zeros": d.zeros,
        "plated": d.plated,
        "file_function": d.file_function,
        "generation_software": d.generator,
        "tools": tools,
        "counts": {"tools": d.tools.len(), "holes": d.holes.len(), "slots": d.slots.len()},
        "extent_mm": if bb.valid() { json!({"min": [r4(bb.min.0), r4(bb.min.1)], "max": [r4(bb.max.0), r4(bb.max.1)], "width": r4(bb.w()), "height": r4(bb.h())}) } else { Value::Null },
        "warnings": d.warnings,
    })
}

fn set_summary(set: &[LayerFile], ctx: &Ctx) -> (Value, bool) {
    let mut trunc = false;
    let layers: Vec<Value> = set
        .iter()
        .map(|l| {
            if l.gerber.is_some() {
                let (mut v, t) = gerber_summary(l, ctx);
                trunc |= t;
                // Keep the set overview compact.
                if let Some(o) = v.as_object_mut() {
                    o.remove("apertures");
                    o.remove("attributes");
                }
                v
            } else {
                drill_summary(l)
            }
        })
        .collect();
    let bb = set_bbox(set);
    let copper = set.iter().filter(|l| l.key.starts_with("copper")).count();
    (
        json!({"files": set.len(), "copper_layers": copper, "board_mm": {"width": r4(bb.w()), "height": r4(bb.h())}, "layers": layers}),
        trunc,
    )
}

// ---------------------------------------------------------------------------------------------------------------
// Shared op bodies

fn render_common(
    ctx: &Ctx,
    path: &Path,
    args: &Value,
    drill_default: bool,
) -> Result<OpResult, FmtError> {
    let composite = arg_bool(
        args,
        "composite",
        path.is_dir() || args.get("files").is_some(),
    );
    let width = arg_u32(args, "width", 1600);
    let stem = if path.is_dir() {
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("gerbers")
            .to_string()
    } else {
        file_stem(path)
    };
    if composite {
        let set = load_set(ctx, path, args, true)?;
        let frame = set_bbox(&set);
        let sides: Vec<bool> = match arg_str(args, "side").unwrap_or("top") {
            "bottom" | "back" => vec![true],
            "both" => vec![false, true],
            _ => vec![false],
        };
        let mut outputs = Vec::new();
        let mut used_all = BTreeSet::new();
        for bottom in sides {
            ctx.check_deadline()?;
            let (svg, used) = composite_svg(&set, bottom, frame, &[]);
            used_all.extend(used);
            let role = if bottom { "bottom" } else { "top" };
            outputs.extend(write_svg_png(
                ctx,
                &format!("{stem}-{role}"),
                &svg,
                width,
                Some(role),
            )?);
        }
        let layers: Vec<Value> = set
            .iter()
            .map(|l| json!({"file": l.name(), "layer": l.key}))
            .collect();
        return Ok(OpResult {
            summary: json!({"mode": "composite", "layers": layers, "drawn": used_all, "board_mm": {"width": r4(frame.w()), "height": r4(frame.h())}, "colors": "green soldermask, gold exposed copper, tan bare substrate, white silkscreen, holes cut out"}),
            outputs,
            truncated: false,
        });
    }
    let l = load_file(path, ctx)?;
    if drill_default && l.drill.is_none() {
        return Err(FmtError::Parse("not an Excellon drill file".into()));
    }
    let frame = {
        let b = l.bbox();
        if b.valid() {
            b
        } else {
            set_bbox(std::slice::from_ref(&l))
        }
    };
    let svg = single_svg(&l, frame, &[], None);
    let outputs = write_svg_png(ctx, &stem, &svg, width, None)?;
    Ok(OpResult {
        summary: json!({"mode": "single_layer", "file": l.name(), "layer": l.key, "color": single_color(&l.key), "extent_mm": {"width": r4(frame.w()), "height": r4(frame.h())}}),
        outputs,
        truncated: false,
    })
}

fn diff_common(ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let composite = a.is_dir() || b.is_dir() || arg_bool(args, "composite", false);
    let sa = if composite {
        load_set(ctx, a, &json!({}), !a.is_dir())?
    } else {
        vec![load_file(a, ctx)?]
    };
    let sb = if composite {
        load_set(ctx, b, &json!({}), !b.is_dir())?
    } else {
        vec![load_file(b, ctx)?]
    };
    let width = arg_u32(args, "width", 1600);
    let mut frame = set_bbox(&sa);
    frame.union(&set_bbox(&sb));
    // Pair layers by key (single files pair with each other regardless of key).
    let mut pairs: Vec<(String, Option<&LayerFile>, Option<&LayerFile>)> = Vec::new();
    if !composite {
        pairs.push((sa[0].key.clone(), Some(&sa[0]), Some(&sb[0])));
    } else {
        let keys: BTreeSet<&String> = sa
            .iter()
            .map(|l| &l.key)
            .chain(sb.iter().map(|l| &l.key))
            .collect();
        for k in keys {
            pairs.push((
                k.clone(),
                sa.iter().find(|l| &l.key == k),
                sb.iter().find(|l| &l.key == k),
            ));
        }
    }
    let mut layers = Vec::new();
    let mut diffs: Vec<(String, PixDiff)> = Vec::new();
    let mut all_regions: Vec<BBox> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let empty = |key: &str| LayerFile {
        path: PathBuf::from(key),
        key: key.to_string(),
        gerber: None,
        drill: None,
    };
    for (key, la, lb) in &pairs {
        ctx.check_deadline()?;
        let ea = empty(key);
        let eb = empty(key);
        let la_ = la.unwrap_or(&ea);
        let lb_ = lb.unwrap_or(&eb);
        let pa = raster(&single_svg(la_, frame, &[], Some("white")), width)?;
        let pb = raster(&single_svg(lb_, frame, &[], Some("white")), width)?;
        let d = pixel_diff(&pa, &pb, frame);
        let mut entry = json!({
            "layer": key,
            "before": la.map(|l| l.name()), "after": lb.map(|l| l.name()),
            "status": match (la, lb) { (None, _) => "added", (_, None) => "removed", _ if d.added + d.removed == 0 => "unchanged", _ => "changed" },
            "pixels_added": d.added, "pixels_removed": d.removed,
            "changed_percent_of_layer": r4(100.0 * (d.added + d.removed) as f64 / d.on_a.max(d.on_b).max(1) as f64),
            "changed_regions_mm": d.regions.iter().take(50).map(|r| json!([r4(r.min.0), r4(r.min.1), r4(r.max.0), r4(r.max.1)])).collect::<Vec<_>>(),
        });
        for r in &d.regions {
            rows.push(vec![
                key.clone(),
                "region".into(),
                format!("{:.3},{:.3}", r.min.0, r.min.1),
                format!("{:.3},{:.3}", r.max.0, r.max.1),
            ]);
        }
        // Table changes.
        if let (Some(ga), Some(gb)) = (
            la.and_then(|l| l.gerber.as_ref()),
            lb.and_then(|l| l.gerber.as_ref()),
        ) {
            let sig = |g: &Layer| -> BTreeMap<String, (usize, usize)> {
                let mut m: BTreeMap<String, (usize, usize)> = BTreeMap::new();
                for a in g.apertures.values() {
                    let u = g.usage.get(&a.code).copied().unwrap_or((0, 0));
                    let e = m.entry(aperture_signature(a)).or_default();
                    e.0 += u.0;
                    e.1 += u.1;
                }
                m
            };
            let (ma, mb) = (sig(ga), sig(gb));
            let added: Vec<&String> = mb.keys().filter(|k| !ma.contains_key(*k)).collect();
            let removed: Vec<&String> = ma.keys().filter(|k| !mb.contains_key(*k)).collect();
            let usage: Vec<Value> = ma
                .iter()
                .filter_map(|(k, u)| {
                    mb.get(k).filter(|u2| *u2 != u).map(
                        |u2| json!({"aperture": k, "flashes": [u.0, u2.0], "draws": [u.1, u2.1]}),
                    )
                })
                .collect();
            for k in &added {
                rows.push(vec![
                    key.clone(),
                    "aperture_added".into(),
                    String::new(),
                    (*k).clone(),
                ]);
            }
            for k in &removed {
                rows.push(vec![
                    key.clone(),
                    "aperture_removed".into(),
                    (*k).clone(),
                    String::new(),
                ]);
            }
            entry["apertures"] = json!({"added": added, "removed": removed, "usage_changed": usage.into_iter().take(ctx.max_rows).collect::<Vec<_>>()});
            entry["counts"] = json!({"flashes": [ga.counts.flashes, gb.counts.flashes], "draws": [ga.counts.draws, gb.counts.draws], "regions": [ga.counts.regions, gb.counts.regions]});
        }
        if let (Some(da), Some(db)) = (
            la.and_then(|l| l.drill.as_ref()),
            lb.and_then(|l| l.drill.as_ref()),
        ) {
            let by_dia = |d: &Drill| {
                let mut m: BTreeMap<String, usize> = BTreeMap::new();
                for (t, _, _) in &d.holes {
                    *m.entry(format!("{:.3}", d.diameter(*t))).or_default() += 1;
                }
                m
            };
            let (ma, mb) = (by_dia(da), by_dia(db));
            let keys: BTreeSet<&String> = ma.keys().chain(mb.keys()).collect();
            let tools: Vec<Value> = keys
                .into_iter()
                .filter(|k| ma.get(*k) != mb.get(*k))
                .map(|k| json!({"diameter_mm": k.parse::<f64>().unwrap_or(0.0), "holes_before": ma.get(k).copied().unwrap_or(0), "holes_after": mb.get(k).copied().unwrap_or(0)}))
                .collect();
            let pos = |d: &Drill| -> BTreeSet<(i64, i64, i64)> {
                d.holes
                    .iter()
                    .map(|(t, x, y)| {
                        (
                            (x * 100.0).round() as i64,
                            (y * 100.0).round() as i64,
                            (d.diameter(*t) * 1000.0).round() as i64,
                        )
                    })
                    .collect()
            };
            let (pa_, pb_) = (pos(da), pos(db));
            let fmt = |p: &(i64, i64, i64)| json!({"x": p.0 as f64 / 100.0, "y": p.1 as f64 / 100.0, "diameter_mm": p.2 as f64 / 1000.0});
            let ha: Vec<Value> = pb_.difference(&pa_).take(ctx.max_rows).map(fmt).collect();
            let hr: Vec<Value> = pa_.difference(&pb_).take(ctx.max_rows).map(fmt).collect();
            for h in &ha {
                rows.push(vec![
                    key.clone(),
                    "hole_added".into(),
                    String::new(),
                    h.to_string(),
                ]);
            }
            for h in &hr {
                rows.push(vec![
                    key.clone(),
                    "hole_removed".into(),
                    h.to_string(),
                    String::new(),
                ]);
            }
            entry["drill"] = json!({"tool_changes": tools, "holes": [da.holes.len(), db.holes.len()], "holes_added": ha, "holes_removed": hr});
        }
        all_regions.extend(d.regions.iter().copied());
        layers.push(entry);
        diffs.push((key.clone(), d));
    }
    // Images: before/after (composite or single) with changed regions boxed, plus a red/green overlay.
    let mut outputs = Vec::new();
    all_regions.truncate(200);
    let (svg_a, svg_b) = if composite {
        let bottom = arg_str(args, "side").is_some_and(|s| s == "bottom" || s == "back");
        (
            composite_svg(&sa, bottom, frame, &all_regions).0,
            composite_svg(&sb, bottom, frame, &all_regions).0,
        )
    } else {
        (
            single_svg(&sa[0], frame, &all_regions, None),
            single_svg(&sb[0], frame, &all_regions, None),
        )
    };
    let pa = ctx.out_path("gerber-before", "png");
    formats::render::svg_to_png(&svg_a, &pa, width)?;
    outputs.push(Output::file(pa).with_role("before"));
    let pb = ctx.out_path("gerber-after", "png");
    formats::render::svg_to_png(&svg_b, &pb, width)?;
    outputs.push(Output::file(pb).with_role("after"));
    let changed: Vec<&PixDiff> = diffs
        .iter()
        .filter(|(_, d)| d.added + d.removed > 0)
        .map(|(_, d)| d)
        .collect();
    if !changed.is_empty() {
        let po = ctx.out_path("gerber-diff-overlay", "png");
        overlay_png(&changed, &po)?;
        outputs.push(Output::file(po).with_role("diff"));
    }
    if !rows.is_empty() {
        outputs.push(write_csv(
            ctx,
            "gerber-diff",
            &["layer", "change", "before", "after"],
            &rows,
        )?);
    }
    let changed_layers: Vec<&String> = diffs
        .iter()
        .filter(|(_, d)| d.added + d.removed > 0)
        .map(|(k, _)| k)
        .collect();
    Ok(OpResult {
        summary: json!({
            "identical": changed_layers.is_empty() && rows.is_empty(),
            "changed_layers": changed_layers,
            "layers": layers,
            "raster": {"width_px": width, "mm_per_px": r4((frame.w() * 1.08 + 1.0) / width as f64)},
            "images": "before/after on one extent with changed regions boxed red; overlay: grey unchanged, red removed, green added",
        }),
        outputs,
        truncated: all_regions.len() >= 200,
    })
}

fn convert_common(
    fmt: &dyn formats::Format,
    ctx: &Ctx,
    path: &Path,
    to: &str,
    args: &Value,
) -> Result<OpResult, FmtError> {
    match to {
        "svg" | "png" => {
            let r = fmt.render(ctx, path, args)?;
            let outputs = r
                .outputs
                .into_iter()
                .filter(|o| o.path.extension().and_then(|e| e.to_str()) == Some(to))
                .collect();
            Ok(OpResult {
                summary: r.summary,
                outputs,
                truncated: false,
            })
        }
        t => Err(FmtError::Unsupported(format!("convert to {t:?}"))),
    }
}

fn render_schema(drill: bool) -> Value {
    json!({"type": "object", "properties": {
        "composite": {"type": "boolean", "description": "Render the whole board from this file's directory (or `files`): soldermask, exposed copper, silkscreen, outline and drill holes in fab colours. Default true when the path is a directory or `files` is given, else a single-layer image."},
        "files": {"type": "array", "items": {"type": "string"}, "description": "Other layer/drill files of the same board (absolute or relative to this file) for a composite"},
        "side": {"type": "string", "enum": ["top", "bottom", "both"], "default": "top", "description": "Composite side; bottom is viewed from below (mirrored)"},
        "width": {"type": "integer", "default": 1600, "minimum": 64, "maximum": 8192, "description": "PNG width in pixels"}
    }, "description": if drill { "Single file: hole map. Composite: whole board including these holes." } else { "Single file: that layer in its KiCad colour. Composite: fab-style board." }})
}

fn diff_schema() -> Value {
    json!({"type": "object", "properties": {
        "composite": {"type": "boolean", "default": false, "description": "Compare whole sets: each path's directory (or pass directories as the paths). Layers are paired by function (X2 FileFunction or file name)."},
        "side": {"type": "string", "enum": ["top", "bottom"], "default": "top", "description": "Composite side for the before/after images"},
        "width": {"type": "integer", "default": 1600, "description": "Raster width for the pixel comparison and images"}
    }, "description": "Per layer: pixels added/removed on a shared raster, changed regions (mm boxes), aperture definitions added/removed (D-code independent), flash/draw counts; drills: hole counts per diameter and holes added/removed. Outputs before/after images (changed regions boxed) and a red/green overlay."})
}

impl formats::Format for GerberFormat {
    fn info(&self) -> &'static FormatInfo {
        &GERBER
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let s = String::from_utf8_lossy(head);
        if is_gerber_text(&s) {
            95
        } else if GERBER.extensions.contains(&formats::ext_of(path).as_str()) && s.contains('*') {
            40
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => {
                json!({"type": "object", "properties": {}, "description": "One file: layer function, units, format, apertures with flash/draw counts, extent. A directory path: every layer and drill file of the set."})
            }
            Op::Render => render_schema(false),
            Op::Convert => {
                let mut s = render_schema(false);
                s["description"] = json!("to=svg or png: same as render");
                s
            }
            Op::Diff => diff_schema(),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        if path.is_dir() {
            let set = load_set(ctx, path, &json!({}), false)?;
            let (summary, truncated) = set_summary(&set, ctx);
            return Ok(OpResult {
                summary,
                outputs: vec![],
                truncated,
            });
        }
        let l = load_file(path, ctx)?;
        if l.gerber.is_none() {
            return Ok(OpResult {
                summary: drill_summary(&l),
                outputs: vec![],
                truncated: false,
            });
        }
        let (summary, truncated) = gerber_summary(&l, ctx);
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render_common(ctx, path, args, false)
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert_common(self, ctx, path, to, args)
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff_common(ctx, a, b, args)
    }
}

impl formats::Format for ExcellonFormat {
    fn info(&self) -> &'static FormatInfo {
        &EXCELLON
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let s = String::from_utf8_lossy(head);
        if is_gerber_text(&s) {
            return 0;
        }
        if excellon::looks_like(&s) {
            90
        } else if matches!(formats::ext_of(path).as_str(), "drl" | "xln")
            && (s.contains("T1") || s.contains("T01"))
        {
            40
        } else {
            0
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Inspect => {
                json!({"type": "object", "properties": {}, "description": "Tool table (diameters in mm, function), hole/slot counts per tool, units, zero format, plated/non-plated, extent."})
            }
            Op::Render => render_schema(true),
            Op::Convert => {
                json!({"type": "object", "properties": {"width": {"type": "integer", "default": 1600}},
                                  "description": "to=csv: one row per hole/slot (tool, diameter_mm, x_mm, y_mm, x2_mm, y2_mm, kind); svg/png: hole map"})
            }
            Op::Diff => diff_schema(),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let l = load_file(path, ctx)?;
        if l.drill.is_none() {
            return Err(FmtError::Parse(
                "this is a Gerber file; use format gerber".into(),
            ));
        }
        Ok(OpResult {
            summary: drill_summary(&l),
            outputs: vec![],
            truncated: false,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render_common(ctx, path, args, !arg_bool(args, "composite", false))
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        if to == "csv" {
            let l = load_file(path, ctx)?;
            let d = l
                .drill
                .as_ref()
                .ok_or_else(|| FmtError::Parse("not an Excellon file".into()))?;
            let mut rows: Vec<Vec<String>> = d
                .holes
                .iter()
                .map(|(t, x, y)| {
                    vec![
                        format!("T{t}"),
                        format!("{:.4}", d.diameter(*t)),
                        format!("{x:.4}"),
                        format!("{y:.4}"),
                        String::new(),
                        String::new(),
                        "hole".into(),
                    ]
                })
                .collect();
            rows.extend(d.slots.iter().map(|(t, a, b)| {
                vec![
                    format!("T{t}"),
                    format!("{:.4}", d.diameter(*t)),
                    format!("{:.4}", a.0),
                    format!("{:.4}", a.1),
                    format!("{:.4}", b.0),
                    format!("{:.4}", b.1),
                    "slot".into(),
                ]
            }));
            let out = write_csv(
                ctx,
                &format!("{}-holes", file_stem(path)),
                &[
                    "tool",
                    "diameter_mm",
                    "x_mm",
                    "y_mm",
                    "x2_mm",
                    "y2_mm",
                    "kind",
                ],
                &rows,
            )?;
            return Ok(OpResult {
                summary: json!({"rows": rows.len(), "units": "mm"}),
                outputs: vec![out],
                truncated: false,
            });
        }
        convert_common(self, ctx, path, to, args)
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff_common(ctx, a, b, args)
    }
}
