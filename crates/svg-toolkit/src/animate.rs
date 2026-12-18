//! Declarative SVG animation generator (`svg_animate`): injects CSS `@keyframes` or SMIL
//! `<animate>`/`<animateTransform>` animations (`draw_on`, `fade`, `scale`, `rotate`,
//! `translate`, `path_morph`, and `stagger`) into an existing SVG, and embeds normalized
//! animation metadata so `svg_frames` can render exact headless frames.

use std::fmt::Write as _;
use std::path::PathBuf;

use anyhow::{Context as _, anyhow};
use kurbo::{BezPath, Circle, Ellipse, PathEl, Rect, RoundedRect, Shape};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::build::{escape_xml, fmt_num};
use crate::io::{
    MAX_PREVIEW_EDGE, load_svg_input, pick_stem, rasterize_preview_png, session_out_dir,
    unique_stem, write_atomic,
};

/// Animation output mode (`css` `@keyframes` or `smil` SVG elements).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AnimationMode {
    /// Inject a `<style>` block with CSS `@keyframes` (default).
    #[default]
    Css,
    /// Inject native SVG SMIL `<animate>` / `<animateTransform>` child elements.
    Smil,
}

/// Iteration count for an animation track.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum IterationCount {
    /// Finite repeat count (e.g. `1`, `3`).
    Count(f64),
    /// Keyword (`"infinite"`).
    Keyword(String),
}

impl Default for IterationCount {
    fn default() -> Self {
        Self::Keyword("infinite".to_owned())
    }
}

impl IterationCount {
    pub(crate) fn as_css(&self) -> String {
        match self {
            Self::Count(n) => fmt_num((*n).max(0.0)),
            Self::Keyword(k) => k.trim().to_owned(),
        }
    }

    pub(crate) fn as_smil(&self) -> String {
        match self {
            Self::Count(n) => fmt_num((*n).max(0.0)),
            Self::Keyword(k) if k.eq_ignore_ascii_case("infinite") => "indefinite".to_owned(),
            Self::Keyword(k) => k.trim().to_owned(),
        }
    }
}

/// Direction of animation playback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AnimDirection {
    /// Forward 0 → 100% (default).
    #[default]
    Normal,
    /// Reverse 100% → 0.
    Reverse,
    /// Forward then backward on alternating cycles.
    Alternate,
    /// Backward then forward on alternating cycles.
    AlternateReverse,
}

impl AnimDirection {
    pub(crate) fn as_css(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Reverse => "reverse",
            Self::Alternate => "alternate",
            Self::AlternateReverse => "alternate-reverse",
        }
    }
}

/// Specific effect applied by an [`AnimationTrack`].
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnimationKind {
    /// Draw-on stroke reveal using `stroke-dasharray` / `stroke-dashoffset`.
    DrawOn {
        /// Optional explicit path length override (auto-computed from geometry when omitted).
        #[serde(default)]
        path_length: Option<f64>,
        /// Reverse draw direction (erases instead of revealing; default `false`).
        #[serde(default)]
        reverse: bool,
    },
    /// Opacity fade.
    Fade {
        /// Starting opacity (`0.0..=1.0`, default `0.0`).
        #[serde(default)]
        from: f64,
        /// Ending opacity (`0.0..=1.0`, default `1.0`).
        #[serde(default = "default_one_f64")]
        to: f64,
    },
    /// Scale transform animation.
    Scale {
        /// Starting uniform scale (default `0.85`).
        #[serde(default = "default_scale_from")]
        from: f64,
        /// Ending uniform scale (default `1.0`).
        #[serde(default = "default_one_f64")]
        to: f64,
        /// Optional pivot `[cx, cy]` in viewBox units.
        #[serde(default)]
        origin: Option<[f64; 2]>,
    },
    /// Rotation transform animation.
    Rotate {
        /// Starting angle in degrees (default `0.0`).
        #[serde(default)]
        from_deg: f64,
        /// Ending angle in degrees (default `360.0`).
        #[serde(default = "default_360")]
        to_deg: f64,
        /// Optional pivot `[cx, cy]` in viewBox units.
        #[serde(default)]
        origin: Option<[f64; 2]>,
    },
    /// Translation transform animation.
    Translate {
        /// Starting offset `[dx, dy]` (default `[0, 0]`).
        #[serde(default)]
        from: [f64; 2],
        /// Ending offset `[dx, dy]`.
        to: [f64; 2],
    },
    /// Morph between two or more structurally compatible SVG path `d` strings.
    PathMorph {
        /// Ordered path `d` keyframes (≥ 2, must have identical command types & counts).
        paths: Vec<String>,
    },
}

fn default_one_f64() -> f64 {
    1.0
}
fn default_scale_from() -> f64 {
    0.85
}
fn default_360() -> f64 {
    360.0
}
fn default_duration_ms() -> u64 {
    1000
}
fn default_easing() -> String {
    "ease-in-out".to_owned()
}
fn default_fill_mode() -> String {
    "both".to_owned()
}

/// A single animation track targeting one or more SVG elements.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct AnimationTrack {
    /// Element selector: `#id`, `.class`, tag name (e.g. `"path"`, `"circle"`), or `"*"` for all shapes.
    pub target: String,
    /// Effect to animate.
    #[serde(flatten)]
    pub effect: AnimationKind,
    /// Duration per cycle in milliseconds (default `1000`).
    #[serde(default = "default_duration_ms")]
    pub duration_ms: u64,
    /// Initial delay in milliseconds (default `0`).
    #[serde(default)]
    pub delay_ms: u64,
    /// Optional stagger delay in milliseconds added per matched element (`index * stagger_ms`).
    #[serde(default)]
    pub stagger_ms: Option<u64>,
    /// CSS timing function (`"linear"`, `"ease"`, `"ease-in"`, `"ease-out"`, `"ease-in-out"`,
    /// or `"cubic-bezier(x1,y1,x2,y2)"`).
    #[serde(default = "default_easing")]
    pub easing: String,
    /// Repeat count or `"infinite"` (default `"infinite"`).
    #[serde(default)]
    pub iterations: IterationCount,
    /// Playback direction (`"normal"`, `"reverse"`, `"alternate"`, `"alternate-reverse"`).
    #[serde(default)]
    pub direction: AnimDirection,
    /// CSS fill mode (`"none"`, `"forwards"`, `"backwards"`, `"both"`).
    #[serde(default = "default_fill_mode")]
    pub fill_mode: String,
}

/// Declarative animation specification for `svg_animate`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SvgAnimateSpec {
    /// Animation encoding: `"css"` (`@keyframes`, default) or `"smil"` (`<animate>`).
    #[serde(default)]
    pub mode: AnimationMode,
    /// One or more animation tracks.
    pub tracks: Vec<AnimationTrack>,
}

/// Arguments for the `svg_animate` runtime tool.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SvgAnimateArgs {
    /// Inline SVG markup (mutually exclusive with `path`).
    #[serde(default)]
    pub svg: Option<String>,
    /// Absolute path to an `.svg` file (mutually exclusive with `svg`).
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Declarative animation specification.
    pub spec: SvgAnimateSpec,
    /// Optional output file stem.
    #[serde(default)]
    pub name: Option<String>,
}

/// Normalized per-element animation binding embedded in `<metadata id="theuth-anim-spec">`
/// so `svg_frames` can render exact frame snapshots with `resvg`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResolvedBinding {
    /// Target element `id`.
    pub element_id: String,
    /// Effect to evaluate.
    pub effect: AnimationKind,
    /// Effective path length (populated for `draw_on`).
    #[serde(default)]
    pub computed_length: Option<f64>,
    /// Effective origin `[cx, cy]` (populated for `scale` / `rotate`).
    #[serde(default)]
    pub computed_origin: Option<[f64; 2]>,
    /// Duration in ms.
    pub duration_ms: u64,
    /// Effective delay in ms (including stagger).
    pub delay_ms: u64,
    /// Timing function name.
    pub easing: String,
    /// Playback direction.
    pub direction: AnimDirection,
    /// Repeat count (`None` = infinite).
    pub repeat_count: Option<f64>,
}

/// Embedded animation metadata stored inside animated SVGs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EmbeddedAnimMeta {
    /// Total suggested cycle duration in milliseconds.
    pub total_duration_ms: u64,
    /// Per-element resolved animation bindings.
    pub bindings: Vec<ResolvedBinding>,
}

/// Output of [`animate_svg`].
#[derive(Clone, Debug)]
pub struct AnimateOutcome {
    /// Animated SVG markup.
    pub svg: String,
    /// Number of element-track bindings applied.
    pub bound_count: usize,
    /// Total animation duration in milliseconds.
    pub total_duration_ms: u64,
    /// Notes/warnings.
    pub notes: Vec<String>,
}

/// Validate that all paths in a `path_morph` track have compatible Bézier command sequences.
pub fn validate_morph_paths(paths: &[String]) -> anyhow::Result<Vec<BezPath>> {
    if paths.len() < 2 {
        return Err(anyhow!("path_morph requires at least 2 paths"));
    }
    let parsed: Vec<BezPath> = paths
        .iter()
        .enumerate()
        .map(|(i, d)| {
            BezPath::from_svg(d).map_err(|e| anyhow!("path_morph paths[{i}] invalid SVG path: {e}"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    let ref_els = parsed[0].elements();
    for (idx, bp) in parsed.iter().enumerate().skip(1) {
        let els = bp.elements();
        if els.len() != ref_els.len() {
            return Err(anyhow!(
                "path_morph paths[{idx}] has {} segments, expected {} to match paths[0]",
                els.len(),
                ref_els.len()
            ));
        }
        for (si, (a, b)) in ref_els.iter().zip(els.iter()).enumerate() {
            if std::mem::discriminant(a) != std::mem::discriminant(b) {
                return Err(anyhow!(
                    "path_morph paths[{idx}] segment {si} command mismatch ({a:?} vs {b:?})"
                ));
            }
        }
    }
    Ok(parsed)
}

/// Apply a declarative [`SvgAnimateSpec`] to an SVG string.
pub fn animate_svg(svg: &str, spec: &SvgAnimateSpec) -> anyhow::Result<AnimateOutcome> {
    if spec.tracks.is_empty() {
        return Err(anyhow!("svg_animate: `spec.tracks` must not be empty"));
    }

    // Pre-validate any path_morph tracks.
    for track in &spec.tracks {
        if let AnimationKind::PathMorph { paths } = &track.effect {
            validate_morph_paths(paths)?;
        }
    }

    // Parse XML with roxmltree to locate elements, compute path lengths/centers, and ensure IDs.
    let doc = roxmltree::Document::parse(svg).context("parse input svg xml")?;
    let root = doc.root_element();
    let root_center = default_viewbox_center(&root);

    // Collect drawable elements with their byte spans and existing attributes.
    struct ElemInfo {
        id: String,
        needs_id_attr: bool,
        tag: String,
        classes: Vec<String>,
        open_tag_end: usize,
        is_self_closing: bool,
        perimeter: f64,
        center: [f64; 2],
        has_dasharray: bool,
    }

    let mut elems = Vec::new();
    let mut auto_idx = 1usize;

    for node in doc.descendants().filter(|n| n.is_element()) {
        let tag = node.tag_name().name();
        if !matches!(
            tag,
            "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "g"
        ) {
            continue;
        }
        let range = node.range();
        let slice = &svg[range.start..range.end];
        let Some(gt_rel) = slice.find('>') else {
            continue;
        };
        let is_self_closing = gt_rel > 0 && slice.as_bytes()[gt_rel - 1] == b'/';
        let open_tag_end = range.start + gt_rel;

        let (id, needs_id_attr) = match node.attribute("id") {
            Some(existing) if !existing.trim().is_empty() => (existing.trim().to_owned(), false),
            _ => {
                let generated_id = format!("anim-el-{auto_idx}");
                auto_idx += 1;
                (generated_id, true)
            }
        };
        let classes = node
            .attribute("class")
            .map(|c| c.split_whitespace().map(ToOwned::to_owned).collect())
            .unwrap_or_default();
        let (perimeter, center) = estimate_elem_geometry(&node, root_center);
        let has_dasharray = node.attribute("stroke-dasharray").is_some();

        elems.push(ElemInfo {
            id,
            needs_id_attr,
            tag: tag.to_owned(),
            classes,
            open_tag_end,
            is_self_closing,
            perimeter,
            center,
            has_dasharray,
        });
    }

    let mut css_blocks = String::new();
    let mut smil_inserts: Vec<(usize, bool, String, String)> = Vec::new(); // (open_tag_end, self_closing, tag, smil_xml)
    let mut attr_inserts: Vec<(usize, String)> = Vec::new(); // (pos, attrs_to_add)
    let mut assigned_ids: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut assigned_dasharray: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut bindings = Vec::new();
    let mut notes = Vec::new();
    let mut max_end_ms = 0u64;

    for (track_idx, track) in spec.tracks.iter().enumerate() {
        let matched: Vec<usize> = elems
            .iter()
            .enumerate()
            .filter(|(_, e)| matches_selector(&track.target, &e.id, &e.tag, &e.classes))
            .map(|(i, _)| i)
            .collect();

        if matched.is_empty() {
            notes.push(format!(
                "track {track_idx} target '{}' matched 0 elements",
                track.target
            ));
            continue;
        }

        for (match_order, elem_idx) in matched.iter().enumerate() {
            let e = &elems[*elem_idx];
            if e.needs_id_attr && assigned_ids.insert(*elem_idx) {
                let insert_pos = if e.is_self_closing {
                    e.open_tag_end - 1
                } else {
                    e.open_tag_end
                };
                attr_inserts.push((insert_pos, format!(r#" id="{}""#, escape_xml(&e.id))));
            }

            let delay = track.delay_ms + track.stagger_ms.unwrap_or(0) * (match_order as u64);
            let dur = track.duration_ms.max(1);
            max_end_ms = max_end_ms.max(delay + dur);

            let repeat_count = match &track.iterations {
                IterationCount::Count(n) => Some(*n),
                IterationCount::Keyword(k) if k.eq_ignore_ascii_case("infinite") => None,
                IterationCount::Keyword(k) => k.parse::<f64>().ok(),
            };

            let computed_length = match &track.effect {
                AnimationKind::DrawOn { path_length, .. } => {
                    let len = path_length.unwrap_or(e.perimeter).max(1.0);
                    if !e.has_dasharray && assigned_dasharray.insert(*elem_idx) {
                        let insert_pos = if e.is_self_closing {
                            e.open_tag_end - 1
                        } else {
                            e.open_tag_end
                        };
                        attr_inserts.push((
                            insert_pos,
                            format!(
                                r#" stroke-dasharray="{}" stroke-dashoffset="{}""#,
                                fmt_num(len),
                                fmt_num(len)
                            ),
                        ));
                    }
                    Some(len)
                }
                _ => None,
            };

            let computed_origin = match &track.effect {
                AnimationKind::Scale { origin, .. } | AnimationKind::Rotate { origin, .. } => {
                    Some(origin.unwrap_or(e.center))
                }
                _ => None,
            };

            let kf_name = format!("theuth-anim-{track_idx}-{match_order}");

            match spec.mode {
                AnimationMode::Css => {
                    emit_css_rule(
                        &mut css_blocks,
                        &kf_name,
                        &e.id,
                        &track.effect,
                        computed_length,
                        computed_origin,
                        dur,
                        delay,
                        &track.easing,
                        &track.iterations,
                        track.direction,
                        &track.fill_mode,
                    )?;
                }
                AnimationMode::Smil => {
                    let smil = build_smil_element(
                        &track.effect,
                        computed_length,
                        computed_origin,
                        dur,
                        delay,
                        &track.iterations,
                        track.direction,
                    )?;
                    smil_inserts.push((e.open_tag_end, e.is_self_closing, e.tag.clone(), smil));
                }
            }

            bindings.push(ResolvedBinding {
                element_id: e.id.clone(),
                effect: track.effect.clone(),
                computed_length,
                computed_origin,
                duration_ms: dur,
                delay_ms: delay,
                easing: track.easing.clone(),
                direction: track.direction,
                repeat_count,
            });
        }
    }

    let total_duration_ms = max_end_ms.max(1000);
    let meta = EmbeddedAnimMeta {
        total_duration_ms,
        bindings: bindings.clone(),
    };
    let meta_json = serde_json::to_string(&meta)?;

    // Rebuild the SVG text applying byte-offset edits from right to left so offsets stay valid.
    let mut edits: Vec<(usize, usize, String)> = Vec::new(); // (start, end, replacement)

    for (pos, attr_str) in attr_inserts {
        edits.push((pos, pos, attr_str));
    }

    // Group SMIL inserts by open_tag_end so multiple tracks on one self-closing element merge cleanly.
    let mut smil_by_pos: std::collections::BTreeMap<usize, (bool, String, Vec<String>)> =
        std::collections::BTreeMap::new();
    for (pos, self_closing, tag, xml) in smil_inserts {
        let entry = smil_by_pos
            .entry(pos)
            .or_insert_with(|| (self_closing, tag, Vec::new()));
        entry.2.push(xml);
    }
    for (open_tag_end, (self_closing, tag, snippets)) in smil_by_pos {
        let joined = snippets.join("\n    ");
        if self_closing {
            // Replace `/>` with `>\n    <animate .../>\n  </tag>`.
            edits.push((
                open_tag_end - 1,
                open_tag_end + 1,
                format!(">\n    {joined}\n  </{tag}>"),
            ));
        } else {
            // Insert right after `>`.
            edits.push((
                open_tag_end + 1,
                open_tag_end + 1,
                format!("\n    {joined}"),
            ));
        }
    }

    // Sort edits descending by start offset (and descending by end offset) so splices don't collide.
    edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut animated = svg.to_owned();
    for (start, end, repl) in edits {
        animated.replace_range(start..end, &repl);
    }

    // Inject <style> (for CSS mode) and <metadata id="theuth-anim-spec"> right after `<svg ...>`.
    let svg_open_end = animated
        .find("<svg")
        .and_then(|s| animated[s..].find('>').map(|o| s + o + 1))
        .ok_or_else(|| anyhow!("could not find opening <svg> tag"))?;

    let mut header_inject = String::new();
    if !css_blocks.is_empty() {
        writeln!(
            header_inject,
            "\n  <style><![CDATA[\n{css_blocks}  ]]></style>"
        )?;
    }
    writeln!(
        header_inject,
        r#"  <metadata id="theuth-anim-spec"><![CDATA[{meta_json}]]></metadata>"#
    )?;
    animated.insert_str(svg_open_end, &header_inject);

    Ok(AnimateOutcome {
        svg: animated,
        bound_count: bindings.len(),
        total_duration_ms,
        notes,
    })
}

fn matches_selector(selector: &str, id: &str, tag: &str, classes: &[String]) -> bool {
    let sel = selector.trim();
    if sel == "*" {
        return tag != "g";
    }
    if let Some(want_id) = sel.strip_prefix('#') {
        return id == want_id;
    }
    if let Some(want_cls) = sel.strip_prefix('.') {
        return classes.iter().any(|c| c == want_cls);
    }
    tag.eq_ignore_ascii_case(sel)
}

fn default_viewbox_center(root: &roxmltree::Node<'_, '_>) -> [f64; 2] {
    if let Some(vb) = root.attribute("viewBox") {
        let nums: Vec<f64> = vb
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f64>().ok())
            .collect();
        if nums.len() == 4 {
            return [nums[0] + nums[2] * 0.5, nums[1] + nums[3] * 0.5];
        }
    }
    let w = root
        .attribute("width")
        .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
        .unwrap_or(24.0);
    let h = root
        .attribute("height")
        .and_then(|s| s.trim_end_matches("px").parse::<f64>().ok())
        .unwrap_or(24.0);
    [w * 0.5, h * 0.5]
}

fn estimate_elem_geometry(
    node: &roxmltree::Node<'_, '_>,
    fallback_center: [f64; 2],
) -> (f64, [f64; 2]) {
    let attr_f = |k: &str| node.attribute(k).and_then(|s| s.trim().parse::<f64>().ok());
    let bp_opt = match node.tag_name().name() {
        "path" => node.attribute("d").and_then(|d| BezPath::from_svg(d).ok()),
        "rect" => {
            let x = attr_f("x").unwrap_or(0.0);
            let y = attr_f("y").unwrap_or(0.0);
            let w = attr_f("width").unwrap_or(0.0);
            let h = attr_f("height").unwrap_or(0.0);
            let rx = attr_f("rx").unwrap_or(0.0);
            Some(if rx > 0.0 {
                RoundedRect::new(x, y, x + w, y + h, rx).to_path(0.1)
            } else {
                Rect::new(x, y, x + w, y + h).to_path(0.1)
            })
        }
        "circle" => {
            let cx = attr_f("cx").unwrap_or(0.0);
            let cy = attr_f("cy").unwrap_or(0.0);
            let r = attr_f("r").unwrap_or(0.0);
            Some(Circle::new((cx, cy), r).to_path(0.1))
        }
        "ellipse" => {
            let cx = attr_f("cx").unwrap_or(0.0);
            let cy = attr_f("cy").unwrap_or(0.0);
            let rx = attr_f("rx").unwrap_or(0.0);
            let ry = attr_f("ry").unwrap_or(0.0);
            Some(Ellipse::new((cx, cy), (rx, ry), 0.0).to_path(0.1))
        }
        "line" => {
            let x1 = attr_f("x1").unwrap_or(0.0);
            let y1 = attr_f("y1").unwrap_or(0.0);
            let x2 = attr_f("x2").unwrap_or(0.0);
            let y2 = attr_f("y2").unwrap_or(0.0);
            let mut p = BezPath::new();
            p.move_to((x1, y1));
            p.line_to((x2, y2));
            Some(p)
        }
        "polyline" | "polygon" => node.attribute("points").map(|pts| {
            let nums: Vec<f64> = pts
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse::<f64>().ok())
                .collect();
            let mut p = BezPath::new();
            for (i, pair) in nums.as_chunks::<2>().0.iter().enumerate() {
                if i == 0 {
                    p.move_to((pair[0], pair[1]));
                } else {
                    p.line_to((pair[0], pair[1]));
                }
            }
            if node.tag_name().name() == "polygon" {
                p.close_path();
            }
            p
        }),
        _ => None,
    };

    if let Some(bp) = bp_opt {
        let perim = bp.perimeter(0.1).max(1.0);
        let bb = bp.bounding_box();
        let center = if bb.width().is_finite() && bb.height().is_finite() {
            [(bb.x0 + bb.x1) * 0.5, (bb.y0 + bb.y1) * 0.5]
        } else {
            fallback_center
        };
        (perim, center)
    } else {
        (100.0, fallback_center)
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_css_rule(
    out: &mut String,
    kf_name: &str,
    elem_id: &str,
    effect: &AnimationKind,
    computed_length: Option<f64>,
    computed_origin: Option<[f64; 2]>,
    duration_ms: u64,
    delay_ms: u64,
    easing: &str,
    iterations: &IterationCount,
    direction: AnimDirection,
    fill_mode: &str,
) -> anyhow::Result<()> {
    writeln!(out, "    @keyframes {kf_name} {{")?;
    match effect {
        AnimationKind::DrawOn { reverse, .. } => {
            let len = computed_length.unwrap_or(100.0);
            let (from, to) = if *reverse { (0.0, len) } else { (len, 0.0) };
            writeln!(out, "      0% {{ stroke-dashoffset: {}; }}", fmt_num(from))?;
            writeln!(out, "      100% {{ stroke-dashoffset: {}; }}", fmt_num(to))?;
        }
        AnimationKind::Fade { from, to } => {
            writeln!(out, "      0% {{ opacity: {}; }}", fmt_num(*from))?;
            writeln!(out, "      100% {{ opacity: {}; }}", fmt_num(*to))?;
        }
        AnimationKind::Scale { from, to, .. } => {
            writeln!(out, "      0% {{ transform: scale({}); }}", fmt_num(*from))?;
            writeln!(out, "      100% {{ transform: scale({}); }}", fmt_num(*to))?;
        }
        AnimationKind::Rotate {
            from_deg, to_deg, ..
        } => {
            writeln!(
                out,
                "      0% {{ transform: rotate({}deg); }}",
                fmt_num(*from_deg)
            )?;
            writeln!(
                out,
                "      100% {{ transform: rotate({}deg); }}",
                fmt_num(*to_deg)
            )?;
        }
        AnimationKind::Translate { from, to } => {
            writeln!(
                out,
                "      0% {{ transform: translate({}px, {}px); }}",
                fmt_num(from[0]),
                fmt_num(from[1])
            )?;
            writeln!(
                out,
                "      100% {{ transform: translate({}px, {}px); }}",
                fmt_num(to[0]),
                fmt_num(to[1])
            )?;
        }
        AnimationKind::PathMorph { paths } => {
            let last = (paths.len() - 1).max(1) as f64;
            for (i, d) in paths.iter().enumerate() {
                let pct = (i as f64 / last) * 100.0;
                writeln!(out, r#"      {}% {{ d: path("{}"); }}"#, fmt_num(pct), d)?;
            }
        }
    }
    writeln!(out, "    }}")?;

    let origin_rule = match computed_origin {
        Some([cx, cy]) => format!(" transform-origin: {}px {}px;", fmt_num(cx), fmt_num(cy)),
        None => String::new(),
    };
    let dash_rule = match computed_length {
        Some(len) => format!(" stroke-dasharray: {};", fmt_num(len)),
        None => String::new(),
    };
    writeln!(
        out,
        "    #{elem_id} {{{origin_rule}{dash_rule} animation: {kf_name} {duration_ms}ms {easing} {delay_ms}ms {} {} {fill_mode}; }}",
        iterations.as_css(),
        direction.as_css()
    )?;
    Ok(())
}

fn build_smil_element(
    effect: &AnimationKind,
    computed_length: Option<f64>,
    computed_origin: Option<[f64; 2]>,
    duration_ms: u64,
    delay_ms: u64,
    iterations: &IterationCount,
    direction: AnimDirection,
) -> anyhow::Result<String> {
    let dur = format!("{}s", fmt_num(duration_ms as f64 / 1000.0));
    let begin = format!("{}s", fmt_num(delay_ms as f64 / 1000.0));
    let repeat = iterations.as_smil();
    let alt = matches!(
        direction,
        AnimDirection::Alternate | AnimDirection::AlternateReverse
    );

    let xml = match effect {
        AnimationKind::DrawOn { reverse, .. } => {
            let len = computed_length.unwrap_or(100.0);
            let (a, b) = if *reverse { (0.0, len) } else { (len, 0.0) };
            let values = if alt {
                format!("{};{};{}", fmt_num(a), fmt_num(b), fmt_num(a))
            } else {
                format!("{};{}", fmt_num(a), fmt_num(b))
            };
            format!(
                r#"<animate attributeName="stroke-dashoffset" values="{values}" dur="{dur}" begin="{begin}" repeatCount="{repeat}" fill="freeze"/>"#
            )
        }
        AnimationKind::Fade { from, to } => {
            let values = if alt {
                format!("{};{};{}", fmt_num(*from), fmt_num(*to), fmt_num(*from))
            } else {
                format!("{};{}", fmt_num(*from), fmt_num(*to))
            };
            format!(
                r#"<animate attributeName="opacity" values="{values}" dur="{dur}" begin="{begin}" repeatCount="{repeat}" fill="freeze"/>"#
            )
        }
        AnimationKind::Scale { from, to, .. } => {
            let values = if alt {
                format!("{};{};{}", fmt_num(*from), fmt_num(*to), fmt_num(*from))
            } else {
                format!("{};{}", fmt_num(*from), fmt_num(*to))
            };
            format!(
                r#"<animateTransform attributeName="transform" type="scale" additive="sum" values="{values}" dur="{dur}" begin="{begin}" repeatCount="{repeat}" fill="freeze"/>"#
            )
        }
        AnimationKind::Rotate {
            from_deg, to_deg, ..
        } => {
            let [cx, cy] = computed_origin.unwrap_or([0.0, 0.0]);
            let a = format!("{} {} {}", fmt_num(*from_deg), fmt_num(cx), fmt_num(cy));
            let b = format!("{} {} {}", fmt_num(*to_deg), fmt_num(cx), fmt_num(cy));
            let values = if alt {
                format!("{a};{b};{a}")
            } else {
                format!("{a};{b}")
            };
            format!(
                r#"<animateTransform attributeName="transform" type="rotate" additive="sum" values="{values}" dur="{dur}" begin="{begin}" repeatCount="{repeat}" fill="freeze"/>"#
            )
        }
        AnimationKind::Translate { from, to } => {
            let a = format!("{} {}", fmt_num(from[0]), fmt_num(from[1]));
            let b = format!("{} {}", fmt_num(to[0]), fmt_num(to[1]));
            let values = if alt {
                format!("{a};{b};{a}")
            } else {
                format!("{a};{b}")
            };
            format!(
                r#"<animateTransform attributeName="transform" type="translate" additive="sum" values="{values}" dur="{dur}" begin="{begin}" repeatCount="{repeat}" fill="freeze"/>"#
            )
        }
        AnimationKind::PathMorph { paths } => {
            let values = paths
                .iter()
                .map(|p| escape_xml(p))
                .collect::<Vec<_>>()
                .join(";");
            format!(
                r#"<animate attributeName="d" values="{values}" dur="{dur}" begin="{begin}" repeatCount="{repeat}" fill="freeze"/>"#
            )
        }
    };
    Ok(xml)
}

/// Linearly interpolate between two structurally compatible [`BezPath`]s at `t` in `0.0..=1.0`.
pub fn interpolate_bezpaths(a: &BezPath, b: &BezPath, t: f64) -> BezPath {
    let lerp = |u: f64, v: f64| u + (v - u) * t;
    let lerp_pt =
        |p: kurbo::Point, q: kurbo::Point| kurbo::Point::new(lerp(p.x, q.x), lerp(p.y, q.y));
    let mut out = BezPath::new();
    for (ea, eb) in a.elements().iter().zip(b.elements().iter()) {
        match (ea, eb) {
            (PathEl::MoveTo(p), PathEl::MoveTo(q)) => out.move_to(lerp_pt(*p, *q)),
            (PathEl::LineTo(p), PathEl::LineTo(q)) => out.line_to(lerp_pt(*p, *q)),
            (PathEl::QuadTo(p1, p2), PathEl::QuadTo(q1, q2)) => {
                out.quad_to(lerp_pt(*p1, *q1), lerp_pt(*p2, *q2))
            }
            (PathEl::CurveTo(p1, p2, p3), PathEl::CurveTo(q1, q2, q3)) => {
                out.curve_to(lerp_pt(*p1, *q1), lerp_pt(*p2, *q2), lerp_pt(*p3, *q3))
            }
            (PathEl::ClosePath, PathEl::ClosePath) => out.close_path(),
            _ => out.push(*ea),
        }
    }
    out
}

/// The `svg_animate` runtime tool.
pub struct SvgAnimateTool;

#[async_trait::async_trait]
impl Tool for SvgAnimateTool {
    const NAME: &'static str = "svg_animate";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = SvgAnimateArgs;

    fn description(&self) -> String {
        "Add CSS `@keyframes` or SMIL animations to an SVG using a declarative spec: `draw_on` \
         (stroke-dashoffset with automatic path length), `fade`, `scale`, `rotate`, `translate`, \
         `path_morph` (validated compatible Bézier paths), and per-element `stagger_ms`. Writes \
         the animated `.svg` and a preview PNG, ready to inspect with `svg_frames`."
            .to_owned()
    }

    async fn call(&self, args: SvgAnimateArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let (svg, src_path) = match load_svg_input(args.svg, args.path, "svg_animate").await {
            Ok(v) => v,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let spec = args.spec;
        let svg_clone = svg.clone();
        let outcome = tokio::task::spawn_blocking(move || animate_svg(&svg_clone, &spec))
            .await
            .context("svg_animate worker failed")?;

        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => return Ok(ToolOutput::err(format!("svg_animate: {e:#}"))),
        };

        let svg_bytes = outcome.svg.as_bytes().to_vec();
        let (png, width, height) = match tokio::task::spawn_blocking(move || {
            rasterize_preview_png(&svg_bytes, MAX_PREVIEW_EDGE)
        })
        .await
        .context("svg_animate preview failed")?
        {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(format!("svg_animate preview: {e:#}"))),
        };

        let out_dir = session_out_dir(&cx);
        let fallback_name = src_path
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .map(|s| format!("{s}-animated"));
        let stem = pick_stem(
            args.name.as_deref().or(fallback_name.as_deref()),
            outcome.svg.as_bytes(),
            "anim",
        );
        let unique = unique_stem(&out_dir, &stem, &["svg", "png"]).await;
        let svg_path = out_dir.join(format!("{unique}.svg"));
        let png_path = out_dir.join(format!("{unique}.preview.png"));

        write_atomic(&svg_path, outcome.svg.as_bytes()).await?;
        write_atomic(&png_path, &png).await?;

        let structured = serde_json::json!({
            "svg_path": svg_path.display().to_string(),
            "preview_path": png_path.display().to_string(),
            "bytes": outcome.svg.len(),
            "bound_count": outcome.bound_count,
            "total_duration_ms": outcome.total_duration_ms,
            "preview_width": width,
            "preview_height": height,
            "notes": outcome.notes,
        });

        let summary = format!(
            "svg_animate ok · {} ({} bindings, {} ms) · preview {}",
            svg_path.display(),
            outcome.bound_count,
            outcome.total_duration_ms,
            png_path.display()
        );

        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: Some(structured),
            files: vec![png_path],
        })
    }
}
