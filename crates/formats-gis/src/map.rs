//! SVG map composition: frame, features, graticule with labels, scale bar, north arrow, legend.

use crate::geoops::Reproj;
use crate::model::Crs;
use formats::FmtError;
use geo::{Distance, Haversine};
use geo_types::{Coord, Geometry, Point, Rect};
use std::fmt::Write;

pub const PALETTE: &[&str] = &[
    "#4e79a7", "#f28e2b", "#e15759", "#76b7b2", "#59a14f", "#edc948", "#b07aa1", "#ff9da7",
    "#9c755f", "#86bcb6", "#8cd17d", "#d37295",
];

/// Viridis sampled at 0..=1.
pub fn ramp(t: f64) -> String {
    const STOPS: [[f64; 3]; 7] = [
        [68.0, 1.0, 84.0],
        [68.0, 57.0, 131.0],
        [49.0, 104.0, 142.0],
        [33.0, 145.0, 140.0],
        [53.0, 183.0, 121.0],
        [144.0, 215.0, 67.0],
        [253.0, 231.0, 37.0],
    ];
    let t = t.clamp(0.0, 1.0) * (STOPS.len() - 1) as f64;
    let i = (t.floor() as usize).min(STOPS.len() - 2);
    let f = t - i as f64;
    let c: Vec<u8> = (0..3)
        .map(|k| (STOPS[i][k] + (STOPS[i + 1][k] - STOPS[i][k]) * f).round() as u8)
        .collect();
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// The plane the map is drawn in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Display {
    WebMercator,
    Wgs84,
    Native,
}

impl Display {
    pub fn parse(s: Option<&str>, layer_crs: &Crs) -> Result<Self, FmtError> {
        Ok(match s.unwrap_or("auto") {
            "auto" => {
                if layer_crs.def.is_none() || !layer_crs.is_geographic() {
                    Display::Native
                } else {
                    Display::WebMercator
                }
            }
            "web_mercator" | "webmercator" | "EPSG:3857" | "3857" => Display::WebMercator,
            "wgs84" | "equirectangular" | "EPSG:4326" | "4326" => Display::Wgs84,
            "native" => Display::Native,
            o => {
                return Err(FmtError::Args(format!(
                    "projection {o:?}: use auto, web_mercator, wgs84 or native"
                )));
            }
        })
    }

    pub fn name(&self, layer_crs: &Crs) -> String {
        match self {
            Display::WebMercator => "Web Mercator (EPSG:3857)".into(),
            Display::Wgs84 => "WGS 84 lon/lat (EPSG:4326)".into(),
            Display::Native => layer_crs.name.clone(),
        }
    }

    /// Transform data (in `layer_crs`) → display plane.
    pub fn forward(&self, layer_crs: &Crs) -> Result<Reproj, FmtError> {
        match self {
            Display::Native => Ok(Reproj::identity()),
            Display::WebMercator => Reproj::new(layer_crs, "EPSG:3857"),
            Display::Wgs84 => Reproj::new(layer_crs, "EPSG:4326"),
        }
    }

    /// Transform display plane → WGS84 lon/lat (`None` when the native CRS is unknown).
    pub fn to_wgs84(&self, layer_crs: &Crs) -> Option<Reproj> {
        let from = match self {
            Display::WebMercator => Crs::parse("EPSG:3857", "display"),
            Display::Wgs84 => return Some(Reproj::identity()),
            Display::Native => layer_crs.def.as_ref().map(|_| layer_crs.clone())?,
        };
        Reproj::new(&from, "EPSG:4326").ok()
    }

    pub fn from_wgs84(&self, layer_crs: &Crs) -> Option<Reproj> {
        match self {
            Display::WebMercator => Reproj::new(&Crs::wgs84("display"), "EPSG:3857").ok(),
            Display::Wgs84 => Some(Reproj::identity()),
            Display::Native => Reproj::new(&Crs::wgs84("display"), layer_crs.def.as_deref()?).ok(),
        }
    }
}

/// One feature, already in the display plane, with its style.
pub struct Styled {
    pub geom: Geometry<f64>,
    pub fill: String,
    pub stroke: String,
    pub stroke_width: f64,
    pub opacity: f64,
    pub label: Option<String>,
}

pub struct LegendItem {
    pub color: String,
    /// 0 point, 1 line, 2 polygon
    pub kind: u8,
    pub label: String,
}

pub struct MapSpec {
    pub title: String,
    pub subtitle: String,
    pub extent: Rect<f64>,
    pub legend_title: Option<String>,
    pub legend: Vec<LegendItem>,
    pub graticule: bool,
    /// Raster underlay: base64 PNG and the extent (display units) it covers.
    /// `true` = smooth interpolation when scaled up, `false` = crisp pixels.
    pub image: Option<(String, Rect<f64>, bool)>,
    /// Continuous legend: caption, low, high, 11 evenly spaced colour stops.
    pub colorbar: Option<(String, f64, f64, Vec<String>)>,
}

pub const W: f64 = 1600.0;
const ML: f64 = 64.0;
const MR: f64 = 28.0;
const MT: f64 = 70.0;
const MB: f64 = 52.0;

const FW_MAX: f64 = W - ML - MR;
const FW_MIN: f64 = 640.0;
const FH_MAX: f64 = 1300.0;
const FH_MIN: f64 = 420.0;

/// Frame size in SVG units for an extent: full width unless that would be too tall, in which case the frame
/// narrows to the data's aspect (no empty side bands) down to `FW_MIN`.
pub fn frame_size(e: &Rect<f64>) -> (f64, f64) {
    let a = e.height() / e.width();
    if FW_MAX * a > FH_MAX {
        let fw = (FH_MAX / a).max(FW_MIN);
        (fw, fw * a)
    } else {
        (FW_MAX, FW_MAX * a)
    }
}

/// Pad the extent and widen/heighten it only where the frame cannot follow its aspect; returns (extent, frame width,
/// frame height).
pub fn fit_extent(e: Rect<f64>, pad: f64) -> (Rect<f64>, f64, f64) {
    let (mut w, mut h) = (e.width(), e.height());
    if w <= 0.0 && h <= 0.0 {
        w = 1.0;
        h = 1.0;
    }
    if w <= 0.0 {
        w = h;
    }
    if h <= 0.0 {
        h = w;
    }
    let c = e.center();
    let (mut w, mut h) = (w * (1.0 + 2.0 * pad), h * (1.0 + 2.0 * pad));
    if h / w > FH_MAX / FW_MIN {
        w = h * FW_MIN / FH_MAX;
    } else if h / w < FH_MIN / FW_MAX {
        h = w * FH_MIN / FW_MAX;
    }
    let e = Rect::new(
        Coord {
            x: c.x - w / 2.0,
            y: c.y - h / 2.0,
        },
        Coord {
            x: c.x + w / 2.0,
            y: c.y + h / 2.0,
        },
    );
    let (fw, fh) = frame_size(&e);
    (e, fw, fh)
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

struct Screen {
    e: Rect<f64>,
    fw: f64,
    fh: f64,
}

impl Screen {
    fn xy(&self, c: Coord<f64>) -> (f64, f64) {
        (
            ML + (c.x - self.e.min().x) / self.e.width() * self.fw,
            MT + (self.e.max().y - c.y) / self.e.height() * self.fh,
        )
    }
    fn inv(&self, x: f64, y: f64) -> Coord<f64> {
        Coord {
            x: self.e.min().x + (x - ML) / self.fw * self.e.width(),
            y: self.e.max().y - (y - MT) / self.fh * self.e.height(),
        }
    }
}

fn ring_path(s: &Screen, cs: &[Coord<f64>], close: bool, out: &mut String) {
    let mut last = (f64::NAN, f64::NAN);
    for (i, c) in cs.iter().enumerate() {
        let (x, y) = s.xy(*c);
        if i > 0 && (x - last.0).abs() < 0.3 && (y - last.1).abs() < 0.3 && i + 1 != cs.len() {
            continue;
        }
        let _ = write!(out, "{}{:.1} {:.1}", if i == 0 { "M" } else { "L" }, x, y);
        last = (x, y);
    }
    if close {
        out.push('Z');
    }
}

fn draw_geom(s: &Screen, g: &Geometry<f64>, st: &Styled, npts: usize, out: &mut String) {
    let r = if npts > 3000 {
        2.0
    } else if npts > 500 {
        3.0
    } else {
        4.5
    };
    match g {
        Geometry::Point(p) => {
            let (x, y) = s.xy(p.0);
            let _ = write!(
                out,
                r#"<circle cx="{x:.1}" cy="{y:.1}" r="{r}" fill="{}" stroke="{}" stroke-width="1" fill-opacity="{}"/>"#,
                st.fill, st.stroke, st.opacity
            );
        }
        Geometry::MultiPoint(m) => {
            for p in &m.0 {
                draw_geom(s, &Geometry::Point(*p), st, npts, out);
            }
        }
        Geometry::Line(_) | Geometry::LineString(_) | Geometry::MultiLineString(_) => {
            let mut d = String::new();
            match g {
                Geometry::Line(l) => ring_path(s, &[l.start, l.end], false, &mut d),
                Geometry::LineString(l) => ring_path(s, &l.0, false, &mut d),
                Geometry::MultiLineString(m) => {
                    m.0.iter().for_each(|l| ring_path(s, &l.0, false, &mut d))
                }
                _ => {}
            }
            let _ = write!(
                out,
                r#"<path d="{d}" fill="none" stroke="{}" stroke-width="{}" stroke-linejoin="round" stroke-linecap="round" stroke-opacity="{}"/>"#,
                st.stroke, st.stroke_width, st.opacity
            );
        }
        Geometry::Polygon(_)
        | Geometry::MultiPolygon(_)
        | Geometry::Rect(_)
        | Geometry::Triangle(_) => {
            let polys: Vec<geo_types::Polygon<f64>> = match g {
                Geometry::Polygon(p) => vec![p.clone()],
                Geometry::MultiPolygon(m) => m.0.clone(),
                Geometry::Rect(r) => vec![r.to_polygon()],
                Geometry::Triangle(t) => vec![t.to_polygon()],
                _ => vec![],
            };
            let mut d = String::new();
            for p in &polys {
                ring_path(s, &p.exterior().0, true, &mut d);
                for i in p.interiors() {
                    ring_path(s, &i.0, true, &mut d);
                }
            }
            let _ = write!(
                out,
                r#"<path d="{d}" fill="{}" fill-opacity="{}" fill-rule="evenodd" stroke="{}" stroke-width="{}" stroke-linejoin="round"/>"#,
                st.fill, st.opacity, st.stroke, st.stroke_width
            );
        }
        Geometry::GeometryCollection(gc) => {
            for g in &gc.0 {
                draw_geom(s, g, st, npts, out);
            }
        }
    }
}

fn nice_step(span: f64, target: f64) -> f64 {
    let raw = span / target;
    let mag = 10f64.powf(raw.log10().floor());
    let n = raw / mag;
    let m = if n < 1.5 {
        1.0
    } else if n < 3.5 {
        2.0
    } else if n < 7.5 {
        5.0
    } else {
        10.0
    };
    m * mag
}

fn fmt_deg(v: f64, lat: bool, step: f64) -> String {
    let hemi = if lat {
        if v > 0.0 {
            "N"
        } else if v < 0.0 {
            "S"
        } else {
            ""
        }
    } else if v > 0.0 && v < 180.0 {
        "E"
    } else if v < 0.0 && v > -180.0 {
        "W"
    } else {
        ""
    };
    let dec = if step >= 1.0 {
        0
    } else {
        (-step.log10()).ceil() as usize
    };
    format!("{:.*}°{}", dec, v.abs(), hemi)
}

fn fmt_dist(m: f64) -> String {
    if m >= 1000.0 {
        format!("{} km", trim_num(m / 1000.0))
    } else {
        format!("{} m", trim_num(m))
    }
}

fn trim_num(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Legend number: thousands separators for big values, ≤ 3 decimals otherwise.
pub fn fmt_num(v: f64) -> String {
    if v.abs() < 10_000.0 {
        return trim_num(v);
    }
    let s = format!("{:.0}", v.abs());
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if v < 0.0 { format!("-{out}") } else { out }
}

/// Build the SVG map.
pub fn map_svg(
    spec: &MapSpec,
    feats: &[Styled],
    to_wgs: Option<&Reproj>,
    from_wgs: Option<&Reproj>,
) -> String {
    let (extent, (fw, fh)) = (spec.extent, frame_size(&spec.extent));
    let cw = ML + fw + MR;
    let s = Screen { e: extent, fw, fh };
    let h = MT + fh + MB;
    let mut o = String::with_capacity(1 << 20);
    let _ = write!(
        o,
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{cw:.0}" height="{h:.0}" viewBox="0 0 {cw:.0} {h:.0}" font-family="Helvetica, Arial, sans-serif">"##
    );
    let _ = write!(o, r##"<rect width="100%" height="100%" fill="#ffffff"/>"##);
    let _ = write!(
        o,
        r##"<text x="{ML}" y="32" font-size="24" font-weight="600" fill="#1a202c">{}</text>"##,
        esc(&spec.title)
    );
    let _ = write!(
        o,
        r##"<text x="{ML}" y="54" font-size="14" fill="#4a5568">{}</text>"##,
        esc(&spec.subtitle)
    );
    let _ = write!(
        o,
        r##"<defs><clipPath id="frame"><rect x="{ML}" y="{MT}" width="{fw:.1}" height="{fh:.1}"/></clipPath></defs>"##
    );
    let _ = write!(
        o,
        r##"<rect x="{ML}" y="{MT}" width="{fw:.1}" height="{fh:.1}" fill="#f4f7fa"/>"##
    );
    o.push_str(r#"<g clip-path="url(#frame)">"#);
    if let Some((img, r, smooth)) = &spec.image {
        let rendering = if *smooth {
            ""
        } else {
            r#" image-rendering="optimizeSpeed""#
        };
        let (x0, y0) = s.xy(Coord {
            x: r.min().x,
            y: r.max().y,
        });
        let (x1, y1) = s.xy(Coord {
            x: r.max().x,
            y: r.min().y,
        });
        let _ = write!(
            o,
            r#"<image x="{x0:.2}" y="{y0:.2}" width="{:.2}" height="{:.2}" preserveAspectRatio="none"{rendering} xlink:href="data:image/png;base64,{img}"/>"#,
            x1 - x0,
            y1 - y0
        );
    }
    // Graticule under features.
    let mut labels = String::new();
    if spec.graticule
        && let (Some(tw), Some(fwg)) = (to_wgs, from_wgs)
        && let Some(geo_ext) = tw.rect(extent)
    {
        let (lo, hi) = (geo_ext.min(), geo_ext.max());
        let (lo_x, hi_x, lo_y, hi_y) = (
            lo.x.max(-180.0),
            hi.x.min(180.0),
            lo.y.max(-85.0),
            hi.y.min(85.0),
        );
        let step = nice_step((hi_x - lo_x).max(hi_y - lo_y), 6.0).max(1e-6);
        o.push_str(
            r##"<g stroke="#a0aec0" stroke-width="0.7" stroke-dasharray="3 4" fill="none">"##,
        );
        let mut lon = ((lo_x / step).floor() * step).max((-180.0 / step).ceil() * step);
        let n = 64;
        while lon <= hi_x + 1e-9 {
            let pts: Vec<(f64, f64)> = (0..=n)
                .filter_map(|i| fwg.pt(lon, lo_y + (hi_y - lo_y) * i as f64 / n as f64))
                .map(|(x, y)| s.xy(Coord { x, y }))
                .collect();
            poly_and_label(
                &pts,
                &mut o,
                &mut labels,
                false,
                MT + fh,
                (ML + fw, MT + fh),
                &fmt_deg(lon, false, step),
            );
            lon += step;
        }
        let mut lat = ((lo_y / step).floor() * step).max((-90.0 / step).ceil() * step);
        while lat <= hi_y + 1e-9 {
            let pts: Vec<(f64, f64)> = (0..=n)
                .filter_map(|i| fwg.pt(lo_x + (hi_x - lo_x) * i as f64 / n as f64, lat))
                .map(|(x, y)| s.xy(Coord { x, y }))
                .collect();
            poly_and_label(
                &pts,
                &mut o,
                &mut labels,
                true,
                ML,
                (ML + fw, MT + fh),
                &fmt_deg(lat, true, step),
            );
            lat += step;
        }
        o.push_str("</g>");
    }
    let npts = feats
        .iter()
        .filter(|f| matches!(f.geom, Geometry::Point(_) | Geometry::MultiPoint(_)))
        .count();
    // Polygons first, then lines, then points.
    for pass in 0..3u8 {
        for f in feats {
            if crate::model::geom_family(&f.geom).min(2) == 2 - pass
                || (pass == 2 && crate::model::geom_family(&f.geom) == 3)
            {
                draw_geom(&s, &f.geom, f, npts, &mut o);
            }
        }
    }
    // Labels.
    let labelled: Vec<&Styled> = feats
        .iter()
        .filter(|f| f.label.is_some())
        .take(300)
        .collect();
    for f in labelled {
        if let Some(c) = geo::Centroid::centroid(&f.geom) {
            let (x, y) = s.xy(c.0);
            let _ = write!(
                o,
                r##"<text x="{x:.1}" y="{:.1}" font-size="12" text-anchor="middle" fill="#1a202c" stroke="#ffffff" stroke-width="3" paint-order="stroke">{}</text>"##,
                y - 7.0,
                esc(f.label.as_deref().unwrap_or(""))
            );
        }
    }
    o.push_str("</g>");
    let _ = write!(
        o,
        r##"<rect x="{ML}" y="{MT}" width="{fw:.1}" height="{fh:.1}" fill="none" stroke="#2d3748" stroke-width="1.2"/>"##
    );
    o.push_str(&labels);
    // North arrow.
    // Arrow in a rounded box: dark east half, light west half, "N" above the tip.
    let (nx, ny) = (ML + fw - 36.0, MT + 12.0);
    let _ = write!(
        o,
        r##"<g><rect x="{:.1}" y="{ny:.1}" width="44" height="62" rx="6" fill="#ffffff" fill-opacity="0.88" stroke="#cbd5e0"/><text x="{nx:.1}" y="{:.1}" font-size="14" font-weight="700" text-anchor="middle" fill="#2d3748">N</text><path d="M{nx:.1} {:.1} L{:.1} {:.1} L{nx:.1} {:.1} Z" fill="#2d3748"/><path d="M{nx:.1} {:.1} L{:.1} {:.1} L{nx:.1} {:.1} Z" fill="#a0aec0" stroke="#2d3748" stroke-width="0.6"/></g>"##,
        nx - 22.0,
        ny + 18.0,
        ny + 24.0,
        nx + 9.0,
        ny + 56.0,
        ny + 48.0,
        ny + 24.0,
        nx - 9.0,
        ny + 56.0,
        ny + 48.0,
    );
    // Scale bar.
    if let Some(tw) = to_wgs {
        let (cx, cy) = (ML + fw / 2.0, MT + fh / 2.0);
        let a = s.inv(cx - 50.0, cy);
        let b = s.inv(cx + 50.0, cy);
        if let (Some(pa), Some(pb)) = (tw.pt(a.x, a.y), tw.pt(b.x, b.y)) {
            let m_per_px =
                Haversine.distance(Point::new(pa.0, pa.1), Point::new(pb.0, pb.1)) / 100.0;
            if m_per_px > 0.0 && m_per_px.is_finite() {
                let len_m = nice_step(m_per_px * fw * 0.18, 1.0);
                let px = len_m / m_per_px;
                let (x0, y0) = (ML + fw - px - 52.0, MT + fh - 22.0);
                let _ = write!(
                    o,
                    r##"<g><rect x="{:.1}" y="{:.1}" width="{:.1}" height="34" fill="#ffffff" fill-opacity="0.85" rx="3"/><rect x="{x0:.1}" y="{y0:.1}" width="{:.1}" height="6" fill="#2d3748"/><rect x="{x0:.1}" y="{y0:.1}" width="{:.1}" height="6" fill="#ffffff" stroke="#2d3748" stroke-width="1"/><text x="{:.1}" y="{:.1}" font-size="12" text-anchor="middle" fill="#1a202c">{}</text><text x="{x0:.1}" y="{:.1}" font-size="11" text-anchor="middle" fill="#1a202c">0</text></g>"##,
                    x0 - 18.0,
                    y0 - 20.0,
                    px + 66.0,
                    px,
                    px / 2.0,
                    x0 + px,
                    y0 - 6.0,
                    fmt_dist(len_m),
                    y0 - 6.0,
                );
            }
        }
    }
    // Legend.
    if !spec.legend.is_empty() || spec.colorbar.is_some() {
        let rows = spec.legend.len() as f64
            + if spec.legend_title.is_some() {
                1.0
            } else {
                0.0
            };
        let lh = rows * 22.0 + 16.0 + if spec.colorbar.is_some() { 54.0 } else { 0.0 };
        let lw = 260.0;
        let (lx, ly) = (ML + 12.0, MT + fh - lh - 12.0);
        let _ = write!(
            o,
            r##"<rect x="{lx}" y="{ly:.1}" width="{lw}" height="{lh:.1}" fill="#ffffff" fill-opacity="0.9" stroke="#cbd5e0" rx="4"/>"##
        );
        let mut y = ly + 20.0;
        if let Some(t) = &spec.legend_title {
            let _ = write!(
                o,
                r##"<text x="{:.1}" y="{y:.1}" font-size="13" font-weight="600" fill="#1a202c">{}</text>"##,
                lx + 10.0,
                esc(t)
            );
            y += 22.0;
        }
        if let Some((name, lo, hi, stops)) = &spec.colorbar {
            o.push_str(r#"<defs><linearGradient id="cb">"#);
            for (i, c) in stops.iter().enumerate() {
                let _ = write!(
                    o,
                    r#"<stop offset="{:.1}%" stop-color="{c}"/>"#,
                    i as f64 * 100.0 / (stops.len().max(2) - 1) as f64
                );
            }
            o.push_str("</linearGradient></defs>");
            let _ = write!(
                o,
                r##"<rect x="{:.1}" y="{:.1}" width="200" height="12" fill="url(#cb)" stroke="#718096" stroke-width="0.5"/>"##,
                lx + 10.0,
                y - 12.0
            );
            let _ = write!(
                o,
                r##"<text x="{:.1}" y="{:.1}" font-size="11" fill="#1a202c">{}</text>"##,
                lx + 10.0,
                y + 12.0,
                esc(&fmt_num(*lo))
            );
            let _ = write!(
                o,
                r##"<text x="{:.1}" y="{:.1}" font-size="11" text-anchor="end" fill="#1a202c">{}</text>"##,
                lx + 210.0,
                y + 12.0,
                esc(&fmt_num(*hi))
            );
            let _ = write!(
                o,
                r##"<text x="{:.1}" y="{:.1}" font-size="11" fill="#4a5568">{}</text>"##,
                lx + 10.0,
                y + 26.0,
                esc(name)
            );
            y += 54.0;
        }
        for it in &spec.legend {
            let sx = lx + 12.0;
            match it.kind {
                0 => {
                    let _ = write!(
                        o,
                        r##"<circle cx="{:.1}" cy="{:.1}" r="5" fill="{}" stroke="#ffffff"/>"##,
                        sx + 8.0,
                        y - 4.0,
                        it.color
                    );
                }
                1 => {
                    let _ = write!(
                        o,
                        r##"<line x1="{sx:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="{}" stroke-width="3"/>"##,
                        y - 4.0,
                        sx + 18.0,
                        y - 4.0,
                        it.color
                    );
                }
                _ => {
                    let _ = write!(
                        o,
                        r##"<rect x="{sx:.1}" y="{:.1}" width="18" height="12" fill="{}" stroke="#4a5568" stroke-width="0.6"/>"##,
                        y - 11.0,
                        it.color
                    );
                }
            }
            let mut label = it.label.clone();
            if label.chars().count() > 32 {
                label = label.chars().take(31).collect::<String>() + "…";
            }
            let _ = write!(
                o,
                r##"<text x="{:.1}" y="{y:.1}" font-size="12" fill="#1a202c">{}</text>"##,
                sx + 26.0,
                esc(&label)
            );
            y += 22.0;
        }
    }
    o.push_str("</svg>");
    o
}

/// Draw a graticule polyline and put its label where it crosses the frame's bottom (meridians) or left edge (parallels).
fn poly_and_label(
    pts: &[(f64, f64)],
    o: &mut String,
    labels: &mut String,
    parallel: bool,
    edge: f64,
    frame: (f64, f64),
    text: &str,
) {
    let (fright, fbottom) = frame;
    if pts.len() < 2 {
        return;
    }
    let mut d = String::new();
    for (i, (x, y)) in pts.iter().enumerate() {
        let _ = write!(d, "{}{x:.1} {y:.1}", if i == 0 { "M" } else { "L" });
    }
    let _ = write!(o, r#"<path d="{d}"/>"#);
    // `edge` is the frame's left x (parallels) or bottom y (meridians). Label where the line crosses that edge;
    // lines that stop short of it (data extent smaller than the frame) are labelled at their nearest point.
    let inside = |&&(x, y): &&(f64, f64)| {
        (ML - 0.5..=fright + 0.5).contains(&x) && (MT - 0.5..=fbottom + 0.5).contains(&y)
    };
    let mut at: Option<f64> = None;
    for w in pts.windows(2) {
        let ((x0, y0), (x1, y1)) = (w[0], w[1]);
        if parallel && (x0 - edge) * (x1 - edge) <= 0.0 && x0 != x1 {
            at = Some(y0 + (y1 - y0) * (edge - x0) / (x1 - x0));
            break;
        }
        if !parallel && (y0 - edge) * (y1 - edge) <= 0.0 && y0 != y1 {
            at = Some(x0 + (x1 - x0) * (edge - y0) / (y1 - y0));
            break;
        }
    }
    if at.is_none() {
        let cand = pts.iter().filter(inside);
        at = if parallel {
            cand.min_by(|a, b| a.0.total_cmp(&b.0)).map(|p| p.1)
        } else {
            cand.max_by(|a, b| a.1.total_cmp(&b.1)).map(|p| p.0)
        };
    }
    let Some(v) = at else { return };
    if parallel {
        if v > MT + 6.0 && v < fbottom - 2.0 {
            let _ = write!(
                labels,
                r##"<text x="{:.1}" y="{:.1}" font-size="11" text-anchor="end" fill="#4a5568">{}</text>"##,
                edge - 5.0,
                v + 4.0,
                esc(text)
            );
        }
    } else if v > ML + 4.0 && v < fright - 4.0 {
        let _ = write!(
            labels,
            r##"<text x="{v:.1}" y="{:.1}" font-size="11" text-anchor="middle" fill="#4a5568">{}</text>"##,
            edge + 16.0,
            esc(text)
        );
    }
}
