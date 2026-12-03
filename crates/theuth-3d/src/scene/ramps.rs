//! Shared 256-entry colour ramps and hex parsing (design §4.2, contract §2).
//!
//! The exact same control-point stops and integer-rounded interpolation are mirrored
//! in `crates/desktop/ui/src/components/model3d/theme.ts` so Rust and TypeScript
//! produce identical 256-entry sRGB tables.

use std::sync::LazyLock;

use crate::scene::{Color, Ramp, ValueField};

const VIRIDIS_STOPS: &[[u8; 3]] = &[
    [68, 1, 84],
    [72, 40, 120],
    [62, 73, 137],
    [49, 104, 142],
    [38, 130, 142],
    [31, 158, 137],
    [53, 183, 121],
    [110, 206, 88],
    [181, 222, 43],
    [253, 231, 37],
];

const MAGMA_STOPS: &[[u8; 3]] = &[
    [0, 0, 4],
    [24, 15, 61],
    [68, 15, 118],
    [114, 31, 129],
    [159, 47, 127],
    [205, 64, 113],
    [241, 96, 93],
    [253, 150, 104],
    [254, 202, 141],
    [252, 253, 191],
];

const COOLWARM_STOPS: &[[u8; 3]] = &[
    [59, 76, 192],
    [103, 136, 238],
    [154, 187, 255],
    [201, 215, 240],
    [221, 220, 220],
    [242, 203, 183],
    [247, 168, 137],
    [226, 105, 82],
    [180, 4, 38],
];

const BLUES_STOPS: &[[u8; 3]] = &[
    [247, 251, 255],
    [222, 235, 247],
    [198, 219, 239],
    [158, 202, 225],
    [107, 174, 214],
    [66, 146, 198],
    [33, 113, 181],
    [8, 81, 156],
    [8, 48, 107],
];

const GREYS_STOPS: &[[u8; 3]] = &[
    [247, 247, 247],
    [217, 217, 217],
    [189, 189, 189],
    [150, 150, 150],
    [115, 115, 115],
    [82, 82, 82],
    [37, 37, 37],
    [0, 0, 0],
];

fn build_lut(stops: &[[u8; 3]]) -> [[u8; 3]; 256] {
    let mut table = [[0u8; 3]; 256];
    let last = (stops.len() - 1) as f64;
    for (i, slot) in table.iter_mut().enumerate() {
        let t = (i as f64) / 255.0;
        let scaled = t * last;
        let idx = (scaled.floor() as usize).min(stops.len() - 2);
        let frac = scaled - (idx as f64);
        let a = stops[idx];
        let b = stops[idx + 1];
        for c in 0..3 {
            let v = f64::from(a[c]) + (f64::from(b[c]) - f64::from(a[c])) * frac;
            slot[c] = v.round().clamp(0.0, 255.0) as u8;
        }
    }
    table
}

static VIRIDIS_LUT: LazyLock<[[u8; 3]; 256]> = LazyLock::new(|| build_lut(VIRIDIS_STOPS));
static MAGMA_LUT: LazyLock<[[u8; 3]; 256]> = LazyLock::new(|| build_lut(MAGMA_STOPS));
static COOLWARM_LUT: LazyLock<[[u8; 3]; 256]> = LazyLock::new(|| build_lut(COOLWARM_STOPS));
static BLUES_LUT: LazyLock<[[u8; 3]; 256]> = LazyLock::new(|| build_lut(BLUES_STOPS));
static GREYS_LUT: LazyLock<[[u8; 3]; 256]> = LazyLock::new(|| build_lut(GREYS_STOPS));

/// Return the 256-entry sRGB lookup table for `ramp`.
pub fn ramp_lut(ramp: Ramp) -> &'static [[u8; 3]; 256] {
    match ramp {
        Ramp::Viridis => &VIRIDIS_LUT,
        Ramp::Magma => &MAGMA_LUT,
        Ramp::Coolwarm => &COOLWARM_LUT,
        Ramp::Blues => &BLUES_LUT,
        Ramp::Greys => &GREYS_LUT,
    }
}

/// Sample `ramp` at normalized `t` in `[0.0, 1.0]`, returning sRGB `[r, g, b]` bytes.
pub fn sample_ramp_u8(ramp: Ramp, t: f64) -> [u8; 3] {
    let clamped = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let idx = (clamped * 255.0).round() as usize;
    ramp_lut(ramp)[idx.min(255)]
}

/// Sample `ramp` at normalized `t` in `[0.0, 1.0]`, returning normalized sRGB `[r, g, b, alpha]` floats.
pub fn sample_ramp_rgba(ramp: Ramp, t: f64, alpha: f32) -> [f32; 4] {
    let [r, g, b] = sample_ramp_u8(ramp, t);
    [
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
        alpha,
    ]
}

/// Parse a `#rrggbb` hex string into sRGB `[r, g, b]` bytes.
pub fn parse_hex_u8(hex: &str) -> Option<[u8; 3]> {
    let s = hex.strip_prefix('#')?;
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Parse a `#rrggbb` hex string into `[r, g, b, alpha]` floats (`0.0..=1.0`).
pub fn parse_hex_rgba(hex: &str, alpha: f32) -> [f32; 4] {
    let [r, g, b] = parse_hex_u8(hex).unwrap_or([127, 178, 255]);
    [
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
        alpha,
    ]
}

/// Format an sRGB `[r, g, b]` triple as `#rrggbb`.
pub fn format_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

/// Extract a scalar value from a 3D point according to `field`.
///
/// For `Residual`, returns the Euclidean distance from the point's mean/origin (`hypot(x, y, z)`)
/// or the caller-provided residual when mapping heightfields; for `Height`, uses Y.
pub fn scalar_for_point(p: [f64; 3], field: ValueField) -> f64 {
    match field {
        ValueField::X => p[0],
        ValueField::Y | ValueField::Height => p[1],
        ValueField::Z => p[2],
        ValueField::Residual => (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt(),
    }
}

/// Compute per-point RGBA colours for a slice of 3D positions given a [`Color`] spec.
pub fn resolve_point_colors(points: &[[f64; 3]], color: &Color, opacity: f32) -> Vec<[f32; 4]> {
    match color {
        Color::Hex(hex) => {
            let rgba = parse_hex_rgba(hex, opacity);
            vec![rgba; points.len()]
        }
        Color::ByValue { by, ramp } => {
            let scalars: Vec<f64> = points.iter().map(|&p| scalar_for_point(p, *by)).collect();
            let (min_v, max_v) = min_max(&scalars);
            let span = max_v - min_v;
            scalars
                .into_iter()
                .map(|v| {
                    let t = if span.abs() > 1e-12 {
                        (v - min_v) / span
                    } else {
                        0.5
                    };
                    sample_ramp_rgba(*ramp, t, opacity)
                })
                .collect()
        }
    }
}

/// Compute `(min, max)` of a finite slice, returning `(0.0, 1.0)` when empty.
pub fn min_max(values: &[f64]) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for &v in values {
        if v.is_finite() {
            if v < lo {
                lo = v;
            }
            if v > hi {
                hi = v;
            }
        }
    }
    if lo <= hi {
        (lo, hi)
    } else {
        (0.0, 1.0)
    }
}

/// Canonical display name of a [`Ramp`].
pub fn ramp_name(ramp: Ramp) -> &'static str {
    match ramp {
        Ramp::Viridis => "viridis",
        Ramp::Magma => "magma",
        Ramp::Coolwarm => "coolwarm",
        Ramp::Blues => "blues",
        Ramp::Greys => "greys",
    }
}

/// Canonical display name of a [`ValueField`].
pub fn value_field_name(field: ValueField) -> &'static str {
    match field {
        ValueField::X => "x",
        ValueField::Y => "y",
        ValueField::Z => "z",
        ValueField::Height => "height",
        ValueField::Residual => "residual",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lut_endpoints_match_stops() {
        assert_eq!(sample_ramp_u8(Ramp::Viridis, 0.0), [68, 1, 84]);
        assert_eq!(sample_ramp_u8(Ramp::Viridis, 1.0), [253, 231, 37]);
        assert_eq!(sample_ramp_u8(Ramp::Coolwarm, 0.5), [221, 220, 219]);
        assert_eq!(sample_ramp_u8(Ramp::Magma, 0.0), [0, 0, 4]);
        assert_eq!(sample_ramp_u8(Ramp::Blues, 0.0), [247, 251, 255]);
        assert_eq!(sample_ramp_u8(Ramp::Greys, 1.0), [0, 0, 0]);
    }
}
