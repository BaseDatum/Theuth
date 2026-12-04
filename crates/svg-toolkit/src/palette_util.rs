//! OKLCH palette generation, color resolution, and WCAG 2.1 contrast checking.

use std::collections::BTreeMap;

use palette::{FromColor, IntoColor, LinSrgb, Oklch, Srgb};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A color entry in a palette: either a CSS/hex color string or an OKLCH specification.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ColorSpec {
    /// CSS color string (e.g. `"#2563eb"`, `"currentColor"`, `"none"`, `"url(#grad)"`).
    Css(String),
    /// Perceptual OKLCH color (`l` in `0.0..=1.0`, `c` in `0.0..=0.4`, `h` in degrees `0.0..=360.0`).
    Oklch {
        /// Lightness in `0.0..=1.0`.
        l: f32,
        /// Chroma (typically `0.0..=0.37`).
        c: f32,
        /// Hue angle in degrees (`0.0..=360.0`).
        h: f32,
        /// Optional alpha in `0.0..=1.0`.
        #[serde(default)]
        alpha: Option<f32>,
    },
}

/// A WCAG 2.1 contrast check requested in `svg_build`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ContrastCheckSpec {
    /// Foreground color (hex, named CSS, or `$palette_key`).
    pub fg: String,
    /// Background color (hex, named CSS, or `$palette_key`).
    pub bg: String,
    /// Optional human label for this pair (e.g. `"label-on-badge"`).
    #[serde(default)]
    pub label: Option<String>,
}

/// Result of a WCAG 2.1 contrast check.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ContrastCheckReport {
    /// Optional human label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Resolved foreground hex color.
    pub fg: String,
    /// Resolved background hex color.
    pub bg: String,
    /// WCAG 2.1 contrast ratio (`1.0..=21.0`), rounded to 2 decimal places.
    pub ratio: f64,
    /// Passes WCAG AA for normal text (≥ 4.5:1).
    pub aa_normal: bool,
    /// Passes WCAG AA for large text / UI graphics (≥ 3.0:1).
    pub aa_large_or_ui: bool,
    /// Passes WCAG AAA for normal text (≥ 7.0:1).
    pub aaa_normal: bool,
}

/// Resolved palette entry with both hex and OKLCH coordinates.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedPaletteColor {
    /// Hex color string (`#rrggbb` or `#rrggbbaa`).
    pub hex: String,
    /// OKLCH lightness (`0.0..=1.0`).
    pub l: f32,
    /// OKLCH chroma.
    pub c: f32,
    /// OKLCH hue in degrees.
    pub h: f32,
}

/// Convert OKLCH `(l, c, h)` to clamped sRGB hex string (`#rrggbb` or `#rrggbbaa`),
/// gently reducing chroma if out of sRGB gamut so the hue and lightness stay true.
pub fn oklch_to_hex(l: f32, c: f32, h: f32, alpha: Option<f32>) -> (String, [u8; 3]) {
    let l = l.clamp(0.0, 1.0);
    let mut chroma = c.max(0.0);
    // Binary-search chroma down into the sRGB gamut if needed.
    let in_gamut = |ch: f32| -> (bool, Srgb<f32>) {
        let srgb: Srgb<f32> = Srgb::from_color(Oklch::new(l, ch, h));
        let ok = (0.0..=1.0).contains(&srgb.red)
            && (0.0..=1.0).contains(&srgb.green)
            && (0.0..=1.0).contains(&srgb.blue);
        (ok, srgb)
    };
    let (ok, mut srgb) = in_gamut(chroma);
    if !ok && chroma > 0.0 {
        let mut lo = 0.0_f32;
        let mut hi = chroma;
        for _ in 0..16 {
            let mid = (lo + hi) * 0.5;
            if in_gamut(mid).0 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        chroma = lo;
        srgb = in_gamut(chroma).1;
    }
    let r = (srgb.red.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (srgb.green.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (srgb.blue.clamp(0.0, 1.0) * 255.0).round() as u8;
    let hex = match alpha {
        Some(a) if a < 0.999 => {
            let au = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
            format!("#{r:02x}{g:02x}{b:02x}{au:02x}")
        }
        _ => format!("#{r:02x}{g:02x}{b:02x}"),
    };
    (hex, [r, g, b])
}

/// Convert sRGB 8-bit triple to OKLCH `(l, c, h)`.
pub fn rgb_to_oklch(rgb: [u8; 3]) -> (f32, f32, f32) {
    let srgb = Srgb::new(
        rgb[0] as f32 / 255.0,
        rgb[1] as f32 / 255.0,
        rgb[2] as f32 / 255.0,
    );
    let oklch: Oklch<f32> = srgb.into_color();
    let mut hue = oklch.hue.into_positive_degrees();
    if !hue.is_finite() {
        hue = 0.0;
    }
    (
        (oklch.l * 1000.0).round() / 1000.0,
        (oklch.chroma * 1000.0).round() / 1000.0,
        (hue * 10.0).round() / 10.0,
    )
}

/// Parse a `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(r,g,b)`, `oklch(l c h)`, or basic named CSS color
/// into `[r, g, b]`.
pub fn parse_rgb(input: &str) -> Option<[u8; 3]> {
    let s = input.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some([r, g, b])
            }
            6 | 8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some([r, g, b])
            }
            _ => None,
        };
    }
    if let Some(inner) = s
        .strip_prefix("oklch(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split_whitespace().collect();
        if parts.len() >= 3 {
            let l_raw = parts[0];
            let l = if let Some(pct) = l_raw.strip_suffix('%') {
                pct.parse::<f32>().ok()? / 100.0
            } else {
                l_raw.parse::<f32>().ok()?
            };
            let c = parts[1].parse::<f32>().ok()?;
            let h = parts[2]
                .trim_end_matches("deg")
                .parse::<f32>()
                .ok()?;
            return Some(oklch_to_hex(l, c, h, None).1);
        }
    }
    if let Ok(c) = s.parse::<svgtypes::Color>() {
        return Some([c.red, c.green, c.blue]);
    }
    None
}

/// Resolve a map of named [`ColorSpec`]s into hex strings and OKLCH metadata.
pub fn resolve_palette(
    palette_map: &BTreeMap<String, ColorSpec>,
) -> BTreeMap<String, ResolvedPaletteColor> {
    let mut out = BTreeMap::new();
    for (k, spec) in palette_map {
        match spec {
            ColorSpec::Oklch { l, c, h, alpha } => {
                let (hex, rgb) = oklch_to_hex(*l, *c, *h, *alpha);
                let (rl, rc, rh) = rgb_to_oklch(rgb);
                out.insert(
                    k.clone(),
                    ResolvedPaletteColor {
                        hex,
                        l: rl,
                        c: rc,
                        h: rh,
                    },
                );
            }
            ColorSpec::Css(raw) => {
                if let Some(rgb) = parse_rgb(raw) {
                    let (rl, rc, rh) = rgb_to_oklch(rgb);
                    let hex = if raw.trim().starts_with("oklch(") {
                        format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
                    } else {
                        raw.trim().to_owned()
                    };
                    out.insert(
                        k.clone(),
                        ResolvedPaletteColor {
                            hex,
                            l: rl,
                            c: rc,
                            h: rh,
                        },
                    );
                } else {
                    out.insert(
                        k.clone(),
                        ResolvedPaletteColor {
                            hex: raw.trim().to_owned(),
                            l: 0.0,
                            c: 0.0,
                            h: 0.0,
                        },
                    );
                }
            }
        }
    }
    out
}

/// Resolve a color reference: `$name` looks up `palette`; `oklch(...)` converts to `#rrggbb`;
/// everything else passes through unchanged.
pub fn resolve_color(raw: &str, palette: &BTreeMap<String, ResolvedPaletteColor>) -> String {
    let trimmed = raw.trim();
    if let Some(token) = trimmed.strip_prefix('$')
        && let Some(entry) = palette.get(token)
    {
        return entry.hex.clone();
    }
    if trimmed.starts_with("oklch(")
        && let Some(rgb) = parse_rgb(trimmed)
    {
        return format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
    }
    trimmed.to_owned()
}

/// Relative luminance per WCAG 2.1 using `palette`'s linear sRGB conversion.
pub fn relative_luminance(rgb: [u8; 3]) -> f64 {
    let srgb = Srgb::new(
        rgb[0] as f64 / 255.0,
        rgb[1] as f64 / 255.0,
        rgb[2] as f64 / 255.0,
    );
    let lin: LinSrgb<f64> = srgb.into_linear();
    0.2126 * lin.red + 0.7152 * lin.green + 0.0722 * lin.blue
}

/// Compute WCAG 2.1 contrast ratio (`1.0..=21.0`) between two 8-bit sRGB colors.
pub fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Evaluate a list of [`ContrastCheckSpec`]s against the resolved palette.
pub fn evaluate_contrast_checks(
    checks: &[ContrastCheckSpec],
    palette: &BTreeMap<String, ResolvedPaletteColor>,
) -> Result<Vec<ContrastCheckReport>, String> {
    let mut reports = Vec::with_capacity(checks.len());
    for c in checks {
        let fg_str = resolve_color(&c.fg, palette);
        let bg_str = resolve_color(&c.bg, palette);
        let fg_rgb = parse_rgb(&fg_str)
            .ok_or_else(|| format!("contrast check: cannot parse fg color '{fg_str}'"))?;
        let bg_rgb = parse_rgb(&bg_str)
            .ok_or_else(|| format!("contrast check: cannot parse bg color '{bg_str}'"))?;
        let ratio = contrast_ratio(fg_rgb, bg_rgb);
        let rounded = (ratio * 100.0).round() / 100.0;
        reports.push(ContrastCheckReport {
            label: c.label.clone(),
            fg: format!("#{:02x}{:02x}{:02x}", fg_rgb[0], fg_rgb[1], fg_rgb[2]),
            bg: format!("#{:02x}{:02x}{:02x}", bg_rgb[0], bg_rgb[1], bg_rgb[2]),
            ratio: rounded,
            aa_normal: ratio >= 4.5,
            aa_large_or_ui: ratio >= 3.0,
            aaa_normal: ratio >= 7.0,
        });
    }
    Ok(reports)
}
