//! Frame sampler and headless renderer (`svg_frames`) for both animated SVGs (CSS/SMIL via
//! `resvg`) and Lottie JSON animations (100% CPU headless rendering via `velato` + `vello_cpu`).
//! Writes individual PNG frames, an animated GIF preview, and a filmstrip contact-sheet PNG.

use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Context as _, anyhow};
use image::{ImageBuffer, Rgba, RgbaImage};
use kurbo::{Affine, BezPath, Shape};
use peniko::{BlendMode, Brush};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};
use velato::model::{ImageAsset, fixed};
use velato::{Composition, RenderSink, Renderer};
use vello_cpu::{Pixmap as VelloPixmap, RenderContext, Resources};

use crate::animate::{
    AnimDirection, AnimationKind, EmbeddedAnimMeta, ResolvedBinding, interpolate_bezpaths,
};
use crate::build::{escape_xml, fmt_num};
use crate::io::{
    MAX_SVG_BYTES, parse_svg_tree, pick_stem, pixmap_to_rgba_image, render_tree_fit,
    session_out_dir, unique_stem, write_atomic,
};
use crate::palette_util::parse_rgb;

/// Arguments for the `svg_frames` runtime tool.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SvgFramesArgs {
    /// Inline animated SVG markup (mutually exclusive with `path` / `lottie_json` / `lottie_path`).
    #[serde(default)]
    pub svg: Option<String>,
    /// Absolute path to an animated `.svg` or Lottie `.json` file.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Inline Lottie JSON string (rendered headlessly on CPU via `velato` + `vello_cpu`).
    #[serde(default)]
    pub lottie_json: Option<String>,
    /// Absolute path to a Lottie `.json` file.
    #[serde(default)]
    pub lottie_path: Option<PathBuf>,
    /// Number of evenly spaced frames to sample (default `8`, clamped `1..=60`).
    #[serde(default)]
    pub frames: Option<u32>,
    /// Total duration to sample in milliseconds (auto-detected from SVG metadata / SMIL / Lottie when omitted).
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Frame long-edge size in pixels (default `256`, clamped `32..=1024`).
    #[serde(default)]
    pub size: Option<u32>,
    /// Frames per second for animated GIF output (default `12`, clamped `1..=50`).
    #[serde(default)]
    pub fps: Option<u16>,
    /// Write individual `frame-NNN.png` files (default `true`).
    #[serde(default)]
    pub write_pngs: Option<bool>,
    /// Write an animated `.gif` preview (default `true`).
    #[serde(default)]
    pub write_gif: Option<bool>,
    /// Write a filmstrip contact sheet PNG and attach it for visual inspection (default `true`).
    #[serde(default)]
    pub write_filmstrip: Option<bool>,
    /// Optional solid background hex color (default transparent for PNG, white for GIF/filmstrip).
    #[serde(default)]
    pub background: Option<String>,
    /// Optional output file stem.
    #[serde(default)]
    pub name: Option<String>,
}

/// Summary metadata reported when rendering a Lottie JSON animation.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct LottieInfo {
    /// Intrinsic composition width.
    pub width: usize,
    /// Intrinsic composition height.
    pub height: usize,
    /// Native frame rate (fps).
    pub fps: f64,
    /// Start frame index.
    pub start_frame: f64,
    /// End frame index.
    pub end_frame: f64,
    /// Computed duration in milliseconds.
    pub duration_ms: u64,
    /// Number of top-level layers.
    pub layer_count: usize,
}

/// Rendered frame bundle returned by [`render_svg_frames`] or [`render_lottie_frames`].
pub struct FramesBundle {
    /// Rendered RGBA frames in temporal order.
    pub frames: Vec<RgbaImage>,
    /// Timestamp (ms) of each rendered frame.
    pub timestamps_ms: Vec<u64>,
    /// Total duration (ms).
    pub duration_ms: u64,
    /// Optional Lottie metadata (when input was Lottie JSON).
    pub lottie: Option<LottieInfo>,
}

/// Render `frame_count` frames of an animated SVG headlessly via `resvg`.
pub fn render_svg_frames(
    svg: &str,
    frame_count: u32,
    duration_override_ms: Option<u64>,
    size: u32,
    bg: Option<[u8; 4]>,
) -> anyhow::Result<FramesBundle> {
    let meta = extract_embedded_meta(svg).or_else(|| extract_smil_fallback_meta(svg));
    let total_ms = duration_override_ms
        .or_else(|| meta.as_ref().map(|m| m.total_duration_ms))
        .unwrap_or(1000)
        .max(1);

    // Measure intrinsic aspect ratio from base SVG.
    let base_tree = parse_svg_tree(svg.as_bytes())?;
    let (w, h) = fit_size(base_tree.size().width(), base_tree.size().height(), size);

    let count = frame_count.clamp(1, 60);
    let mut frames = Vec::with_capacity(count as usize);
    let mut timestamps_ms = Vec::with_capacity(count as usize);

    for i in 0..count {
        let t_ms = if count == 1 {
            0
        } else {
            ((i as f64 / (count - 1) as f64) * total_ms as f64).round() as u64
        };
        let frame_svg = match &meta {
            Some(m) => evaluate_svg_at_time(svg, m, t_ms as f64)?,
            None => svg.to_owned(),
        };
        let tree = parse_svg_tree(frame_svg.as_bytes())?;
        let pixmap = render_tree_fit(&tree, w, h, bg)?;
        frames.push(pixmap_to_rgba_image(&pixmap));
        timestamps_ms.push(t_ms);
    }

    Ok(FramesBundle {
        frames,
        timestamps_ms,
        duration_ms: total_ms,
        lottie: None,
    })
}

/// Validate a Lottie JSON composition and render `frame_count` frames headlessly on CPU using
/// `velato` + `vello_cpu`.
pub fn render_lottie_frames(
    lottie_json: &str,
    frame_count: u32,
    size: u32,
    bg: Option<[u8; 4]>,
) -> anyhow::Result<FramesBundle> {
    let comp =
        Composition::from_str(lottie_json).map_err(|e| anyhow!("invalid Lottie JSON: {e:?}"))?;

    let start_f = comp.frames.start;
    let end_f = comp.frames.end;
    let fps = if comp.frame_rate > 0.0 {
        comp.frame_rate
    } else {
        30.0
    };
    let span_frames = (end_f - start_f).max(0.0);
    let duration_ms = ((span_frames / fps) * 1000.0).round().max(1.0) as u64;

    let comp_w = (comp.width.max(1)) as f32;
    let comp_h = (comp.height.max(1)) as f32;
    let (w, h) = fit_size(comp_w, comp_h, size);
    let scale = (w as f64 / comp_w as f64).min(h as f64 / comp_h as f64);
    let tx = (w as f64 - comp_w as f64 * scale) * 0.5;
    let ty = (h as f64 - comp_h as f64 * scale) * 0.5;
    let root_tf = Affine::translate((tx, ty)) * Affine::scale(scale);

    let count = frame_count.clamp(1, 60);
    let mut renderer = Renderer::new();
    let mut frames = Vec::with_capacity(count as usize);
    let mut timestamps_ms = Vec::with_capacity(count as usize);

    for i in 0..count {
        let frac = if count == 1 {
            0.0
        } else {
            i as f64 / (count - 1) as f64
        };
        let frame_idx = start_f + frac * span_frames;
        let t_ms = (frac * duration_ms as f64).round() as u64;

        let mut ctx = RenderContext::new(w as u16, h as u16);
        if let Some([r, g, b, a]) = bg {
            ctx.set_paint(peniko::Color::from_rgba8(r, g, b, a));
            ctx.fill_rect(&kurbo::Rect::new(0.0, 0.0, w as f64, h as f64));
        }

        let mut sink = VelloCpuSink { ctx: &mut ctx };
        renderer.append(&comp, frame_idx, root_tf, 1.0, &mut sink);

        ctx.flush();
        let mut resources = Resources::new();
        let mut target = VelloPixmap::new(w as u16, h as u16);
        ctx.render(&mut target, &mut resources);

        let mut rgba = RgbaImage::new(w, h);
        for (dst, src) in rgba.pixels_mut().zip(target.data()) {
            let [r, g, b, a] = unpremultiply_rgba8(src.r, src.g, src.b, src.a);
            *dst = Rgba([r, g, b, a]);
        }
        frames.push(rgba);
        timestamps_ms.push(t_ms);
    }

    let info = LottieInfo {
        width: comp.width,
        height: comp.height,
        fps,
        start_frame: start_f,
        end_frame: end_f,
        duration_ms,
        layer_count: comp.layers.len(),
    };

    Ok(FramesBundle {
        frames,
        timestamps_ms,
        duration_ms,
        lottie: Some(info),
    })
}

/// CPU `velato::RenderSink` backed by `vello_cpu::RenderContext` (zero GPU requirement).
struct VelloCpuSink<'a> {
    ctx: &'a mut RenderContext,
}

impl RenderSink for VelloCpuSink<'_> {
    fn push_layer(
        &mut self,
        blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        shape: &impl Shape,
    ) {
        let bp = shape.to_path(0.1);
        self.ctx.set_transform(transform);
        self.ctx
            .push_layer(Some(&bp), Some(blend.into()), Some(alpha), None, None);
    }

    fn push_clip_layer(&mut self, transform: Affine, shape: &impl Shape) {
        let bp = shape.to_path(0.1);
        self.ctx.set_transform(transform);
        self.ctx.push_clip_layer(&bp);
    }

    fn pop_layer(&mut self) {
        self.ctx.pop_layer();
    }

    fn draw(
        &mut self,
        stroke: Option<&fixed::Stroke>,
        transform: Affine,
        brush: &fixed::Brush,
        shape: &impl Shape,
    ) {
        let bp = shape.to_path(0.1);
        self.ctx.set_transform(transform);
        match brush {
            Brush::Solid(color) => self.ctx.set_paint(*color),
            Brush::Gradient(grad) => self.ctx.set_paint(grad.clone()),
            Brush::Image(_) => return,
        }
        if let Some(st) = stroke {
            self.ctx.set_stroke(st.clone());
            self.ctx.stroke_path(&bp);
        } else {
            self.ctx.fill_path(&bp);
        }
    }

    fn draw_image(&mut self, _image: &ImageAsset, _transform: Affine, _alpha: f64) {}
}

fn unpremultiply_rgba8(r: u8, g: u8, b: u8, a: u8) -> [u8; 4] {
    if a == 0 {
        [0, 0, 0, 0]
    } else if a == 255 {
        [r, g, b, 255]
    } else {
        let af = a as f32 / 255.0;
        [
            ((r as f32 / af).round().clamp(0.0, 255.0)) as u8,
            ((g as f32 / af).round().clamp(0.0, 255.0)) as u8,
            ((b as f32 / af).round().clamp(0.0, 255.0)) as u8,
            a,
        ]
    }
}

fn fit_size(src_w: f32, src_h: f32, long_edge: u32) -> (u32, u32) {
    let sw = src_w.max(1.0);
    let sh = src_h.max(1.0);
    let scale = long_edge as f32 / sw.max(sh);
    (
        (sw * scale).round().clamp(1.0, 1024.0) as u32,
        (sh * scale).round().clamp(1.0, 1024.0) as u32,
    )
}

fn extract_embedded_meta(svg: &str) -> Option<EmbeddedAnimMeta> {
    let marker = r#"id="theuth-anim-spec""#;
    let start = svg.find(marker)?;
    let rest = &svg[start..];
    let cdata_start = rest.find("<![CDATA[")? + "<![CDATA[".len();
    let cdata_end = rest[cdata_start..].find("]]>")?;
    let json = &rest[cdata_start..cdata_start + cdata_end];
    serde_json::from_str::<EmbeddedAnimMeta>(json).ok()
}

/// Minimal fallback parser for standalone SMIL `<animate>` / `<animateTransform>` SVGs not created
/// by `svg_animate`.
fn extract_smil_fallback_meta(svg: &str) -> Option<EmbeddedAnimMeta> {
    let doc = roxmltree::Document::parse(svg).ok()?;
    let mut bindings = Vec::new();
    let mut max_dur = 0u64;

    for node in doc.descendants().filter(|n| n.is_element()) {
        let tag = node.tag_name().name();
        if tag != "animate" && tag != "animateTransform" {
            continue;
        }
        let parent = node.parent_element()?;
        let id = parent.attribute("id")?.to_owned();
        let dur_ms = parse_smil_time_ms(node.attribute("dur").unwrap_or("1s")).max(1);
        let delay_ms = parse_smil_time_ms(node.attribute("begin").unwrap_or("0s"));
        max_dur = max_dur.max(dur_ms + delay_ms);
        let attr = node.attribute("attributeName").unwrap_or("");
        let values: Vec<String> = node
            .attribute("values")
            .map(|v| v.split(';').map(|s| s.trim().to_owned()).collect())
            .unwrap_or_else(|| {
                let mut v = Vec::new();
                if let Some(f) = node.attribute("from") {
                    v.push(f.trim().to_owned());
                }
                if let Some(t) = node.attribute("to") {
                    v.push(t.trim().to_owned());
                }
                v
            });
        if values.len() < 2 {
            continue;
        }
        let effect = match (tag, attr) {
            ("animate", "opacity") => AnimationKind::Fade {
                from: values[0].parse().unwrap_or(0.0),
                to: values[1].parse().unwrap_or(1.0),
            },
            ("animate", "stroke-dashoffset") => {
                let a: f64 = values[0].parse().unwrap_or(100.0);
                let b: f64 = values[1].parse().unwrap_or(0.0);
                AnimationKind::DrawOn {
                    path_length: Some(a.max(b)),
                    reverse: b > a,
                }
            }
            ("animate", "d") => AnimationKind::PathMorph { paths: values },
            ("animateTransform", "transform") => match node.attribute("type").unwrap_or("") {
                "rotate" => {
                    let p0: Vec<f64> = values[0]
                        .split_whitespace()
                        .filter_map(|s| s.parse().ok())
                        .collect();
                    let p1: Vec<f64> = values[1]
                        .split_whitespace()
                        .filter_map(|s| s.parse().ok())
                        .collect();
                    let origin = if p0.len() >= 3 {
                        Some([p0[1], p0[2]])
                    } else {
                        None
                    };
                    AnimationKind::Rotate {
                        from_deg: *p0.first().unwrap_or(&0.0),
                        to_deg: *p1.first().unwrap_or(&360.0),
                        origin,
                    }
                }
                "scale" => AnimationKind::Scale {
                    from: values[0].parse().unwrap_or(1.0),
                    to: values[1].parse().unwrap_or(1.0),
                    origin: None,
                },
                _ => continue,
            },
            _ => continue,
        };
        bindings.push(ResolvedBinding {
            element_id: id,
            effect,
            computed_length: None,
            computed_origin: None,
            duration_ms: dur_ms,
            delay_ms,
            easing: "linear".to_owned(),
            direction: AnimDirection::Normal,
            repeat_count: None,
        });
    }

    if bindings.is_empty() {
        None
    } else {
        Some(EmbeddedAnimMeta {
            total_duration_ms: max_dur.max(1000),
            bindings,
        })
    }
}

fn parse_smil_time_ms(raw: &str) -> u64 {
    let s = raw.trim();
    if let Some(ms) = s.strip_suffix("ms") {
        ms.trim().parse::<f64>().unwrap_or(0.0).max(0.0) as u64
    } else if let Some(sec) = s.strip_suffix('s') {
        (sec.trim().parse::<f64>().unwrap_or(0.0).max(0.0) * 1000.0) as u64
    } else {
        (s.parse::<f64>().unwrap_or(0.0).max(0.0) * 1000.0) as u64
    }
}

/// Evaluate all animation bindings at timestamp `t_ms` and rewrite affected element attributes so
/// `resvg` renders the exact animated frame.
fn evaluate_svg_at_time(svg: &str, meta: &EmbeddedAnimMeta, t_ms: f64) -> anyhow::Result<String> {
    let mut by_id: HashMap<&str, Vec<&ResolvedBinding>> = HashMap::new();
    for b in &meta.bindings {
        by_id.entry(b.element_id.as_str()).or_default().push(b);
    }

    let doc = roxmltree::Document::parse(svg).context("parse svg for frame evaluation")?;
    let mut edits: Vec<(usize, usize, String)> = Vec::new();

    for node in doc.descendants().filter(|n| n.is_element()) {
        let Some(id) = node.attribute("id") else {
            continue;
        };
        let Some(bindings) = by_id.get(id) else {
            continue;
        };

        let range = node.range();
        let slice = &svg[range.start..range.end];
        let Some(gt_rel) = slice.find('>') else {
            continue;
        };
        let open_tag = &slice[..=gt_rel];
        let is_self_closing = gt_rel > 0 && slice.as_bytes()[gt_rel - 1] == b'/';
        let tag_name = node.tag_name().name();

        let mut opacity_override: Option<f64> = None;
        let mut dashoffset_override: Option<f64> = None;
        let mut dasharray_override: Option<f64> = None;
        let mut d_override: Option<String> = None;
        let mut transforms: Vec<String> = Vec::new();

        for b in bindings {
            let progress = eval_progress(
                t_ms,
                b.delay_ms as f64,
                b.duration_ms.max(1) as f64,
                &b.easing,
                b.direction,
                b.repeat_count,
            );
            match &b.effect {
                AnimationKind::DrawOn {
                    path_length,
                    reverse,
                } => {
                    let len = b.computed_length.or(*path_length).unwrap_or(100.0);
                    let (a, z) = if *reverse { (0.0, len) } else { (len, 0.0) };
                    dasharray_override = Some(len);
                    dashoffset_override = Some(a + (z - a) * progress);
                }
                AnimationKind::Fade { from, to } => {
                    opacity_override = Some((from + (to - from) * progress).clamp(0.0, 1.0));
                }
                AnimationKind::Scale { from, to, origin } => {
                    let s = from + (to - from) * progress;
                    if let Some([cx, cy]) = b.computed_origin.or(*origin) {
                        transforms.push(format!(
                            "translate({} {}) scale({}) translate({} {})",
                            fmt_num(cx),
                            fmt_num(cy),
                            fmt_num(s),
                            fmt_num(-cx),
                            fmt_num(-cy)
                        ));
                    } else {
                        transforms.push(format!("scale({})", fmt_num(s)));
                    }
                }
                AnimationKind::Rotate {
                    from_deg,
                    to_deg,
                    origin,
                } => {
                    let deg = from_deg + (to_deg - from_deg) * progress;
                    if let Some([cx, cy]) = b.computed_origin.or(*origin) {
                        transforms.push(format!(
                            "rotate({} {} {})",
                            fmt_num(deg),
                            fmt_num(cx),
                            fmt_num(cy)
                        ));
                    } else {
                        transforms.push(format!("rotate({})", fmt_num(deg)));
                    }
                }
                AnimationKind::Translate { from, to } => {
                    let dx = from[0] + (to[0] - from[0]) * progress;
                    let dy = from[1] + (to[1] - from[1]) * progress;
                    transforms.push(format!("translate({} {})", fmt_num(dx), fmt_num(dy)));
                }
                AnimationKind::PathMorph { paths } => {
                    if paths.len() >= 2 {
                        let segs = (paths.len() - 1) as f64;
                        let pos = (progress * segs).clamp(0.0, segs);
                        let i0 = (pos.floor() as usize).min(paths.len() - 2);
                        let local_t = pos - i0 as f64;
                        if let (Ok(p0), Ok(p1)) = (
                            BezPath::from_svg(&paths[i0]),
                            BezPath::from_svg(&paths[i0 + 1]),
                        ) {
                            let interp = interpolate_bezpaths(&p0, &p1, local_t);
                            d_override = Some(interp.to_svg());
                        }
                    }
                }
            }
        }

        // Rebuild the opening tag cleanly with updated attributes.
        let mut rebuilt = format!("<{tag_name}");
        let mut existing_transform = String::new();
        for attr in node.attributes() {
            let name = attr.name();
            if name == "opacity" && opacity_override.is_some() {
                continue;
            }
            if name == "stroke-dashoffset" && dashoffset_override.is_some() {
                continue;
            }
            if name == "stroke-dasharray" && dasharray_override.is_some() {
                continue;
            }
            if name == "d" && d_override.is_some() {
                continue;
            }
            if name == "transform" && !transforms.is_empty() {
                existing_transform = attr.value().trim().to_owned();
                continue;
            }
            rebuilt.push_str(&format!(r#" {name}="{}""#, escape_xml(attr.value())));
        }
        if let Some(op) = opacity_override {
            rebuilt.push_str(&format!(r#" opacity="{}""#, fmt_num(op)));
        }
        if let Some(da) = dasharray_override {
            rebuilt.push_str(&format!(r#" stroke-dasharray="{}""#, fmt_num(da)));
        }
        if let Some(doff) = dashoffset_override {
            rebuilt.push_str(&format!(r#" stroke-dashoffset="{}""#, fmt_num(doff)));
        }
        if let Some(d) = d_override {
            rebuilt.push_str(&format!(r#" d="{}""#, escape_xml(&d)));
        }
        if !transforms.is_empty() {
            let combined = if existing_transform.is_empty() {
                transforms.join(" ")
            } else {
                format!("{existing_transform} {}", transforms.join(" "))
            };
            rebuilt.push_str(&format!(r#" transform="{}""#, escape_xml(&combined)));
        }
        if is_self_closing {
            rebuilt.push_str("/>");
        } else {
            rebuilt.push('>');
        }

        edits.push((range.start, range.start + open_tag.len(), rebuilt));
    }

    edits.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out = svg.to_owned();
    for (s, e, repl) in edits {
        out.replace_range(s..e, &repl);
    }
    Ok(out)
}

fn eval_progress(
    t_ms: f64,
    delay_ms: f64,
    dur_ms: f64,
    easing: &str,
    direction: AnimDirection,
    repeat_count: Option<f64>,
) -> f64 {
    let elapsed = t_ms - delay_ms;
    if elapsed <= 0.0 {
        let base = match direction {
            AnimDirection::Reverse | AnimDirection::AlternateReverse => 1.0,
            _ => 0.0,
        };
        return apply_easing(base, easing);
    }
    let raw_cycles = elapsed / dur_ms;
    let clamped_cycles = match repeat_count {
        Some(limit) if raw_cycles >= limit => {
            let last_idx = (limit.ceil() as u64).saturating_sub(1);
            let frac = if (limit - limit.floor()).abs() < 1e-6 {
                1.0
            } else {
                limit.fract()
            };
            let directed = apply_direction(frac, last_idx, direction);
            return apply_easing(directed, easing);
        }
        _ => raw_cycles,
    };
    let cycle_idx = clamped_cycles.floor() as u64;
    let frac = clamped_cycles.fract();
    let directed = apply_direction(frac, cycle_idx, direction);
    apply_easing(directed, easing)
}

fn apply_direction(frac: f64, cycle_idx: u64, dir: AnimDirection) -> f64 {
    match dir {
        AnimDirection::Normal => frac,
        AnimDirection::Reverse => 1.0 - frac,
        AnimDirection::Alternate => {
            if cycle_idx.is_multiple_of(2) {
                frac
            } else {
                1.0 - frac
            }
        }
        AnimDirection::AlternateReverse => {
            if cycle_idx.is_multiple_of(2) {
                1.0 - frac
            } else {
                frac
            }
        }
    }
}

fn apply_easing(t: f64, easing: &str) -> f64 {
    let t = t.clamp(0.0, 1.0);
    match easing.trim().to_ascii_lowercase().as_str() {
        "linear" => t,
        "ease-in" => t * t * t,
        "ease-out" => 1.0 - (1.0 - t).powi(3),
        "ease-in-out" | "ease" => {
            if t < 0.5 {
                4.0 * t * t * t
            } else {
                1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
            }
        }
        _ => t,
    }
}

/// Encode a sequence of RGBA frames into an animated GIF using the `gif` crate.
pub fn encode_animated_gif(frames: &[RgbaImage], fps: u16, bg: [u8; 3]) -> anyhow::Result<Vec<u8>> {
    let first = frames
        .first()
        .ok_or_else(|| anyhow!("cannot encode GIF with 0 frames"))?;
    let (w, h) = (first.width() as u16, first.height() as u16);
    let delay_cs = (100u16 / fps.clamp(1, 50)).max(2);

    let mut buf = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut buf, w, h, &[]).context("init gif encoder")?;
        encoder
            .set_repeat(gif::Repeat::Infinite)
            .context("set gif repeat")?;
        for frame_img in frames {
            // Flatten alpha onto background so GIF color quantization stays clean.
            let mut flat = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for px in frame_img.pixels() {
                let a = px[3] as f32 / 255.0;
                let inv = 1.0 - a;
                flat.push(
                    (px[0] as f32 * a + bg[0] as f32 * inv)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                );
                flat.push(
                    (px[1] as f32 * a + bg[1] as f32 * inv)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                );
                flat.push(
                    (px[2] as f32 * a + bg[2] as f32 * inv)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                );
                flat.push(255);
            }
            let mut gif_frame = gif::Frame::from_rgba_speed(w, h, &mut flat, 10);
            gif_frame.delay = delay_cs;
            encoder.write_frame(&gif_frame).context("write gif frame")?;
        }
    }
    Ok(buf)
}

/// Compose all rendered frames into a clean grid filmstrip contact-sheet PNG.
pub fn build_filmstrip_png(frames: &[RgbaImage]) -> anyhow::Result<(Vec<u8>, u32, u32)> {
    let first = frames
        .first()
        .ok_or_else(|| anyhow!("cannot build filmstrip with 0 frames"))?;
    let n = frames.len() as u32;
    let cols = n.min(4);
    let rows = n.div_ceil(cols);
    let cw = first.width();
    let ch = first.height();
    let pad = 12u32;
    let gap = 10u32;
    let total_w = pad * 2 + cols * cw + gap * cols.saturating_sub(1);
    let total_h = pad * 2 + rows * ch + gap * rows.saturating_sub(1);

    let mut sheet = ImageBuffer::from_pixel(total_w, total_h, Rgba([244, 245, 248, 255]));
    for (idx, frame) in frames.iter().enumerate() {
        let col = (idx as u32) % cols;
        let row = (idx as u32) / cols;
        let ox = pad + col * (cw + gap);
        let oy = pad + row * (ch + gap);
        for y in 0..ch {
            for x in 0..cw {
                let bg = if ((x / 8) + (y / 8)).is_multiple_of(2) {
                    [255.0, 255.0, 255.0]
                } else {
                    [234, 236, 240].map(|v| v as f32)
                };
                let px = frame.get_pixel(x, y);
                let a = px[3] as f32 / 255.0;
                let inv = 1.0 - a;
                let r = (px[0] as f32 * a + bg[0] * inv).round().clamp(0.0, 255.0) as u8;
                let g = (px[1] as f32 * a + bg[1] * inv).round().clamp(0.0, 255.0) as u8;
                let b = (px[2] as f32 * a + bg[2] * inv).round().clamp(0.0, 255.0) as u8;
                sheet.put_pixel(ox + x, oy + y, Rgba([r, g, b, 255]));
            }
        }
    }

    let mut png = Vec::new();
    {
        let mut cursor = std::io::Cursor::new(&mut png);
        sheet
            .write_to(&mut cursor, image::ImageFormat::Png)
            .context("encode filmstrip png")?;
    }
    Ok((png, total_w, total_h))
}

/// The `svg_frames` runtime tool.
pub struct SvgFramesTool;

#[async_trait::async_trait]
impl Tool for SvgFramesTool {
    const NAME: &'static str = "svg_frames";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = SvgFramesArgs;

    fn description(&self) -> String {
        "Render N evenly spaced frames of an animated SVG (CSS/SMIL via resvg) or a Lottie JSON \
         animation (100% CPU headless rendering via velato + vello_cpu, also validates Lottie JSON). \
         Outputs individual PNG frames, an animated GIF preview, and a filmstrip contact-sheet PNG \
         attached for visual verification."
            .to_owned()
    }

    async fn call(&self, args: SvgFramesArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        enum Source {
            Svg(String, Option<PathBuf>),
            Lottie(String, Option<PathBuf>),
        }

        let source = match (args.svg, args.path, args.lottie_json, args.lottie_path) {
            (Some(s), None, None, None) => Source::Svg(s, None),
            (None, None, Some(j), None) => Source::Lottie(j, None),
            (None, None, None, Some(p)) => match read_text_file(&p, "svg_frames").await {
                Ok(j) => Source::Lottie(j, Some(p)),
                Err(msg) => return Ok(ToolOutput::err(msg)),
            },
            (None, Some(p), None, None) => match read_text_file(&p, "svg_frames").await {
                Ok(text) => {
                    let is_json = p
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.eq_ignore_ascii_case("json"))
                        .unwrap_or_else(|| text.trim_start().starts_with('{'));
                    if is_json {
                        Source::Lottie(text, Some(p))
                    } else {
                        Source::Svg(text, Some(p))
                    }
                }
                Err(msg) => return Ok(ToolOutput::err(msg)),
            },
            _ => {
                return Ok(ToolOutput::err(
                    "svg_frames: pass exactly one of `svg`, `path`, `lottie_json`, or `lottie_path`",
                ));
            }
        };

        let bg: Option<[u8; 4]> = if let Some(ref bg_str) = args.background {
            match parse_rgb(bg_str) {
                Some([r, g, b]) => Some([r, g, b, 255]),
                None => {
                    return Ok(ToolOutput::err(format!(
                        "svg_frames: cannot parse background color '{bg_str}'"
                    )));
                }
            }
        } else {
            None
        };

        let frame_count = args.frames.unwrap_or(8).clamp(1, 60);
        let size = args.size.unwrap_or(256).clamp(32, 1024);
        let duration_override = args.duration_ms;
        let write_pngs = args.write_pngs.unwrap_or(true);
        let write_gif = args.write_gif.unwrap_or(true);
        let write_filmstrip = args.write_filmstrip.unwrap_or(true);
        let fps_override = args.fps;

        let (seed_bytes, fallback_name, source_kind) = match &source {
            Source::Svg(s, p) => (
                s.as_bytes().to_vec(),
                p.as_ref()
                    .and_then(|x| x.file_stem())
                    .and_then(|x| x.to_str())
                    .map(|x| format!("{x}-frames")),
                "svg",
            ),
            Source::Lottie(j, p) => (
                j.as_bytes().to_vec(),
                p.as_ref()
                    .and_then(|x| x.file_stem())
                    .and_then(|x| x.to_str())
                    .map(|x| format!("{x}-lottie")),
                "lottie",
            ),
        };

        let bundle = tokio::task::spawn_blocking(move || match source {
            Source::Svg(s, _) => render_svg_frames(&s, frame_count, duration_override, size, bg),
            Source::Lottie(j, _) => render_lottie_frames(&j, frame_count, size, bg),
        })
        .await
        .context("svg_frames worker failed")?;

        let bundle = match bundle {
            Ok(b) => b,
            Err(e) => return Ok(ToolOutput::err(format!("svg_frames: {e:#}"))),
        };

        let out_dir = session_out_dir(&cx);
        let stem = pick_stem(
            args.name.as_deref().or(fallback_name.as_deref()),
            &seed_bytes,
            "frames",
        );
        let unique = unique_stem(&out_dir, &stem, &["gif", "png"]).await;
        let frames_dir = out_dir.join(format!("{unique}-frames"));

        let mut frame_paths = Vec::new();
        if write_pngs {
            for (i, img) in bundle.frames.iter().enumerate() {
                let p = frames_dir.join(format!("frame-{i:03}.png"));
                let mut png_bytes = Vec::new();
                img.write_to(
                    &mut std::io::Cursor::new(&mut png_bytes),
                    image::ImageFormat::Png,
                )
                .context("encode frame png")?;
                write_atomic(&p, &png_bytes).await?;
                frame_paths.push(p.display().to_string());
            }
        }

        let gif_path = if write_gif {
            let gif_fps = fps_override.unwrap_or_else(|| {
                bundle
                    .lottie
                    .as_ref()
                    .map(|l| (l.fps.round() as u16).clamp(1, 50))
                    .unwrap_or(12)
            });
            let gif_bg = bg.map(|[r, g, b, _]| [r, g, b]).unwrap_or([255, 255, 255]);
            let frames_for_gif = bundle.frames.clone();
            let gif_bytes = tokio::task::spawn_blocking(move || {
                encode_animated_gif(&frames_for_gif, gif_fps, gif_bg)
            })
            .await
            .context("gif encoder worker failed")??;
            let p = out_dir.join(format!("{unique}.gif"));
            write_atomic(&p, &gif_bytes).await?;
            Some(p)
        } else {
            None
        };

        let mut files = Vec::new();
        let filmstrip_path = if write_filmstrip {
            let frames_for_strip = bundle.frames.clone();
            let (strip_png, _, _) =
                tokio::task::spawn_blocking(move || build_filmstrip_png(&frames_for_strip))
                    .await
                    .context("filmstrip worker failed")??;
            let p = out_dir.join(format!("{unique}.filmstrip.png"));
            write_atomic(&p, &strip_png).await?;
            files.push(p.clone());
            Some(p)
        } else {
            None
        };

        let mut structured = serde_json::json!({
            "source_kind": source_kind,
            "frame_count": bundle.frames.len(),
            "duration_ms": bundle.duration_ms,
            "timestamps_ms": bundle.timestamps_ms,
            "frame_paths": frame_paths,
        });
        if let Some(ref gp) = gif_path {
            structured["gif_path"] = serde_json::Value::String(gp.display().to_string());
        }
        if let Some(ref fp) = filmstrip_path {
            structured["filmstrip_path"] = serde_json::Value::String(fp.display().to_string());
        }
        if let Some(ref lottie) = bundle.lottie {
            structured["lottie"] = serde_json::to_value(lottie)?;
        }

        let summary = format!(
            "svg_frames ok ({source_kind}) · {} frames over {} ms{}",
            bundle.frames.len(),
            bundle.duration_ms,
            filmstrip_path
                .as_ref()
                .map(|p| format!(" · filmstrip {}", p.display()))
                .unwrap_or_default()
        );

        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: Some(structured),
            files,
        })
    }
}

async fn read_text_file(path: &std::path::Path, tool_name: &str) -> Result<String, String> {
    if !path.is_absolute() {
        return Err(format!(
            "{tool_name}: path must be absolute (got {})",
            path.display()
        ));
    }
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|e| format!("{tool_name}: {}: {e}", path.display()))?;
    if meta.len() > MAX_SVG_BYTES {
        return Err(format!(
            "{tool_name}: {} is {} bytes (limit {MAX_SVG_BYTES})",
            path.display(),
            meta.len()
        ));
    }
    tokio::fs::read_to_string(path)
        .await
        .map_err(|e| format!("{tool_name}: {}: {e}", path.display()))
}
