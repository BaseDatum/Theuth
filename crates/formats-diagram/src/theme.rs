//! Background and dark-theme post-processing of rendered SVG.

use crate::Theme;
use regex::{Captures, Regex};
use std::sync::LazyLock;

pub const LIGHT_BG: &str = "#ffffff";
pub const DARK_BG: &str = "#1e1e24";
/// Default fill for elements without one (mostly text) in the dark theme.
const DARK_FG: &str = "#e6e6e6";

/// Adds an opaque background (and, for a non-native dark theme, inverts colour lightness).
pub fn finish(svg: &str, theme: Theme, native: bool) -> String {
    let svg = if theme == Theme::Dark && !native {
        invert_lightness(svg)
    } else {
        svg.to_string()
    };
    let Some((open_start, open_end)) = root_open_tag(&svg) else {
        return svg;
    };
    let open = &svg[open_start..open_end];
    let (x, y, w, h) = view_box(open).unwrap_or((0.0, 0.0, 0.0, 0.0));
    let bg = match theme {
        Theme::Light => LIGHT_BG,
        Theme::Dark => {
            if native {
                // Keep the backend's own dark canvas colour if it set one.
                background_of(open).unwrap_or(DARK_BG)
            } else {
                DARK_BG
            }
        }
    };
    let rect = if w > 0.0 && h > 0.0 {
        format!(r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{bg}" stroke="none"/>"#)
    } else {
        format!(
            r#"<rect x="-50000" y="-50000" width="100000" height="100000" fill="{bg}" stroke="none"/>"#
        )
    };
    let mut out = String::with_capacity(svg.len() + 160);
    out.push_str(&svg[..open_end]);
    out.push_str(&rect);
    let dark_wrap = theme == Theme::Dark && !native;
    if dark_wrap {
        out.push_str(&format!(r#"<g fill="{DARK_FG}">"#));
    }
    match svg.rfind("</svg>") {
        Some(close) if close >= open_end => {
            out.push_str(&svg[open_end..close]);
            if dark_wrap {
                out.push_str("</g>");
            }
            out.push_str(&svg[close..]);
        }
        _ => {
            out.push_str(&svg[open_end..]);
            if dark_wrap {
                out.push_str("</g>");
            }
        }
    }
    out
}

/// Byte range of the root `<svg ...>` opening tag.
fn root_open_tag(svg: &str) -> Option<(usize, usize)> {
    let mut from = 0;
    loop {
        let i = from + svg[from..].find("<svg")?;
        let next = svg.as_bytes().get(i + 4).copied();
        if matches!(next, Some(b' ' | b'\n' | b'\t' | b'\r' | b'>')) {
            let end = i + svg[i..].find('>')? + 1;
            return Some((i, end));
        }
        from = i + 4;
    }
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let re = Regex::new(&format!(r#"\s{name}\s*=\s*["']([^"']*)["']"#)).ok()?;
    re.captures(tag).and_then(|c| c.get(1)).map(|m| m.as_str())
}

fn background_of(open: &str) -> Option<&str> {
    let style = attr(open, "style")?;
    static BG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"background(?:-color)?\s*:\s*([^;]+)").unwrap());
    BG.captures(style)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim())
}

fn num(s: &str) -> Option<f64> {
    s.trim()
        .trim_end_matches("px")
        .trim_end_matches("pt")
        .parse()
        .ok()
}

fn view_box(open: &str) -> Option<(f64, f64, f64, f64)> {
    if let Some(vb) = attr(open, "viewBox") {
        let v: Vec<f64> = vb
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .filter_map(num)
            .collect();
        if v.len() == 4 {
            return Some((v[0], v[1], v[2], v[3]));
        }
    }
    Some((
        0.0,
        0.0,
        num(attr(open, "width")?)?,
        num(attr(open, "height")?)?,
    ))
}

/// The SVG's intrinsic size in user units (width/height attributes, else the viewBox).
pub fn svg_size(svg: &str) -> Option<(f64, f64)> {
    let (s, e) = root_open_tag(svg)?;
    let open = &svg[s..e];
    let w = attr(open, "width").and_then(num);
    let h = attr(open, "height").and_then(num);
    match (w, h) {
        (Some(w), Some(h)) => Some((w, h)),
        _ => view_box(open).map(|(_, _, w, h)| (w, h)),
    }
}

static HEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#([0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3})\b").unwrap());
static RGB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"rgb\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*\)").unwrap());
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    let names: Vec<&str> = NAMED_COLORS.iter().map(|(n, _)| *n).collect();
    Regex::new(&format!(
        r#"((?:fill|stroke|color|stop-color)\s*[:=]\s*["']?)({})\b"#,
        names.join("|")
    ))
    .unwrap()
});

const NAMED_COLORS: &[(&str, [u8; 3])] = &[
    ("black", [0, 0, 0]),
    ("white", [255, 255, 255]),
    ("gray", [128, 128, 128]),
    ("grey", [128, 128, 128]),
    ("lightgray", [211, 211, 211]),
    ("lightgrey", [211, 211, 211]),
    ("darkgray", [169, 169, 169]),
    ("darkgrey", [169, 169, 169]),
    ("whitesmoke", [245, 245, 245]),
    ("gainsboro", [220, 220, 220]),
    ("silver", [192, 192, 192]),
    ("lightblue", [173, 216, 230]),
    ("lightyellow", [255, 255, 224]),
    ("lightgreen", [144, 238, 144]),
    ("lightpink", [255, 182, 193]),
    ("lightcyan", [224, 255, 255]),
    ("lavender", [230, 230, 250]),
    ("beige", [245, 245, 220]),
    ("ivory", [255, 255, 240]),
    ("navy", [0, 0, 128]),
    ("darkblue", [0, 0, 139]),
    ("darkgreen", [0, 100, 0]),
    ("blue", [0, 0, 255]),
];

fn invert_rgb([r, g, b]: [u8; 3]) -> String {
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    let (h, s) = if d == 0.0 {
        (0.0, 0.0)
    } else {
        let s = if l > 0.5 {
            d / (2.0 - max - min)
        } else {
            d / (max + min)
        };
        let h = if max == r {
            ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        (h * 60.0, s)
    };
    // Map lightness 0..1 to roughly 0.9..0.12 so black becomes light grey and white a dark surface.
    let l2 = 0.9 - l * 0.78;
    let c = (1.0 - (2.0 * l2 - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l2 - c / 2.0;
    let (r1, g1, b1) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to = |v: f64| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", to(r1), to(g1), to(b1))
}

/// Inverts the lightness of every colour (hex, rgb() and common names), keeping hue.
pub fn invert_lightness(svg: &str) -> String {
    let s = HEX.replace_all(svg, |c: &Captures| {
        let h = &c[1];
        let (rgb, alpha) = if h.len() == 8 {
            (&h[..6], &h[6..])
        } else {
            (h, "")
        };
        let full: String = if rgb.len() == 3 {
            rgb.chars().flat_map(|c| [c, c]).collect()
        } else {
            rgb.to_string()
        };
        let v = u32::from_str_radix(&full, 16).unwrap_or(0);
        format!(
            "{}{alpha}",
            invert_rgb([(v >> 16) as u8, (v >> 8) as u8, v as u8])
        )
    });
    let s = RGB.replace_all(&s, |c: &Captures| {
        let p = |i: usize| c[i].parse::<u16>().unwrap_or(0).min(255) as u8;
        invert_rgb([p(1), p(2), p(3)])
    });
    let s = NAMED.replace_all(&s, |c: &Captures| {
        let rgb = NAMED_COLORS
            .iter()
            .find(|(n, _)| *n == &c[2])
            .map(|(_, v)| *v)
            .unwrap_or([0, 0, 0]);
        format!("{}{}", &c[1], invert_rgb(rgb))
    });
    s.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_inversion_swaps_black_and_white() {
        let out = invert_lightness(r##"<rect fill="#000000" stroke="white" style="fill:#fff"/>"##);
        assert!(out.contains(r##"fill="#e6e6e6""##), "{out}");
        assert!(out.contains(r##"stroke="#1f1f1f""##), "{out}");
    }

    #[test]
    fn finish_adds_background_inside_root() {
        let svg = r#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 20"><text>a</text></svg>"#;
        let out = finish(svg, Theme::Light, false);
        assert!(
            out.contains(
                r##"viewBox="0 0 10 20"><rect x="0" y="0" width="10" height="20" fill="#ffffff""##
            ),
            "{out}"
        );
        assert_eq!(svg_size(&out), Some((10.0, 20.0)));
        let dark = finish(svg, Theme::Dark, false);
        assert!(
            dark.contains(r##"<g fill="#e6e6e6"><text>a</text></g></svg>"##),
            "{dark}"
        );
    }
}
