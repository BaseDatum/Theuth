//! Lighting, material palette, and color ramps for the Rune 3D viewer.
//!
//! Direct port of `crates/desktop/ui/src/components/model3d/theme.ts` so the
//! dark/light warm-studio look, 3-point + hemisphere lights, ground grid
//! colors, axis colors, and perceptually uniform `.scene3d` ramps match the
//! React Three.js stage.

/// Hemisphere light specification (sky & ground RGB in sRGB 0..=1, plus intensity).
#[derive(Clone, Copy, Debug)]
pub struct HemiLight {
    pub sky: [f32; 3],
    pub ground: [f32; 3],
    pub intensity: f32,
}

/// Directional light specification (RGB in sRGB 0..=1, intensity, direction position).
#[derive(Clone, Copy, Debug)]
pub struct DirLight {
    pub color: [f32; 3],
    pub intensity: f32,
    pub position: [f32; 3],
}

/// Complete lighting and color theme for a 3D viewport.
#[derive(Clone, Copy, Debug)]
pub struct ModelTheme {
    pub dark: bool,
    pub bg: [f32; 3],
    pub bg_hex: &'static str,
    pub grid_cell: [f32; 3],
    pub grid_section: [f32; 3],
    pub default_mesh: [f32; 3],
    pub default_mesh_hex: &'static str,
    pub accent: [f32; 3],
    pub accent_hex: &'static str,
    pub ambient_intensity: f32,
    pub hemi: HemiLight,
    pub key: DirLight,
    pub fill: DirLight,
    pub rim: DirLight,
}

/// Standard CAD axis colors matching `AXIS_COLORS` in `theme.ts`.
pub const AXIS_COLOR_X: [f32; 3] = [0xE0 as f32 / 255.0, 0x6C as f32 / 255.0, 0x75 as f32 / 255.0];
pub const AXIS_COLOR_Y: [f32; 3] = [0x98 as f32 / 255.0, 0xC3 as f32 / 255.0, 0x79 as f32 / 255.0];
pub const AXIS_COLOR_Z: [f32; 3] = [0x61 as f32 / 255.0, 0xAF as f32 / 255.0, 0xEF as f32 / 255.0];

pub const AXIS_HEX_X: &str = "#e06c75";
pub const AXIS_HEX_Y: &str = "#98c379";
pub const AXIS_HEX_Z: &str = "#61afef";

/// Resolve the warm-studio 3D theme matching `resolveModelTheme` in `theme.ts`.
pub fn resolve_model_theme(dark: bool) -> ModelTheme {
    if dark {
        ModelTheme {
            dark: true,
            bg: hex_const(0x1c1915),
            bg_hex: "#1c1915",
            grid_cell: hex_const(0x2a241c),
            grid_section: hex_const(0x3a3228),
            default_mesh: hex_const(0xc4b8a6),
            default_mesh_hex: "#c4b8a6",
            accent: hex_const(0x52a2cc),
            accent_hex: "#52a2cc",
            ambient_intensity: 0.45,
            hemi: HemiLight {
                sky: hex_const(0xf5efe6),
                ground: hex_const(0x2e2720),
                intensity: 0.75,
            },
            key: DirLight {
                color: hex_const(0xfff6ea),
                intensity: 1.65,
                position: [1.1, 1.5, 1.2],
            },
            fill: DirLight {
                color: hex_const(0xc9dff0),
                intensity: 0.70,
                position: [-1.2, 0.6, 0.8],
            },
            rim: DirLight {
                color: hex_const(0xe8dcc8),
                intensity: 0.55,
                position: [0.0, 0.8, -1.5],
            },
        }
    } else {
        ModelTheme {
            dark: false,
            bg: hex_const(0xf3eadf),
            bg_hex: "#f3eadf",
            grid_cell: hex_const(0xd4c4a8),
            grid_section: hex_const(0xc9b48a),
            default_mesh: hex_const(0x7a7064),
            default_mesh_hex: "#7a7064",
            accent: hex_const(0x1d5f82),
            accent_hex: "#1d5f82",
            ambient_intensity: 0.55,
            hemi: HemiLight {
                sky: hex_const(0xfffaf2),
                ground: hex_const(0xb8a88c),
                intensity: 0.85,
            },
            key: DirLight {
                color: hex_const(0xfffbf2),
                intensity: 1.50,
                position: [1.1, 1.5, 1.2],
            },
            fill: DirLight {
                color: hex_const(0xd7e6f2),
                intensity: 0.65,
                position: [-1.2, 0.6, 0.8],
            },
            rim: DirLight {
                color: hex_const(0xffffff),
                intensity: 0.45,
                position: [0.0, 0.8, -1.5],
            },
        }
    }
}

#[inline]
const fn hex_const(rgb: u32) -> [f32; 3] {
    [
        ((rgb >> 16) & 0xff) as f32 / 255.0,
        ((rgb >> 8) & 0xff) as f32 / 255.0,
        (rgb & 0xff) as f32 / 255.0,
    ]
}

/// Convert sRGB 0..=1 channel to linear light.
#[inline]
pub fn srgb_to_linear_channel(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert linear channel to sRGB 0..=1.
#[inline]
pub fn linear_to_srgb_channel(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
pub fn srgb_to_linear(rgb: [f32; 3]) -> [f32; 3] {
    [
        srgb_to_linear_channel(rgb[0]),
        srgb_to_linear_channel(rgb[1]),
        srgb_to_linear_channel(rgb[2]),
    ]
}

#[inline]
pub fn linear_to_srgb(rgb: [f32; 3]) -> [f32; 3] {
    [
        linear_to_srgb_channel(rgb[0]),
        linear_to_srgb_channel(rgb[1]),
        linear_to_srgb_channel(rgb[2]),
    ]
}

/// Parse `#RGB`, `#RRGGBB`, or a few common CSS color names into sRGB `[f32; 3]`.
pub fn parse_color_rgb(spec: &str) -> Option<[f32; 3]> {
    let s = spec.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 {
            let v = u32::from_str_radix(hex, 16).ok()?;
            return Some([
                ((v >> 16) & 0xff) as f32 / 255.0,
                ((v >> 8) & 0xff) as f32 / 255.0,
                (v & 0xff) as f32 / 255.0,
            ]);
        } else if hex.len() == 3 {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
            return Some([
                ((r << 4) | r) as f32 / 255.0,
                ((g << 4) | g) as f32 / 255.0,
                ((b << 4) | b) as f32 / 255.0,
            ]);
        } else if hex.len() == 8 {
            let v = u32::from_str_radix(&hex[0..6], 16).ok()?;
            return Some([
                ((v >> 16) & 0xff) as f32 / 255.0,
                ((v >> 8) & 0xff) as f32 / 255.0,
                (v & 0xff) as f32 / 255.0,
            ]);
        }
        return None;
    }
    match s.to_ascii_lowercase().as_str() {
        "red" => Some([1.0, 0.25, 0.25]),
        "green" => Some([0.25, 0.75, 0.35]),
        "blue" => Some([0.25, 0.55, 0.95]),
        "yellow" => Some([0.95, 0.85, 0.25]),
        "orange" => Some([0.95, 0.55, 0.15]),
        "purple" | "violet" => Some([0.65, 0.35, 0.9]),
        "cyan" | "teal" => Some([0.2, 0.75, 0.8]),
        "white" => Some([1.0, 1.0, 1.0]),
        "black" => Some([0.05, 0.05, 0.05]),
        "gray" | "grey" => Some([0.55, 0.55, 0.55]),
        _ => None,
    }
}

/// Format an sRGB `[f32; 3]` as `#rrggbb`.
pub fn format_hex_rgb(rgb: [f32; 3]) -> String {
    let r = (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Convert sRGB `[f32; 3]` into `rune::Color`.
#[inline]
pub fn rgb_to_rune_color(rgb: [f32; 3]) -> rune::Color {
    let r = (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    rune::Color::srgb(((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
}

/// Supported perceptually uniform color ramps matching `theme.ts` and `theuth-3d-spec`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorRamp {
    Viridis,
    Magma,
    Coolwarm,
    Blues,
    Greys,
}

impl ColorRamp {
    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "magma" => Self::Magma,
            "coolwarm" => Self::Coolwarm,
            "blues" => Self::Blues,
            "greys" | "grays" => Self::Greys,
            _ => Self::Viridis,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Viridis => "viridis",
            Self::Magma => "magma",
            Self::Coolwarm => "coolwarm",
            Self::Blues => "blues",
            Self::Greys => "greys",
        }
    }

    fn stops(self) -> &'static [(f32, [f32; 3])] {
        match self {
            Self::Viridis => &[
                (0.00, [0.267, 0.005, 0.329]),
                (0.25, [0.230, 0.322, 0.546]),
                (0.50, [0.128, 0.567, 0.551]),
                (0.75, [0.369, 0.789, 0.383]),
                (1.00, [0.993, 0.906, 0.144]),
            ],
            Self::Magma => &[
                (0.00, [0.001, 0.000, 0.014]),
                (0.25, [0.317, 0.071, 0.485]),
                (0.50, [0.716, 0.215, 0.475]),
                (0.75, [0.987, 0.535, 0.382]),
                (1.00, [0.987, 0.991, 0.750]),
            ],
            Self::Coolwarm => &[
                (0.00, [0.230, 0.299, 0.754]),
                (0.25, [0.554, 0.690, 0.996]),
                (0.50, [0.865, 0.865, 0.865]),
                (0.75, [0.958, 0.602, 0.482]),
                (1.00, [0.706, 0.016, 0.150]),
            ],
            Self::Blues => &[
                (0.00, [0.969, 0.984, 1.000]),
                (0.25, [0.776, 0.859, 0.937]),
                (0.50, [0.420, 0.682, 0.839]),
                (0.75, [0.129, 0.443, 0.710]),
                (1.00, [0.031, 0.188, 0.420]),
            ],
            Self::Greys => &[
                (0.00, [0.150, 0.150, 0.150]),
                (0.50, [0.550, 0.550, 0.550]),
                (1.00, [0.940, 0.940, 0.940]),
            ],
        }
    }
}

/// Sample a color ramp at `t` in `0.0..=1.0`, returning sRGB `[f32; 3]`.
pub fn sample_ramp_rgb(ramp: ColorRamp, t: f32) -> [f32; 3] {
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.5 };
    let stops = ramp.stops();
    for i in 0..stops.len().saturating_sub(1) {
        let (t0, c0) = stops[i];
        let (t1, c1) = stops[i + 1];
        if t <= t1 || i + 2 == stops.len() {
            let span = (t1 - t0).max(1e-6);
            let f = ((t - t0) / span).clamp(0.0, 1.0);
            return [
                c0[0] + (c1[0] - c0[0]) * f,
                c0[1] + (c1[1] - c0[1]) * f,
                c0[2] + (c1[2] - c0[2]) * f,
            ];
        }
    }
    stops[stops.len() - 1].1
}

/// Extract the scalar value of a point for a `.scene3d` `"by"` color mapping.
pub fn scalar_for_point(p: [f32; 3], by: &str) -> f32 {
    match by {
        "x" => p[0],
        "y" => p[1],
        "z" => p[2],
        "distance" => (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt(),
        _ => p[1],
    }
}

/// Categorical palette used when `.scene3d` layers omit explicit colors.
pub const DEFAULT_SERIES_HEX: &[&str] = &[
    "#52a2cc", "#e08b4f", "#7ec68f", "#c97ab8", "#e6c367", "#7ab3d4", "#d96b6b", "#9d8cd9",
];

pub fn default_series_rgb(index: usize) -> [f32; 3] {
    let hex = DEFAULT_SERIES_HEX[index % DEFAULT_SERIES_HEX.len()];
    parse_color_rgb(hex).unwrap_or([0.32, 0.64, 0.80])
}
