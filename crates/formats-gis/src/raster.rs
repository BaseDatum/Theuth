//! GeoTIFF / Cloud-Optimized GeoTIFF.

use crate::geoops::{Reproj, rect_json};
use crate::map::{self, Display, LegendItem, MapSpec};
use crate::model::Crs;
use base64::Engine;
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use geo_types::{Coord, Rect};
use geotiff_reader::GeoTiffFile;
use serde_json::{Value, json};
use std::path::Path;

pub static GEOTIFF: FormatInfo = FormatInfo {
    id: "geotiff",
    name: "GeoTIFF / Cloud-Optimized GeoTIFF",
    family: "gis",
    extensions: &["tif", "tiff", "gtiff", "cog"],
    used_for: "Georeferenced rasters: elevation models (DEM), satellite/aerial imagery, gridded analysis results.",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["png", "csv"],
};

pub struct GeoTiffFormat;

fn perr(e: impl std::fmt::Display) -> FmtError {
    FmtError::Parse(e.to_string())
}

/// Largest grid read in one go; bigger images are streamed in strips and subsampled.
const FULL_READ_PIXELS: usize = 4_000_000;

pub struct Tif {
    pub f: GeoTiffFile,
    pub w: usize,
    pub h: usize,
    pub bands: usize,
    pub fmt: u16,
    pub bits: u16,
    pub nodata: Option<f64>,
    pub crs: Crs,
}

fn dtype(fmt: u16, bits: u16) -> String {
    match fmt {
        2 => format!("int{bits}"),
        3 => format!("float{bits}"),
        _ => format!("uint{bits}"),
    }
}

pub fn open(path: &Path) -> Result<Tif, FmtError> {
    let f = GeoTiffFile::open(path).map_err(perr)?;
    let ifd = f.tiff().ifd(f.base_ifd_index()).map_err(perr)?;
    let layout = ifd.raster_layout().map_err(perr)?;
    let nodata = f
        .nodata()
        .and_then(|s| s.trim().trim_end_matches('\0').parse::<f64>().ok());
    let crs = match f.epsg() {
        Some(code) => {
            let name = proj_core::registry::lookup_epsg(code)
                .map(|c| c.name().to_string())
                .unwrap_or_else(|| format!("EPSG:{code}"));
            Crs {
                def: Some(format!("EPSG:{code}")),
                name,
                epsg: Some(code),
                source: "geokeys",
            }
        }
        None => {
            let cit = f
                .crs()
                .projection_citation()
                .or(f.crs().geodetic_citation())
                .map(String::from);
            Crs {
                def: None,
                name: cit.unwrap_or_else(|| "unknown".into()),
                epsg: None,
                source: "geokeys",
            }
        }
    };
    Ok(Tif {
        w: f.width() as usize,
        h: f.height() as usize,
        bands: f.band_count().max(1) as usize,
        fmt: layout.sample_format,
        bits: layout.bits_per_sample,
        nodata,
        crs,
        f,
    })
}

macro_rules! read_as {
    ($t:ty, $tif:expr, $ov:expr, $band:expr, $r0:expr, $c0:expr, $rows:expr, $cols:expr) => {{
        let a = match $ov {
            Some(o) => $tif
                .f
                .read_overview_band_window::<$t>(o, $band, $r0, $c0, $rows, $cols),
            None => $tif.f.read_band_window::<$t>($band, $r0, $c0, $rows, $cols),
        }
        .map_err(perr)?;
        a.iter().map(|v| *v as f64).collect::<Vec<f64>>()
    }};
}

impl Tif {
    /// One band window as f64, row-major.
    pub fn window(
        &self,
        ov: Option<usize>,
        band: usize,
        r0: usize,
        c0: usize,
        rows: usize,
        cols: usize,
    ) -> Result<Vec<f64>, FmtError> {
        Ok(match (self.fmt, self.bits) {
            (3, 32) => read_as!(f32, self, ov, band, r0, c0, rows, cols),
            (3, 64) => read_as!(f64, self, ov, band, r0, c0, rows, cols),
            (2, 8) => read_as!(i8, self, ov, band, r0, c0, rows, cols),
            (2, 16) => read_as!(i16, self, ov, band, r0, c0, rows, cols),
            (2, 32) => read_as!(i32, self, ov, band, r0, c0, rows, cols),
            (2, 64) => read_as!(i64, self, ov, band, r0, c0, rows, cols),
            (_, 16) => read_as!(u16, self, ov, band, r0, c0, rows, cols),
            (_, 32) => read_as!(u32, self, ov, band, r0, c0, rows, cols),
            (_, 64) => read_as!(u64, self, ov, band, r0, c0, rows, cols),
            (_, b) if b <= 8 => read_as!(u8, self, ov, band, r0, c0, rows, cols),
            (f, b) => {
                return Err(FmtError::Unsupported(format!(
                    "sample format {f} with {b} bits"
                )));
            }
        })
    }

    pub fn valid(&self, v: f64) -> bool {
        v.is_finite() && self.nodata.is_none_or(|n| v != n)
    }

    /// A band subsampled to at most `max_w` columns (and proportional rows): (values, cols, rows, step).
    /// Uses an overview when one is large enough; otherwise streams strips and keeps every `step`-th pixel.
    pub fn sampled(
        &self,
        ctx: &Ctx,
        band: usize,
        max_w: usize,
    ) -> Result<(Vec<f64>, usize, usize, f64), FmtError> {
        let step = (self.w.div_ceil(max_w.max(1)))
            .max(
                ((self.w * self.h) as f64 / FULL_READ_PIXELS as f64)
                    .sqrt()
                    .ceil() as usize,
            )
            .max(1);
        if step == 1 {
            return Ok((
                self.window(None, band, 0, 0, self.h, self.w)?,
                self.w,
                self.h,
                1.0,
            ));
        }
        // Smallest overview still at least as wide as the target.
        let target_w = self.w / step;
        let mut best: Option<(usize, usize, usize)> = None;
        for i in 0..self.f.overview_count() {
            if let Ok(ifd) = self.f.overview_ifd(i) {
                let (ow, oh) = (ifd.width() as usize, ifd.height() as usize);
                if ow >= target_w
                    && ow * oh <= FULL_READ_PIXELS * 2
                    && best.is_none_or(|b| ow < b.1)
                {
                    best = Some((i, ow, oh));
                }
            }
        }
        if let Some((i, ow, oh)) = best {
            return Ok((
                self.window(Some(i), band, 0, 0, oh, ow)?,
                ow,
                oh,
                self.w as f64 / ow as f64,
            ));
        }
        let (cols, rows) = (self.w / step, self.h / step);
        let mut out = Vec::with_capacity(cols * rows);
        let strip = step.max(256 / step * step).max(step);
        let mut r0 = 0;
        while r0 < rows * step {
            ctx.check_deadline()?;
            let n = strip.min(self.h - r0);
            let data = self.window(None, band, r0, 0, n, self.w)?;
            let mut rr = 0;
            while rr < n && (r0 + rr) / step < rows {
                if (r0 + rr) % step == 0 {
                    for c in 0..cols {
                        out.push(data[rr * self.w + c * step]);
                    }
                }
                rr += 1;
            }
            r0 += n;
        }
        Ok((out, cols, rows, step as f64))
    }

    pub fn bounds(&self) -> Option<Rect<f64>> {
        let b = self.f.geo_bounds()?;
        Some(Rect::new(
            Coord { x: b[0], y: b[1] },
            Coord { x: b[2], y: b[3] },
        ))
    }
}

#[derive(Default)]
struct Stats {
    n: usize,
    nodata: usize,
    min: f64,
    max: f64,
    sum: f64,
    sum2: f64,
}

fn stats(t: &Tif, vals: &[f64]) -> Stats {
    let mut s = Stats {
        min: f64::INFINITY,
        max: f64::NEG_INFINITY,
        ..Default::default()
    };
    for &v in vals {
        if t.valid(v) {
            s.n += 1;
            s.min = s.min.min(v);
            s.max = s.max.max(v);
            s.sum += v;
            s.sum2 += v * v;
        } else {
            s.nodata += 1;
        }
    }
    s
}

fn stats_json(s: &Stats) -> Value {
    if s.n == 0 {
        return json!({"valid": 0, "nodata": s.nodata});
    }
    let mean = s.sum / s.n as f64;
    let var = (s.sum2 / s.n as f64 - mean * mean).max(0.0);
    json!({"valid": s.n, "nodata": s.nodata, "min": s.min, "max": s.max, "mean": round4(mean), "std": round4(var.sqrt())})
}

fn round4(v: f64) -> f64 {
    (v * 1e4).round() / 1e4
}

fn compression_name(c: u16) -> String {
    match c {
        1 => "none".into(),
        5 => "LZW".into(),
        7 => "JPEG".into(),
        8 | 32946 => "Deflate".into(),
        32773 => "PackBits".into(),
        34887 => "LERC".into(),
        50000 => "ZSTD".into(),
        50001 => "WebP".into(),
        o => format!("code {o}"),
    }
}

fn inspect(ctx: &Ctx, path: &Path) -> Result<OpResult, FmtError> {
    let t = open(path)?;
    let ifd = t.f.tiff().ifd(t.f.base_ifd_index()).map_err(perr)?;
    let bounds = t.bounds();
    let wgs = bounds.and_then(|b| {
        Reproj::new(&t.crs, "EPSG:4326")
            .ok()
            .and_then(|r| r.rect(b))
    });
    let mut band_stats = Vec::new();
    let mut approx = 1.0;
    for b in 0..t.bands {
        ctx.check_deadline()?;
        let (vals, _, _, step) = t.sampled(ctx, b, 2048)?;
        approx = step;
        band_stats.push(json!({"band": b + 1, "stats": stats_json(&stats(&t, &vals))}));
    }
    let tr = t.f.transform().map(|g| json!({"origin": [g.origin_x, g.origin_y], "pixel_size": [g.pixel_width, g.pixel_height], "skew": [g.skew_x, g.skew_y]}));
    let overviews: Vec<Value> = (0..t.f.overview_count())
        .filter_map(|i| {
            t.f.overview_ifd(i)
                .ok()
                .map(|o| json!([o.width(), o.height()]))
        })
        .collect();
    let crs_kind = format!("{:?}", t.f.crs().crs_kind());
    Ok(OpResult {
        summary: json!({
            "width": t.w,
            "height": t.h,
            "bands": t.bands,
            "dtype": dtype(t.fmt, t.bits),
            "nodata": t.nodata,
            "photometric": ifd.photometric_interpretation(),
            "compression": compression_name(ifd.compression()),
            "tiled": ifd.is_tiled(),
            "tile_size": ifd.tile_width().map(|w| json!([w, ifd.tile_height()])),
            "overviews": overviews,
            "transform": tr,
            "crs": t.crs.summary(),
            "crs_detail": crs_kind.chars().take(600).collect::<String>(),
            "bbox_native": bounds.map(|b| rect_json(&b)),
            "bbox_wgs84": wgs.map(|b| rect_json(&b)),
            "stats": band_stats,
            "stats_sampling": if approx > 1.0 { format!("approximate: every {approx:.1}th pixel") } else { "exact".into() },
        }),
        outputs: vec![],
        truncated: false,
    })
}

fn to_native(t: &Tif, args: &Value) -> Result<Reproj, FmtError> {
    let c = args
        .get("coords")
        .and_then(Value::as_str)
        .unwrap_or("wgs84");
    if c.eq_ignore_ascii_case("native") || t.crs.def.is_none() {
        return Ok(Reproj::identity());
    }
    if c.eq_ignore_ascii_case("pixel") {
        return Ok(Reproj::identity());
    }
    let from = if c.eq_ignore_ascii_case("wgs84") {
        Crs::wgs84("args")
    } else {
        Crs::parse(c, "args")
    };
    Reproj::new(&from, t.crs.def.as_deref().unwrap_or("EPSG:4326"))
}

fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let t = open(path)?;
    let pixel_coords = args
        .get("coords")
        .and_then(Value::as_str)
        .is_some_and(|c| c.eq_ignore_ascii_case("pixel"));
    let rp = to_native(&t, args)?;
    let mut rows = Vec::new();
    let mut truncated = false;
    if let Some(pts) = args.get("points").and_then(Value::as_array) {
        for (i, p) in pts.iter().enumerate() {
            if i >= ctx.max_rows {
                truncated = true;
                break;
            }
            let (Some(x), Some(y)) = (
                p.get(0).and_then(Value::as_f64),
                p.get(1).and_then(Value::as_f64),
            ) else {
                return Err(FmtError::Args("points must be [[x, y], ...]".into()));
            };
            let (col, row) = if pixel_coords {
                (x, y)
            } else {
                let (nx, ny) = rp
                    .pt(x, y)
                    .ok_or_else(|| FmtError::Args(format!("point {i} cannot be transformed")))?;
                t.f.geo_to_pixel(nx, ny)
                    .ok_or_else(|| FmtError::Other("raster has no geotransform".into()))?
            };
            let (c, r) = (col.floor(), row.floor());
            if c < 0.0 || r < 0.0 || c as usize >= t.w || r as usize >= t.h {
                rows.push(json!({"point": [x, y], "inside": false}));
                continue;
            }
            let mut vals = Vec::new();
            for b in 0..t.bands {
                let v = t.window(None, b, r as usize, c as usize, 1, 1)?[0];
                vals.push(if t.valid(v) { json!(v) } else { Value::Null });
            }
            rows.push(json!({"point": [x, y], "inside": true, "pixel": [c as usize, r as usize], "values": vals}));
        }
    }
    let mut window = Value::Null;
    if let Some(w) = args.get("window").filter(|v| !v.is_null()) {
        let (c0, r0, c1, r1) = if let Some(b) = w.get("bbox").and_then(Value::as_array) {
            let a: Vec<f64> = b.iter().filter_map(Value::as_f64).collect();
            if a.len() != 4 {
                return Err(FmtError::Args(
                    "window.bbox must be [minx, miny, maxx, maxy]".into(),
                ));
            }
            let r = if pixel_coords {
                Rect::new(Coord { x: a[0], y: a[1] }, Coord { x: a[2], y: a[3] })
            } else {
                rp.rect(Rect::new(
                    Coord { x: a[0], y: a[1] },
                    Coord { x: a[2], y: a[3] },
                ))
                .ok_or_else(|| FmtError::Args("window.bbox cannot be transformed".into()))?
            };
            let (pa, pb) = if pixel_coords {
                ((r.min().x, r.min().y), (r.max().x, r.max().y))
            } else {
                let pa =
                    t.f.geo_to_pixel(r.min().x, r.max().y)
                        .ok_or_else(|| FmtError::Other("no geotransform".into()))?;
                let pb =
                    t.f.geo_to_pixel(r.max().x, r.min().y)
                        .ok_or_else(|| FmtError::Other("no geotransform".into()))?;
                (pa, pb)
            };
            (
                pa.0.min(pb.0),
                pa.1.min(pb.1),
                pa.0.max(pb.0),
                pa.1.max(pb.1),
            )
        } else {
            let g = |k: &str| w.get(k).and_then(Value::as_f64);
            let (c, r) = (g("col").unwrap_or(0.0), g("row").unwrap_or(0.0));
            (
                c,
                r,
                c + g("width").unwrap_or(t.w as f64),
                r + g("height").unwrap_or(t.h as f64),
            )
        };
        let clamp = |v: f64, hi: usize| v.floor().clamp(0.0, hi as f64) as usize;
        let (c0, r0, c1, r1) = (
            clamp(c0, t.w),
            clamp(r0, t.h),
            clamp(c1.ceil(), t.w),
            clamp(r1.ceil(), t.h),
        );
        if c1 <= c0 || r1 <= r0 {
            return Err(FmtError::Args("window does not overlap the raster".into()));
        }
        let (cols, nrows) = (c1 - c0, r1 - r0);
        if cols * nrows > 64_000_000 {
            return Err(FmtError::TooLarge(format!(
                "window {cols}x{nrows} pixels; ask for ≤ 64M pixels"
            )));
        }
        let mut bands = Vec::new();
        for b in 0..t.bands {
            ctx.check_deadline()?;
            let v = t.window(None, b, r0, c0, nrows, cols)?;
            bands.push(json!({"band": b + 1, "stats": stats_json(&stats(&t, &v))}));
        }
        window = json!({"pixel_window": {"col": c0, "row": r0, "width": cols, "height": nrows}, "bands": bands});
    }
    if rows.is_empty() && window.is_null() {
        return Err(FmtError::Args("give \"points\" and/or \"window\"".into()));
    }
    let mut outputs = vec![];
    if rows.len() > 50 {
        let headers: Vec<String> = ["x", "y", "inside"]
            .iter()
            .map(|s| s.to_string())
            .chain((1..=t.bands).map(|b| format!("band{b}")))
            .collect();
        let data: Vec<Vec<String>> = rows
            .iter()
            .map(|r| {
                let mut v = vec![
                    r["point"][0].to_string(),
                    r["point"][1].to_string(),
                    r["inside"].to_string(),
                ];
                for b in 0..t.bands {
                    v.push(
                        r.get("values")
                            .and_then(|x| x.get(b))
                            .map(|x| {
                                if x.is_null() {
                                    String::new()
                                } else {
                                    x.to_string()
                                }
                            })
                            .unwrap_or_default(),
                    );
                }
                v
            })
            .collect();
        let p = ctx.out_path("samples", "csv");
        formats::table::write_csv(&headers, &data, &p)?;
        outputs.push(Output::file(p));
    }
    Ok(OpResult {
        summary: json!({"samples": rows, "window": window, "crs": t.crs.name}),
        outputs,
        truncated,
    })
}

// ---------------------------------------------------------------- render

fn terrain(t: f64) -> [f64; 3] {
    const S: [(f64, [f64; 3]); 6] = [
        (0.0, [38.0, 115.0, 77.0]),
        (0.2, [120.0, 170.0, 90.0]),
        (0.45, [222.0, 205.0, 140.0]),
        (0.7, [170.0, 120.0, 80.0]),
        (0.88, [150.0, 140.0, 135.0]),
        (1.0, [250.0, 250.0, 250.0]),
    ];
    let t = t.clamp(0.0, 1.0);
    for w in S.windows(2) {
        if t <= w[1].0 {
            let f = (t - w[0].0) / (w[1].0 - w[0].0);
            return [0, 1, 2].map(|k| w[0].1[k] + (w[1].1[k] - w[0].1[k]) * f);
        }
    }
    S[5].1
}

fn hex(c: [f64; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0] as u8, c[1] as u8, c[2] as u8)
}

fn viridis(t: f64) -> [f64; 3] {
    let h = map::ramp(t);
    let p = |i| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0) as f64;
    [p(1), p(3), p(5)]
}

/// 2nd/98th percentile of valid values.
fn stretch(t: &Tif, v: &[f64]) -> (f64, f64) {
    let mut s: Vec<f64> = v.iter().copied().filter(|x| t.valid(*x)).collect();
    if s.is_empty() {
        return (0.0, 1.0);
    }
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let q = |p: f64| s[((s.len() - 1) as f64 * p).round() as usize];
    let (lo, hi) = (q(0.02), q(0.98));
    if hi > lo {
        (lo, hi)
    } else {
        (s[0], s[s.len() - 1].max(s[0] + 1e-9))
    }
}

pub struct Image {
    pub rgba: Vec<u8>,
    pub w: usize,
    pub h: usize,
    pub style: String,
    pub range: Option<(f64, f64)>,
    /// Vertical exaggeration used for the hillshade.
    pub z_factor: Option<f64>,
    /// Pixels (of the sampled grid) drawn as water.
    pub water_px: usize,
}

/// Muted blue for flat low water bodies.
pub const WATER: [f64; 3] = [158.0, 192.0, 214.0];

/// DEM shading options from the op args.
pub struct Shading {
    /// `None` = automatic exaggeration so the steepest decile reads at about 30°.
    pub z_factor: Option<f64>,
    pub water: bool,
}

impl Shading {
    pub fn from_args(args: &Value) -> Result<Self, FmtError> {
        let water = match args.get("water").and_then(Value::as_str).unwrap_or("auto") {
            "auto" => true,
            "off" => false,
            o => {
                return Err(FmtError::Args(format!(
                    "water must be \"auto\" or \"off\", got {o:?}"
                )));
            }
        };
        let z_factor = args
            .get("z_factor")
            .and_then(Value::as_f64)
            .filter(|z| *z > 0.0);
        Ok(Self { z_factor, water })
    }
}

/// Horn (1981) gradients in z-units per metre; NaN where the centre cell is invalid.
fn horn(t: &Tif, v: &[f64], w: usize, h: usize, dx: f64, dy: f64) -> (Vec<f64>, Vec<f64>) {
    let at = |c: isize, r: isize| {
        v[(r.clamp(0, h as isize - 1) as usize) * w + c.clamp(0, w as isize - 1) as usize]
    };
    let mut gx = vec![f64::NAN; w * h];
    let mut gy = vec![f64::NAN; w * h];
    for r in 0..h as isize {
        for c in 0..w as isize {
            let z = at(c, r);
            if !t.valid(z) {
                continue;
            }
            let g = |cc, rr| {
                let x = at(cc, rr);
                if t.valid(x) { x } else { z }
            };
            // a b c / d e f / g h i (row 0 = north)
            let (a, b, cc, d, f, gg, hh, i) = (
                g(c - 1, r - 1),
                g(c, r - 1),
                g(c + 1, r - 1),
                g(c - 1, r),
                g(c + 1, r),
                g(c - 1, r + 1),
                g(c, r + 1),
                g(c + 1, r + 1),
            );
            let k = (r as usize) * w + c as usize;
            gx[k] = ((cc + 2.0 * f + i) - (a + 2.0 * d + gg)) / (8.0 * dx);
            gy[k] = ((gg + 2.0 * hh + i) - (a + 2.0 * b + cc)) / (8.0 * dy);
        }
    }
    (gx, gy)
}

/// Large 4-connected regions of zero slope at or near the minimum value.
fn water_mask(
    t: &Tif,
    v: &[f64],
    (gx, gy): (&[f64], &[f64]),
    w: usize,
    h: usize,
    lo: f64,
    hi: f64,
) -> Vec<bool> {
    let vmin = v
        .iter()
        .copied()
        .filter(|x| t.valid(*x))
        .fold(f64::INFINITY, f64::min);
    let tol = ((hi - lo) * 0.02).max(0.0);
    let flat: Vec<bool> = (0..w * h)
        .map(|k| t.valid(v[k]) && v[k] <= vmin + tol && gx[k] == 0.0 && gy[k] == 0.0)
        .collect();
    let min_size = ((w * h) / 200).max(16);
    let mut out = vec![false; w * h];
    let mut seen = vec![false; w * h];
    let mut stack = Vec::new();
    for start in 0..w * h {
        if !flat[start] || seen[start] {
            continue;
        }
        let mut comp = Vec::new();
        seen[start] = true;
        stack.push(start);
        while let Some(k) = stack.pop() {
            comp.push(k);
            let (r, c) = (k / w, k % w);
            let mut push = |n: usize| {
                if flat[n] && !seen[n] {
                    seen[n] = true;
                    stack.push(n);
                }
            };
            if c > 0 {
                push(k - 1);
            }
            if c + 1 < w {
                push(k + 1);
            }
            if r > 0 {
                push(k - w);
            }
            if r + 1 < h {
                push(k + w);
            }
        }
        if comp.len() >= min_size {
            for k in comp {
                out[k] = true;
            }
        }
    }
    // Shore cells at water level whose 3×3 window touches land have a slope; take them in when they border water.
    (0..w * h)
        .map(|k| {
            if out[k] {
                return true;
            }
            if !(t.valid(v[k]) && v[k] <= vmin + tol) {
                return false;
            }
            let (r, c) = (k / w, k % w);
            (c > 0 && out[k - 1])
                || (c + 1 < w && out[k + 1])
                || (r > 0 && out[k - w])
                || (r + 1 < h && out[k + w])
        })
        .collect()
}

/// Colour the raster (subsampled to ≤ `max_w` columns).
pub fn colorize(
    ctx: &Ctx,
    t: &Tif,
    style: Option<&str>,
    max_w: usize,
    fixed: Option<(f64, f64)>,
    shading: &Shading,
) -> Result<Image, FmtError> {
    let rgb_like = t.bands >= 3 && style.is_none_or(|s| s == "rgb");
    if rgb_like {
        let mut chans = Vec::new();
        let (mut w, mut h) = (0, 0);
        for b in 0..3 {
            let (v, cw, ch, _) = t.sampled(ctx, b, max_w)?;
            w = cw;
            h = ch;
            chans.push(v);
        }
        let alpha = if t.bands >= 4 && t.bits == 8 {
            Some(t.sampled(ctx, 3, max_w)?.0)
        } else {
            None
        };
        let ranges: Vec<(f64, f64)> = if t.bits == 8 {
            vec![(0.0, 255.0); 3]
        } else {
            chans.iter().map(|c| stretch(t, c)).collect()
        };
        let mut rgba = Vec::with_capacity(w * h * 4);
        for i in 0..w * h {
            let mut valid = true;
            for (k, c) in chans.iter().enumerate() {
                let (lo, hi) = ranges[k];
                if !t.valid(c[i]) {
                    valid = false;
                }
                rgba.push((((c[i] - lo) / (hi - lo)).clamp(0.0, 1.0) * 255.0) as u8);
            }
            rgba.push(match &alpha {
                Some(a) => a[i] as u8,
                None if valid => 255,
                None => 0,
            });
        }
        return Ok(Image {
            rgba,
            w,
            h,
            style: "rgb".into(),
            range: None,
            z_factor: None,
            water_px: 0,
        });
    }
    let (v, w, h, step) = t.sampled(ctx, 0, max_w)?;
    let (lo, hi) = fixed.unwrap_or_else(|| {
        if t.bits == 8 && t.fmt == 1 && t.bands == 1 && style.is_none() {
            (0.0, 255.0)
        } else {
            stretch(t, &v)
        }
    });
    let dem_like = t.bands == 1 && (t.fmt == 3 || (t.fmt == 2 && t.bits >= 16));
    let style = style
        .unwrap_or(if dem_like { "hillshade" } else { "gray" })
        .to_string();
    let terrain_style = style == "hillshade" || style == "terrain";
    // Cell size in metres (degrees → m at the raster's mid-latitude for geographic CRSs).
    let (mut dx, mut dy) =
        t.f.transform()
            .map(|g| (g.pixel_width.abs() * step, g.pixel_height.abs() * step))
            .unwrap_or((step, step));
    if t.crs.is_geographic()
        && let Some(b) = t.bounds()
    {
        let lat = b.center().y.to_radians();
        dx *= 111_320.0 * lat.cos();
        dy *= 110_574.0;
    }
    let grads = if terrain_style {
        Some(horn(t, &v, w, h, dx, dy))
    } else {
        None
    };
    let water = match (&grads, shading.water) {
        (Some((gx, gy)), true) => water_mask(t, &v, (gx, gy), w, h, lo, hi),
        _ => vec![false; w * h],
    };
    // Hillshade (Horn gradients, sun azimuth 315°, altitude 45°) with a z-factor.
    let mut z_used = None;
    let shade: Option<Vec<f64>> = match (&grads, style == "hillshade") {
        (Some((gx, gy)), true) => {
            let z = shading.z_factor.unwrap_or_else(|| {
                // Auto exaggeration: the 90th-percentile land slope reads as ~30°, between 1× and 50×.
                let mut mags: Vec<f64> = (0..w * h)
                    .filter(|k| gx[*k].is_finite() && !water[*k])
                    .map(|k| gx[k].hypot(gy[k]))
                    .filter(|m| *m > 0.0)
                    .collect();
                if mags.is_empty() {
                    return 1.0;
                }
                mags.sort_by(f64::total_cmp);
                let p90 = mags[(mags.len() - 1) * 9 / 10];
                (30f64.to_radians().tan() / p90).clamp(1.0, 50.0)
            });
            z_used = Some((z * 100.0).round() / 100.0);
            let zen = 45f64.to_radians();
            let az = (360.0f64 - 315.0 + 90.0).rem_euclid(360.0).to_radians();
            let flat = zen.cos();
            Some(
                (0..w * h)
                    .map(|k| {
                        if !gx[k].is_finite() {
                            return 1.0;
                        }
                        let (sx, sy) = (gx[k] * z, gy[k] * z);
                        let slope = sx.hypot(sy).atan();
                        let aspect = sy.atan2(-sx);
                        let hs = (zen.cos() * slope.cos()
                            + zen.sin() * slope.sin() * (az - aspect).cos())
                        .max(0.0);
                        // 0.6 strength, normalised so flat ground keeps its ramp colour.
                        (0.4 + 0.6 * hs / flat).min(1.25)
                    })
                    .collect(),
            )
        }
        _ => None,
    };
    let mut rgba = Vec::with_capacity(w * h * 4);
    let mut water_px = 0;
    for i in 0..w * h {
        let x = v[i];
        if !t.valid(x) {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let n = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
        let c = if water[i] {
            water_px += 1;
            WATER
        } else {
            match style.as_str() {
                "viridis" => viridis(n),
                "terrain" => terrain(n),
                "hillshade" => {
                    let k = shade.as_ref().map(|s| s[i]).unwrap_or(1.0);
                    terrain(n).map(|b| (b * k).min(255.0))
                }
                _ => [n * 255.0; 3],
            }
        };
        rgba.extend_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, 255]);
    }
    Ok(Image {
        rgba,
        w,
        h,
        style,
        range: Some((lo, hi)),
        z_factor: z_used,
        water_px,
    })
}

pub fn png_bytes(img: &Image) -> Result<Vec<u8>, FmtError> {
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, img.w as u32, img.h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc
            .write_header()
            .map_err(|e| FmtError::Other(e.to_string()))?;
        wr.write_image_data(&img.rgba)
            .map_err(|e| FmtError::Other(e.to_string()))?;
    }
    Ok(buf)
}

fn ramp_stops(style: &str) -> Vec<String> {
    (0..=10)
        .map(|i| {
            let t = i as f64 / 10.0;
            match style {
                "viridis" => map::ramp(t),
                "terrain" | "hillshade" => hex(terrain(t)),
                _ => hex([t * 255.0; 3]),
            }
        })
        .collect()
}

pub fn render_map(
    ctx: &Ctx,
    t: &Tif,
    name: &str,
    title: &str,
    args: &Value,
    fixed: Option<(f64, f64)>,
    stem: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf, Image), FmtError> {
    let width = args
        .get("width")
        .and_then(Value::as_u64)
        .unwrap_or(1600)
        .clamp(200, 8000) as u32;
    let style = args
        .get("style")
        .and_then(Value::as_str)
        .filter(|s| *s != "auto");
    let img = colorize(
        ctx,
        t,
        style,
        (width as usize).min(4096),
        fixed,
        &Shading::from_args(args)?,
    )?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes(&img)?);
    let ext = t.bounds().unwrap_or(Rect::new(
        Coord {
            x: 0.0,
            y: -(t.h as f64),
        },
        Coord {
            x: t.w as f64,
            y: 0.0,
        },
    ));
    let (extent, _, _) = map::fit_extent(ext, 0.0);
    let colorbar = img.range.filter(|_| img.style != "rgb").map(|(lo, hi)| {
        (
            args.get("band_label")
                .and_then(Value::as_str)
                .unwrap_or("band 1")
                .to_string(),
            lo,
            hi,
            ramp_stops(&img.style),
        )
    });
    let spec = MapSpec {
        title: title.to_string(),
        subtitle: format!(
            "{} × {} px · {} band(s) {} · {} · style {}{}",
            t.w,
            t.h,
            t.bands,
            dtype(t.fmt, t.bits),
            t.crs.name,
            img.style,
            img.z_factor
                .map(|z| format!(" (sun 315°/45°, z-factor {z})"))
                .unwrap_or_default()
        ),
        extent,
        legend_title: None,
        legend: if img.water_px > 0 {
            vec![LegendItem {
                color: hex(WATER),
                kind: 2,
                label: "water (flat, at minimum)".into(),
            }]
        } else {
            vec![]
        },
        graticule: args
            .get("graticule")
            .and_then(Value::as_bool)
            .unwrap_or(true)
            && t.crs.def.is_some(),
        // Terrain reads better interpolated; imagery and classes keep crisp pixels when blown up.
        image: Some((
            b64,
            ext,
            img.style == "hillshade" || img.style == "terrain" || img.w * 4 >= width as usize,
        )),
        colorbar,
    };
    let disp = Display::Native;
    let tw = disp.to_wgs84(&t.crs);
    let fw = disp.from_wgs84(&t.crs);
    let svg = map::map_svg(&spec, &[], tw.as_ref(), fw.as_ref());
    let svg_p = ctx.out_path(stem, "svg");
    std::fs::write(&svg_p, &svg)?;
    let png_p = ctx.out_path(stem, "png");
    formats::render::svg_to_png(&svg, &png_p, width)?;
    let _ = name;
    Ok((png_p, svg_p, img))
}

fn file_stem(p: &Path) -> String {
    p.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("raster")
        .to_string()
}

fn render(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let t = open(path)?;
    let stem = file_stem(path);
    let title = args
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&stem)
        .to_string();
    let (png, svg, img) = render_map(ctx, &t, &stem, &title, args, None, &format!("{stem}-map"))?;
    Ok(OpResult {
        summary: json!({
            "style": img.style,
            "value_range": img.range,
            "z_factor": img.z_factor,
            "water_fraction": round4(img.water_px as f64 / (img.w * img.h).max(1) as f64),
            "image_px": [img.w, img.h],
            "crs": t.crs.name,
            "drawn_in": "native CRS",
        }),
        outputs: vec![Output::file(png), Output::file(svg)],
        truncated: false,
    })
}

fn convert(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    let t = open(path)?;
    let stem = file_stem(path);
    match to.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "png" => {
            // The raster itself, coloured, full resolution up to max_width; no map furniture.
            let max_w = args
                .get("max_width")
                .and_then(Value::as_u64)
                .unwrap_or(8192) as usize;
            let img = colorize(
                ctx,
                &t,
                args.get("style")
                    .and_then(Value::as_str)
                    .filter(|s| *s != "auto"),
                max_w,
                None,
                &Shading::from_args(args)?,
            )?;
            let p = ctx.out_path(&stem, "png");
            std::fs::write(&p, png_bytes(&img)?)?;
            // World file so GIS tools can place the PNG.
            let mut outputs = vec![Output::file(&p)];
            if let Some(g) = t.f.transform() {
                let sx = t.w as f64 / img.w as f64;
                let sy = t.h as f64 / img.h as f64;
                let (ox, oy) = (g.origin_x, g.origin_y);
                let pw = g.pixel_width * sx;
                let ph = g.pixel_height * sy;
                let wf = format!(
                    "{pw}\n{}\n{}\n{ph}\n{}\n{}\n",
                    g.skew_y * sx,
                    g.skew_x * sy,
                    ox + pw / 2.0,
                    oy + ph / 2.0
                );
                let wp = p.with_extension("pgw");
                std::fs::write(&wp, wf)?;
                outputs.push(Output::file(wp));
            }
            Ok(OpResult {
                summary: json!({"output": p.display().to_string(), "image_px": [img.w, img.h], "style": img.style, "value_range": img.range, "crs": t.crs.name}),
                outputs,
                truncated: false,
            })
        }
        "csv" => {
            if t.w * t.h > 2_000_000 {
                return Err(FmtError::TooLarge(format!(
                    "{}x{} pixels; CSV export is limited to 2M pixels (use query.window)",
                    t.w, t.h
                )));
            }
            let bands: Vec<Vec<f64>> = (0..t.bands)
                .map(|b| t.window(None, b, 0, 0, t.h, t.w))
                .collect::<Result<_, _>>()?;
            let mut headers = vec!["col".to_string(), "row".into(), "x".into(), "y".into()];
            headers.extend((1..=t.bands).map(|b| format!("band{b}")));
            let mut rows = Vec::with_capacity(t.w * t.h);
            for r in 0..t.h {
                for c in 0..t.w {
                    let (x, y) =
                        t.f.pixel_to_geo(c as f64 + 0.5, r as f64 + 0.5)
                            .unwrap_or((c as f64, r as f64));
                    let mut row = vec![c.to_string(), r.to_string(), x.to_string(), y.to_string()];
                    for b in &bands {
                        let v = b[r * t.w + c];
                        row.push(if t.valid(v) {
                            v.to_string()
                        } else {
                            String::new()
                        });
                    }
                    rows.push(row);
                }
            }
            let p = ctx.out_path(&stem, "csv");
            formats::table::write_csv(&headers, &rows, &p)?;
            Ok(OpResult {
                summary: json!({"output": p.display().to_string(), "rows": rows.len(), "columns": headers}),
                outputs: vec![Output::file(p)],
                truncated: false,
            })
        }
        o => Err(FmtError::Unsupported(format!(
            "convert GeoTIFF to {o:?}; supported: png, csv"
        ))),
    }
}

fn diff(ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let ta = open(a)?;
    let tb = open(b)?;
    if (ta.w, ta.h, ta.bands) != (tb.w, tb.h, tb.bands) {
        return Err(FmtError::Args(format!(
            "rasters differ in shape: {}x{}x{} vs {}x{}x{}; diff needs the same grid",
            ta.w, ta.h, ta.bands, tb.w, tb.h, tb.bands
        )));
    }
    let tol = args.get("tolerance").and_then(Value::as_f64).unwrap_or(0.0);
    let mut bands = Vec::new();
    let mut any_changed = 0usize;
    for band in 0..ta.bands {
        let (va, _, _, step) = ta.sampled(ctx, band, 4096)?;
        let (vb, _, _, _) = tb.sampled(ctx, band, 4096)?;
        let (mut changed, mut sum, mut maxd, mut n) = (0usize, 0.0, 0f64, 0usize);
        for (x, y) in va.iter().zip(&vb) {
            if ta.valid(*x) && tb.valid(*y) {
                let d = (y - x).abs();
                n += 1;
                sum += d;
                maxd = maxd.max(d);
                if d > tol {
                    changed += 1;
                }
            } else if ta.valid(*x) != tb.valid(*y) {
                changed += 1;
            }
        }
        any_changed += changed;
        bands.push(json!({"band": band + 1, "changed_pixels": changed, "mean_abs_diff": if n > 0 { round4(sum / n as f64) } else { 0.0 }, "max_abs_diff": maxd, "sampling_step": step}));
    }
    let geo_same =
        ta.f.transform()
            .map(|g| (g.origin_x, g.origin_y, g.pixel_width, g.pixel_height))
            == tb
                .f
                .transform()
                .map(|g| (g.origin_x, g.origin_y, g.pixel_width, g.pixel_height));
    // Same stretch for both images so colours compare.
    let (v0, _, _, _) = ta.sampled(ctx, 0, 1600)?;
    let (v1, _, _, _) = tb.sampled(ctx, 0, 1600)?;
    let (l0, h0) = stretch(&ta, &v0);
    let (l1, h1) = stretch(&tb, &v1);
    let fixed = Some((l0.min(l1), h0.max(h1)));
    let (pa, _, _) = render_map(
        ctx,
        &ta,
        "a",
        &format!("Before: {}", file_stem(a)),
        args,
        fixed,
        &format!("{}-before", file_stem(a)),
    )?;
    let (pb, _, _) = render_map(
        ctx,
        &tb,
        "b",
        &format!("After: {}", file_stem(b)),
        args,
        fixed,
        &format!("{}-after", file_stem(b)),
    )?;
    Ok(OpResult {
        summary: json!({"identical": any_changed == 0, "same_georeference": geo_same, "same_crs": ta.crs.epsg == tb.crs.epsg, "tolerance": tol, "bands": bands}),
        outputs: vec![
            Output::file(pa).with_role("before"),
            Output::file(pb).with_role("after"),
        ],
        truncated: false,
    })
}

fn schema(op: Op) -> Value {
    let coords = json!({"type": "string", "default": "wgs84", "description": "CRS of the given coordinates: \"wgs84\" (lon/lat), \"native\" (the raster's CRS), \"pixel\" (col/row) or an EPSG code."});
    let style = json!({"type": "string", "enum": ["auto", "gray", "viridis", "terrain", "hillshade", "rgb"], "default": "auto", "description": "auto: RGB for 3+ bands, hillshaded terrain for single-band int16/float (DEMs), grayscale otherwise."});
    let z_factor = json!({"type": "number", "description": "Hillshade vertical exaggeration. Default: automatic (1–50×) so the steeper land slopes read at about 30°; the value used is reported."});
    let water = json!({"type": "string", "enum": ["auto", "off"], "default": "auto", "description": "auto: draw large flat regions at or near the minimum value (lakes, sea) as water for terrain/hillshade styles."});
    match op {
        Op::Inspect => json!({"type": "object", "properties": {}}),
        Op::Query => json!({"type": "object", "properties": {
            "points": {"type": "array", "items": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2}, "description": "Sample every band at these [x, y] points."},
            "window": {"type": "object", "description": "Per-band statistics over a window: {bbox: [minx, miny, maxx, maxy]} in `coords`, or pixel {col, row, width, height}.", "properties": {
                "bbox": {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4},
                "col": {"type": "integer"}, "row": {"type": "integer"}, "width": {"type": "integer"}, "height": {"type": "integer"}}},
            "coords": coords}}),
        Op::Render => json!({"type": "object", "properties": {
            "style": style, "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."},
            "title": {"type": "string"}, "band_label": {"type": "string", "description": "Colour-bar caption (e.g. \"elevation (m)\")."},
            "graticule": {"type": "boolean", "default": true},
            "z_factor": z_factor, "water": water}}),
        Op::Convert => json!({"type": "object", "properties": {
            "style": style, "z_factor": z_factor, "water": water,
            "max_width": {"type": "integer", "default": 8192, "description": "png: subsample wider rasters to this many columns. A .pgw world file is written alongside."}},
            "description": "to = png (coloured raster + world file) or csv (col,row,x,y,band values; ≤ 2M pixels)."}),
        Op::Diff => json!({"type": "object", "properties": {
            "tolerance": {"type": "number", "default": 0, "description": "Absolute difference below which a pixel counts as unchanged."},
            "style": style, "z_factor": z_factor, "water": water, "width": {"type": "integer", "default": 1600}}}),
        Op::Edit => json!({"type": "object"}),
    }
}

impl Format for GeoTiffFormat {
    fn info(&self) -> &'static FormatInfo {
        &GEOTIFF
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let tiff = head.len() >= 4
            && (head[..4] == *b"II*\0"
                || head[..4] == *b"MM\0*"
                || head[..4] == *b"II+\0"
                || head[..4] == *b"MM\0+");
        if !tiff {
            return 0;
        }
        // GeoKeyDirectory tag 34735 (0x87AF) in the first IFD bytes ⇒ GeoTIFF.
        let geo = head
            .windows(2)
            .any(|w| w == [0xAF, 0x87] || w == [0x87, 0xAF]);
        match (geo, crate::ext(path).as_str()) {
            (true, _) => 95,
            (false, "tif" | "tiff") => 50,
            _ => 30,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        schema(op)
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, path)
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query(ctx, path, args)
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render(ctx, path, args)
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert(ctx, path, to, args)
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff(ctx, a, b, args)
    }
}
