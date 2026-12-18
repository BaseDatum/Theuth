//! Format-independent ops over the streamed [`P`] model: stats, filters, sampling, writers, render, diff.

use crate::model::{self, Cloud, Kind, P, Schema, attr};
use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULT_WIDTH: u32 = 1600;
pub const DEFAULT_RENDER_POINTS: u64 = 2_000_000;
pub const DEFAULT_SCAN_POINTS: u64 = 50_000_000;
pub const DEFAULT_CSV_POINTS: u64 = 1_000_000;

fn perr<E: std::fmt::Display>(e: E) -> FmtError {
    FmtError::Parse(e.to_string())
}

fn arg_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

// ---------------------------------------------------------------- classification names / colours

pub fn class_name(c: u8) -> &'static str {
    match c {
        0 => "created, never classified",
        1 => "unclassified",
        2 => "ground",
        3 => "low vegetation",
        4 => "medium vegetation",
        5 => "high vegetation",
        6 => "building",
        7 => "low point (noise)",
        8 => "model key-point",
        9 => "water",
        10 => "rail",
        11 => "road surface",
        12 => "overlap",
        13 => "wire - guard (shield)",
        14 => "wire - conductor (phase)",
        15 => "transmission tower",
        16 => "wire-structure connector",
        17 => "bridge deck",
        18 => "high noise",
        19 => "overhead structure",
        20 => "ignored ground",
        21 => "snow",
        22 => "temporal exclusion",
        23..=63 => "reserved",
        _ => "user definable",
    }
}

pub fn class_color(c: u8) -> [u8; 3] {
    match c {
        // Dark enough to read on the renderer's white background.
        0 => [105, 105, 110],
        1 => [140, 140, 150],
        2 => [170, 120, 60],
        3 => [150, 230, 120],
        4 => [60, 180, 60],
        5 => [10, 110, 30],
        6 => [225, 60, 50],
        7 | 18 => [255, 0, 255],
        8 => [255, 240, 0],
        9 => [40, 110, 235],
        10 => [120, 80, 50],
        11 => [80, 80, 90],
        12 => [255, 180, 200],
        13 | 14 | 16 => [255, 200, 0],
        15 => [255, 130, 0],
        17 => [170, 130, 255],
        19 => [0, 200, 200],
        _ => {
            // Stable, saturated colour for anything else.
            let h = (c as u32).wrapping_mul(2_654_435_761) >> 24;
            hsv(h as f32 / 255.0 * 360.0, 0.75, 0.95)
        }
    }
}

fn hsv(h: f32, s: f32, v: f32) -> [u8; 3] {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [r, g, b].map(|t| ((t + m) * 255.0).round() as u8)
}

/// A perceptual-ish blue→cyan→green→yellow→red ramp for t in 0..1.
pub fn ramp(t: f64) -> [u8; 3] {
    const STOPS: [[f64; 3]; 6] = [
        [48.0, 18.0, 59.0],
        [40.0, 120.0, 230.0],
        [30.0, 200.0, 190.0],
        [120.0, 220.0, 70.0],
        [250.0, 190.0, 40.0],
        [200.0, 30.0, 20.0],
    ];
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let s = t * (STOPS.len() - 1) as f64;
    let i = (s.floor() as usize).min(STOPS.len() - 2);
    let f = s - i as f64;
    let (a, b) = (STOPS[i], STOPS[i + 1]);
    [0, 1, 2].map(|k| (a[k] + (b[k] - a[k]) * f).round() as u8)
}

// ---------------------------------------------------------------- stats

#[derive(Clone, Copy, Debug)]
pub struct Acc {
    pub min: f64,
    pub max: f64,
    sum: f64,
    sumsq: f64,
    n: u64,
}

impl Default for Acc {
    fn default() -> Self {
        Acc {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            sum: 0.0,
            sumsq: 0.0,
            n: 0,
        }
    }
}

impl Acc {
    fn add(&mut self, v: f64) {
        if !v.is_finite() {
            return;
        }
        self.min = self.min.min(v);
        self.max = self.max.max(v);
        self.sum += v;
        self.sumsq += v * v;
        self.n += 1;
    }
    pub fn mean(&self) -> f64 {
        if self.n == 0 {
            f64::NAN
        } else {
            self.sum / self.n as f64
        }
    }
    fn std(&self) -> f64 {
        if self.n == 0 {
            return f64::NAN;
        }
        let m = self.mean();
        (self.sumsq / self.n as f64 - m * m).max(0.0).sqrt()
    }
    fn json(&self) -> Value {
        if self.n == 0 {
            return Value::Null;
        }
        json!({"min": num(self.min), "max": num(self.max), "mean": num(self.mean()), "std": num(self.std())})
    }
}

/// Round for JSON: keeps summaries short without hiding real differences.
pub fn num(v: f64) -> Value {
    if !v.is_finite() {
        return Value::Null;
    }
    let r = if v.abs() >= 1000.0 {
        (v * 1000.0).round() / 1000.0
    } else {
        (v * 1e6).round() / 1e6
    };
    json!(r)
}

pub struct Stats {
    pub n: u64,
    pub names: Vec<&'static str>,
    pub accs: Vec<Acc>,
    pub class: Vec<u64>,
    pub returns: BTreeMap<(u8, u8), u64>,
    pub src: BTreeMap<u16, u64>,
    schema: Schema,
}

impl Stats {
    pub fn new(schema: &Schema) -> Self {
        let names = schema.columns();
        Stats {
            n: 0,
            accs: vec![Acc::default(); names.len()],
            names,
            class: vec![0; 256],
            returns: BTreeMap::new(),
            src: BTreeMap::new(),
            schema: schema.clone(),
        }
    }

    pub fn add(&mut self, p: &P) {
        self.n += 1;
        for (name, acc) in self.names.iter().zip(self.accs.iter_mut()) {
            acc.add(attr(p, name));
        }
        if self.schema.classification {
            self.class[p.class as usize] += 1;
        }
        if self.schema.returns {
            *self.returns.entry((p.ret, p.nret)).or_default() += 1;
        }
        if self.schema.src.is_some() && self.src.len() < 4096 {
            *self.src.entry(p.src).or_default() += 1;
        } else if let Some(c) = self.src.get_mut(&p.src) {
            *c += 1;
        }
    }

    pub fn acc(&self, name: &str) -> Option<&Acc> {
        self.names
            .iter()
            .position(|n| *n == name)
            .map(|i| &self.accs[i])
    }

    pub fn bounds(&self) -> Option<([f64; 3], [f64; 3])> {
        if self.n == 0 {
            return None;
        }
        let a = |i: usize| self.accs[i];
        Some((
            [a(0).min, a(1).min, a(2).min],
            [a(0).max, a(1).max, a(2).max],
        ))
    }

    pub fn class_hist(&self) -> Vec<Value> {
        self.class
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(c, n)| {
                json!({"code": c, "name": class_name(c as u8), "count": n,
                       "percent": num(*n as f64 * 100.0 / self.n.max(1) as f64)})
            })
            .collect()
    }

    pub fn json(&self, max_rows: usize) -> Value {
        let mut m = Map::new();
        m.insert("points".into(), json!(self.n));
        if let Some((lo, hi)) = self.bounds() {
            m.insert("bounds".into(), bounds_json(lo, hi));
        }
        let mut attrs = Map::new();
        for (n, a) in self.names.iter().zip(&self.accs) {
            attrs.insert((*n).into(), a.json());
        }
        m.insert("attributes".into(), Value::Object(attrs));
        if self.schema.classification {
            m.insert("classification".into(), json!(self.class_hist()));
        }
        if self.schema.returns {
            let r: Vec<Value> = self
                .returns
                .iter()
                .map(|((r, n), c)| json!({"return": r, "of": n, "count": c}))
                .take(max_rows)
                .collect();
            m.insert("returns".into(), json!(r));
        }
        if let Some(name) = self.schema.src {
            let s: Vec<Value> = self
                .src
                .iter()
                .map(|(id, c)| json!({"id": id, "count": c}))
                .take(max_rows)
                .collect();
            m.insert(format!("{name}_counts"), json!(s));
        }
        Value::Object(m)
    }
}

pub fn bounds_json(lo: [f64; 3], hi: [f64; 3]) -> Value {
    json!({"min": lo.map(num), "max": hi.map(num), "size": [num(hi[0]-lo[0]), num(hi[1]-lo[1]), num(hi[2]-lo[2])]})
}

/// One streamed pass of stats over (filtered) points, capped at `max_points` and the deadline.
pub fn stats_pass(
    cloud: &Cloud,
    ctx: &Ctx,
    filter: &Filter,
    max_points: u64,
) -> Result<(Stats, bool), FmtError> {
    let mut st = Stats::new(&cloud.schema);
    let mut seen = 0u64;
    let mut complete = true;
    scan_filtered(cloud, ctx, filter, &mut |pts| {
        for p in pts {
            if filter.matches(p) {
                st.add(p);
            }
        }
        seen += pts.len() as u64;
        if seen >= max_points {
            complete = seen >= cloud.count;
            return Ok(false);
        }
        Ok(true)
    })?;
    Ok((st, complete))
}

// ---------------------------------------------------------------- filter

#[derive(Default, Debug)]
pub struct Filter {
    bbox: Option<[f64; 6]>,
    polygon: Option<(Vec<[f64; 2]>, [f64; 4])>,
    classes: Option<Vec<bool>>,
    exclude: Option<Vec<bool>>,
    returns: Option<Ret>,
    z: (f64, f64),
    intensity: (f64, f64),
    src: Option<Vec<u16>>,
    active: bool,
}

#[derive(Debug, Clone, Copy)]
enum Ret {
    First,
    Last,
    Single,
    Multiple,
    Intermediate,
    Nth(u8),
}

fn class_mask(v: &Value, key: &str) -> Result<Option<Vec<bool>>, FmtError> {
    let Some(arr) = v.get(key) else {
        return Ok(None);
    };
    let arr = arr
        .as_array()
        .ok_or_else(|| FmtError::Args(format!("filter.{key} must be an array of class codes")))?;
    let mut m = vec![false; 256];
    for c in arr {
        let c = c
            .as_u64()
            .filter(|c| *c < 256)
            .ok_or_else(|| FmtError::Args(format!("filter.{key}: bad code {c}")))?;
        m[c as usize] = true;
    }
    Ok(Some(m))
}

fn f64s(v: &Value, what: &str) -> Result<Vec<f64>, FmtError> {
    v.as_array()
        .ok_or_else(|| FmtError::Args(format!("{what} must be an array of numbers")))?
        .iter()
        .map(|x| {
            x.as_f64()
                .ok_or_else(|| FmtError::Args(format!("{what}: {x} is not a number")))
        })
        .collect()
}

impl Filter {
    pub fn none() -> Self {
        Filter {
            z: (f64::NEG_INFINITY, f64::INFINITY),
            intensity: (f64::NEG_INFINITY, f64::INFINITY),
            ..Filter::default()
        }
    }

    pub fn parse(args: &Value) -> Result<Self, FmtError> {
        let mut f = Filter::none();
        let Some(v) = args.get("filter").filter(|v| !v.is_null()) else {
            return Ok(f);
        };
        if !v.is_object() {
            return Err(FmtError::Args("filter must be an object".into()));
        }
        if let Some(b) = v.get("bbox") {
            let b = f64s(b, "filter.bbox")?;
            f.bbox =
                Some(match b.len() {
                    4 => [b[0], b[1], f64::NEG_INFINITY, b[2], b[3], f64::INFINITY],
                    6 => [b[0], b[1], b[2], b[3], b[4], b[5]],
                    _ => return Err(FmtError::Args(
                        "filter.bbox is [minx,miny,maxx,maxy] or [minx,miny,minz,maxx,maxy,maxz]"
                            .into(),
                    )),
                });
        }
        if let Some(p) = v.get("polygon") {
            let ring: Vec<[f64; 2]> = p
                .as_array()
                .ok_or_else(|| FmtError::Args("filter.polygon must be [[x,y],...]".into()))?
                .iter()
                .map(|xy| {
                    let xy = f64s(xy, "filter.polygon vertex")?;
                    if xy.len() < 2 {
                        return Err(FmtError::Args("filter.polygon vertices are [x,y]".into()));
                    }
                    Ok([xy[0], xy[1]])
                })
                .collect::<Result<_, _>>()?;
            if ring.len() < 3 {
                return Err(FmtError::Args(
                    "filter.polygon needs at least 3 vertices".into(),
                ));
            }
            let mut bb = [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ];
            for [x, y] in &ring {
                bb = [bb[0].min(*x), bb[1].min(*y), bb[2].max(*x), bb[3].max(*y)];
            }
            f.polygon = Some((ring, bb));
        }
        f.classes = class_mask(v, "classification")?;
        f.exclude = class_mask(v, "exclude_classification")?;
        if let Some(r) = v.get("returns") {
            f.returns = Some(match (r.as_str(), r.as_u64()) {
                (Some("first"), _) => Ret::First,
                (Some("last"), _) => Ret::Last,
                (Some("single"), _) => Ret::Single,
                (Some("multiple"), _) => Ret::Multiple,
                (Some("intermediate"), _) => Ret::Intermediate,
                (_, Some(n)) if n < 256 => Ret::Nth(n as u8),
                _ => return Err(FmtError::Args(
                    "filter.returns is first|last|single|multiple|intermediate or a return number"
                        .into(),
                )),
            });
        }
        let num = |k: &str, d: f64| v.get(k).and_then(Value::as_f64).unwrap_or(d);
        f.z = (num("z_min", f64::NEG_INFINITY), num("z_max", f64::INFINITY));
        f.intensity = (
            num("intensity_min", f64::NEG_INFINITY),
            num("intensity_max", f64::INFINITY),
        );
        if let Some(s) = v.get("source_ids") {
            f.src = Some(
                f64s(s, "filter.source_ids")?
                    .into_iter()
                    .map(|x| x as u16)
                    .collect(),
            );
        }
        f.active = f.bbox.is_some()
            || f.polygon.is_some()
            || f.classes.is_some()
            || f.exclude.is_some()
            || f.returns.is_some()
            || f.src.is_some()
            || f.z != (f64::NEG_INFINITY, f64::INFINITY)
            || f.intensity != (f64::NEG_INFINITY, f64::INFINITY);
        Ok(f)
    }

    /// The axis-aligned box every matching point lies in (bbox, polygon extent, z range), if limited.
    pub fn region(&self) -> Option<[f64; 6]> {
        let inf = f64::INFINITY;
        let mut r = [-inf, -inf, self.z.0, inf, inf, self.z.1];
        if let Some(b) = &self.bbox {
            for k in 0..3 {
                r[k] = r[k].max(b[k]);
                r[k + 3] = r[k + 3].min(b[k + 3]);
            }
        }
        if let Some((_, bb)) = &self.polygon {
            r = [
                r[0].max(bb[0]),
                r[1].max(bb[1]),
                r[2],
                r[3].min(bb[2]),
                r[4].min(bb[3]),
                r[5],
            ];
        }
        r.iter().any(|v| v.is_finite()).then_some(r)
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn matches(&self, p: &P) -> bool {
        if !self.active {
            return true;
        }
        if let Some(b) = &self.bbox
            && (p.x < b[0] || p.y < b[1] || p.z < b[2] || p.x > b[3] || p.y > b[4] || p.z > b[5])
        {
            return false;
        }
        if p.z < self.z.0 || p.z > self.z.1 {
            return false;
        }
        let i = p.intensity as f64;
        if i < self.intensity.0 || i > self.intensity.1 {
            return false;
        }
        if let Some(m) = &self.classes
            && !m[p.class as usize]
        {
            return false;
        }
        if let Some(m) = &self.exclude
            && m[p.class as usize]
        {
            return false;
        }
        if let Some(r) = self.returns {
            let ok = match r {
                Ret::First => p.ret == 1,
                Ret::Last => p.ret == p.nret,
                Ret::Single => p.nret == 1,
                Ret::Multiple => p.nret > 1,
                Ret::Intermediate => p.ret > 1 && p.ret < p.nret,
                Ret::Nth(n) => p.ret == n,
            };
            if !ok {
                return false;
            }
        }
        if let Some(s) = &self.src
            && !s.contains(&p.src)
        {
            return false;
        }
        if let Some((ring, bb)) = &self.polygon
            && (p.x < bb[0]
                || p.y < bb[1]
                || p.x > bb[2]
                || p.y > bb[3]
                || !in_polygon(ring, p.x, p.y))
        {
            return false;
        }
        true
    }
}

fn in_polygon(ring: &[[f64; 2]], x: f64, y: f64) -> bool {
    let mut inside = false;
    let mut j = ring.len() - 1;
    for i in 0..ring.len() {
        let ([xi, yi], [xj, yj]) = (ring[i], ring[j]);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

// ---------------------------------------------------------------- sampling

/// Deterministic reservoir sample (xorshift), so repeated queries return the same points.
pub struct Reservoir {
    pub cap: usize,
    pub seen: u64,
    pub items: Vec<P>,
    rng: u64,
}

impl Reservoir {
    pub fn new(cap: usize) -> Self {
        Reservoir {
            cap,
            seen: 0,
            items: Vec::with_capacity(cap.min(1 << 20)),
            rng: 0x9E37_79B9_7F4A_7C15,
        }
    }
    fn next(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }
    pub fn add(&mut self, p: &P) {
        self.seen += 1;
        if self.items.len() < self.cap {
            self.items.push(*p);
        } else {
            let j = self.next() % self.seen;
            if (j as usize) < self.cap {
                self.items[j as usize] = *p;
            }
        }
    }
}

// ---------------------------------------------------------------- writers

pub fn fmt_val(name: &str, v: f64) -> String {
    match name {
        "x" | "y" | "z" | "gps_time" | "scan_angle" => {
            let s = format!("{:.6}", v);
            let s = s.trim_end_matches('0').trim_end_matches('.');
            if s == "-0" { "0".into() } else { s.to_string() }
        }
        "intensity" => {
            if v.fract() == 0.0 {
                format!("{}", v as i64)
            } else {
                format!("{v:.6}")
            }
        }
        _ => format!("{}", v as i64),
    }
}

pub struct CsvSink {
    w: std::io::BufWriter<std::fs::File>,
    cols: Vec<&'static str>,
    pub rows: u64,
}

impl CsvSink {
    pub fn create(path: &Path, cols: &[&'static str]) -> Result<Self, FmtError> {
        let mut w = std::io::BufWriter::new(std::fs::File::create(path)?);
        writeln!(w, "{}", cols.join(","))?;
        Ok(CsvSink {
            w,
            cols: cols.to_vec(),
            rows: 0,
        })
    }
    pub fn push(&mut self, p: &P) -> Result<(), FmtError> {
        let line: Vec<String> = self.cols.iter().map(|c| fmt_val(c, attr(p, c))).collect();
        writeln!(self.w, "{}", line.join(","))?;
        self.rows += 1;
        Ok(())
    }
    pub fn finish(mut self) -> Result<u64, FmtError> {
        self.w.flush()?;
        Ok(self.rows)
    }
}

pub fn row_json(p: &P, cols: &[&'static str]) -> Value {
    let mut m = Map::new();
    for c in cols {
        let v = attr(p, c);
        let j = match *c {
            "x" | "y" | "z" | "gps_time" | "scan_angle" | "intensity" => num(v),
            _ => json!(v as i64),
        };
        m.insert((*c).into(), j);
    }
    Value::Object(m)
}

/// Converts [`P`] streams into a new LAS/LAZ file (compression from the extension).
pub struct LasSink {
    w: las::Writer<std::io::BufWriter<std::fs::File>>,
    intensity_scale: f64,
    pub written: u64,
}

/// Power-of-ten scale that keeps `extent` well inside the i32 range.
pub fn pick_scale(extent: f64) -> f64 {
    let s = 10f64.powf((extent.max(1e-9) / 1e9).log10().ceil());
    s.clamp(1e-9, 0.01)
}

/// Multiplier taking the source's intensity into LAS u16 counts.
pub fn intensity_scale(schema: &Schema, st: &Stats) -> f64 {
    let imax = st.acc("intensity").map(|a| a.max).unwrap_or(0.0);
    if !schema.intensity {
        0.0
    } else if schema.intensity_normalized || (imax > 0.0 && imax <= 1.0) {
        65535.0
    } else if imax > 65535.0 {
        65535.0 / imax
    } else {
        1.0
    }
}

/// A LAS point for `fmt` from the uniform model.
pub fn to_las_point(
    p: &P,
    intensity_scale: f64,
    fmt: &las::point::Format,
) -> Result<las::Point, FmtError> {
    use model::flag;
    let (class, overlap) = match p.class {
        12 => (1, true),
        c if !fmt.is_extended && c > 31 => (1, false),
        c => (c, p.flags & flag::OVERLAP != 0),
    };
    let f = |bit: u8| p.flags & bit != 0;
    Ok(las::Point {
        x: p.x,
        y: p.y,
        z: p.z,
        intensity: (p.intensity as f64 * intensity_scale)
            .round()
            .clamp(0.0, 65535.0) as u16,
        return_number: p.ret,
        number_of_returns: p.nret,
        classification: las::point::Classification::new(class).map_err(perr)?,
        is_overlap: overlap,
        is_synthetic: f(flag::SYNTHETIC),
        is_key_point: f(flag::KEY_POINT),
        is_withheld: f(flag::WITHHELD),
        is_edge_of_flight_line: f(flag::EDGE),
        scan_direction: if f(flag::LEFT_TO_RIGHT) {
            las::point::ScanDirection::LeftToRight
        } else {
            las::point::ScanDirection::RightToLeft
        },
        user_data: p.user,
        scan_angle: p.angle,
        point_source_id: p.src,
        // The writer rejects attributes the point format lacks.
        gps_time: fmt.has_gps_time.then_some(p.gps),
        color: fmt
            .has_color
            .then(|| las::Color::new(p.rgb[0], p.rgb[1], p.rgb[2])),
        ..las::Point::default()
    })
}

impl LasSink {
    /// `st` must describe the points that will be written (bounds, intensity range, max class/return).
    pub fn create(path: &Path, kind: Kind, schema: &Schema, st: &Stats) -> Result<Self, FmtError> {
        let (lo, hi) = st.bounds().unwrap_or(([0.0; 3], [1.0; 3]));
        let max_class = st.class.iter().rposition(|c| *c > 0).unwrap_or(0);
        let max_ret = st
            .returns
            .keys()
            .map(|(r, n)| (*r).max(*n))
            .max()
            .unwrap_or(0);
        let extended = max_class > 31 || max_ret > 7;
        let mut b = las::Builder::from(if extended { (1, 4) } else { (1, 2) });
        let fmt = match (extended, schema.rgb, schema.gps_time) {
            (true, true, _) => 7,
            (true, false, _) => 6,
            (false, true, true) => 3,
            (false, true, false) => 2,
            (false, false, true) => 1,
            (false, false, false) => 0,
        };
        b.point_format = las::point::Format::new(fmt).map_err(perr)?;
        let t = |k: usize| las::Transform {
            scale: pick_scale(hi[k] - lo[k]),
            offset: lo[k].floor(),
        };
        b.transforms = las::Vector {
            x: t(0),
            y: t(1),
            z: t(2),
        };
        b.generating_software = "theuth formats-pointcloud".into();
        b.system_identifier = format!("converted from {}", kind.id());
        let header = b.into_header().map_err(perr)?;
        let w = las::Writer::from_path(path, header).map_err(perr)?;
        Ok(LasSink {
            w,
            intensity_scale: intensity_scale(schema, st),
            written: 0,
        })
    }

    pub fn push(&mut self, p: &P) -> Result<(), FmtError> {
        let fmt = *self.w.header().point_format();
        self.w
            .write_point(to_las_point(p, self.intensity_scale, &fmt)?)
            .map_err(perr)?;
        self.written += 1;
        Ok(())
    }

    pub fn finish(mut self) -> Result<u64, FmtError> {
        self.w.close().map_err(perr)?;
        Ok(self.written)
    }
}

/// Write the filtered (and optionally strided) points of `cloud` to `out` as LAS/LAZ.
/// LAS sources are copied record-for-record with their own header (VLRs, CRS, point format, extra bytes);
/// a COPC source's octree VLRs are dropped since the copy is a plain LAS/LAZ.
pub fn write_las(
    cloud: &Cloud,
    ctx: &Ctx,
    filter: &Filter,
    out: &Path,
    stride: u64,
) -> Result<u64, FmtError> {
    let stride = stride.max(1);
    let mut k = 0u64;
    if matches!(cloud.kind, Kind::Las | Kind::Copc) {
        let mut b = las::Builder::from(
            las::Reader::from_path(&cloud.path)
                .map_err(perr)?
                .header()
                .clone(),
        );
        b.vlrs.retain(|v| v.user_id != "copc");
        b.evlrs.retain(|v| v.user_id != "copc");
        let header = b.into_header().map_err(perr)?;
        let mut w = las::Writer::from_path(out, header).map_err(perr)?;
        let mut n = 0u64;
        model::scan_las(&cloud.path, ctx, &mut |pts, raw| {
            for (p, r) in pts.iter().zip(raw) {
                if filter.matches(p) {
                    if k.is_multiple_of(stride) {
                        w.write_point(r.clone()).map_err(perr)?;
                        n += 1;
                    }
                    k += 1;
                }
            }
            Ok(true)
        })?;
        w.close().map_err(perr)?;
        return Ok(n);
    }
    let (st, _) = stats_pass(cloud, ctx, filter, u64::MAX)?;
    let mut sink = LasSink::create(out, cloud.kind, &cloud.schema, &st)?;
    scan_filtered(cloud, ctx, filter, &mut |pts| {
        for p in pts {
            if filter.matches(p) {
                if k.is_multiple_of(stride) {
                    sink.push(p)?;
                }
                k += 1;
            }
        }
        Ok(true)
    })?;
    sink.finish()
}

/// Stream `cloud`; COPC sources read only the octree nodes intersecting the filter's region.
/// Returns COPC node usage (`nodes_read`, `nodes_total`) when the source is COPC.
pub fn scan_filtered(
    cloud: &Cloud,
    ctx: &Ctx,
    filter: &Filter,
    f: &mut dyn FnMut(&[P]) -> Result<bool, FmtError>,
) -> Result<Option<Value>, FmtError> {
    if cloud.kind == Kind::Copc {
        let (read, total) = crate::copc::scan(&cloud.path, ctx, None, filter.region(), f)?;
        return Ok(Some(json!({"nodes_read": read, "nodes_total": total})));
    }
    model::scan(cloud, ctx, f)?;
    Ok(None)
}

fn out_file(ctx: &Ctx, args: &Value, stem: &str, ext: &str) -> PathBuf {
    match arg_str(args, "out").filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => ctx.out_path(stem, ext),
    }
}

pub fn stem_of(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("cloud")
        .to_string()
}

// ---------------------------------------------------------------- inspect

pub fn inspect(kind: Kind, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let cloud = model::open(kind, path)?;
    let mut s = Map::new();
    s.insert("format".into(), json!(kind.id()));
    s.insert(
        "file".into(),
        json!(path.file_name().and_then(|n| n.to_str())),
    );
    s.insert("file_bytes".into(), json!(std::fs::metadata(path)?.len()));
    s.insert("point_count".into(), json!(cloud.count));
    s.insert("attributes".into(), json!(cloud.schema.attrs()));
    s.insert("crs".into(), cloud.crs.clone());
    if let Some((lo, hi)) = cloud.header_bounds {
        s.insert("header_bounds".into(), bounds_json(lo, hi));
    }
    s.insert("header".into(), cloud.info.clone());
    let mut res = OpResult::default();
    if args.get("stats").and_then(Value::as_bool).unwrap_or(true) {
        let cap = arg_u64(args, "max_scan_points").unwrap_or(DEFAULT_SCAN_POINTS);
        let (st, complete) = stats_pass(&cloud, ctx, &Filter::none(), cap)?;
        let mut sj = st.json(ctx.max_rows);
        sj["complete"] = json!(complete);
        if !complete {
            res.truncated = true;
        }
        s.insert("stats".into(), sj);
    }
    if kind == Kind::E57
        && args
            .get("extract_images")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        let files = model::e57_extract_images(path, ctx)?;
        s.insert("extracted_images".into(), json!(files.len()));
        res.outputs.extend(
            files
                .into_iter()
                .map(|p| Output::file(p).with_role("e57-image")),
        );
    }
    res.summary = Value::Object(s);
    Ok(res)
}

// ---------------------------------------------------------------- query

fn select_columns(schema: &Schema, args: &Value) -> Result<Vec<&'static str>, FmtError> {
    let all = schema.columns();
    let Some(cols) = args.get("columns").and_then(Value::as_array) else {
        return Ok(all);
    };
    cols.iter()
        .map(|c| {
            let c = c.as_str().unwrap_or("");
            all.iter().copied().find(|a| *a == c).ok_or_else(|| {
                FmtError::Args(format!(
                    "unknown or absent column `{c}`; available: {}",
                    all.join(", ")
                ))
            })
        })
        .collect()
}

pub fn query(kind: Kind, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let cloud = model::open(kind, path)?;
    let filter = Filter::parse(args)?;
    let mode = arg_str(args, "mode").unwrap_or("stats");
    let cols = select_columns(&cloud.schema, args)?;
    let stem = stem_of(path);
    let mut res = OpResult::default();
    let mut st = Stats::new(&cloud.schema);
    let (mut first, mut csv, mut reservoir) = (Vec::new(), None, None);
    let limit = match mode {
        "stats" => 0,
        "points" => arg_u64(args, "limit").unwrap_or(1000),
        "sample" => {
            reservoir = Some(Reservoir::new(arg_u64(args, "n").unwrap_or(1000) as usize));
            0
        }
        m => {
            return Err(FmtError::Args(format!(
                "mode `{m}`: expected stats | points | sample"
            )));
        }
    };
    let show = ctx.max_rows as u64;
    let csv_path = ctx.out_path(&format!("{stem}-{mode}"), "csv");
    let copc_nodes = scan_filtered(&cloud, ctx, &filter, &mut |pts| {
        for p in pts {
            if !filter.matches(p) {
                continue;
            }
            st.add(p);
            if st.n <= limit {
                if first.len() < show as usize {
                    first.push(*p);
                }
                // Rows beyond what the summary shows go to a CSV holding all `limit` rows.
                if st.n == show + 1 {
                    let mut c = CsvSink::create(&csv_path, &cols)?;
                    for q in &first {
                        c.push(q)?;
                    }
                    csv = Some(c);
                }
                if let Some(c) = csv.as_mut() {
                    c.push(p)?;
                }
            }
            if let Some(r) = reservoir.as_mut() {
                r.add(p);
            }
        }
        Ok(true)
    })?;
    let mut s = Map::new();
    s.insert("mode".into(), json!(mode));
    s.insert("filter_active".into(), json!(filter.is_active()));
    s.insert("total_points".into(), json!(cloud.count));
    s.insert("matched".into(), json!(st.n));
    if let Some(n) = copc_nodes {
        s.insert("copc_nodes".into(), n);
    }
    s.insert("stats".into(), st.json(ctx.max_rows));
    s.insert("columns".into(), json!(cols));
    if mode == "points" {
        s.insert(
            "rows".into(),
            json!(first.iter().map(|p| row_json(p, &cols)).collect::<Vec<_>>()),
        );
        if st.n > first.len() as u64 {
            res.truncated = true;
        }
        if let Some(c) = csv.take() {
            let n = c.finish()?;
            s.insert("csv_rows".into(), json!(n));
            res.outputs
                .push(Output::file(&csv_path).with_role("points"));
        }
    }
    if let Some(r) = reservoir {
        let p = ctx.out_path(&format!("{stem}-sample"), "csv");
        let mut c = CsvSink::create(&p, &cols)?;
        for q in &r.items {
            c.push(q)?;
        }
        s.insert("sampled".into(), json!(c.finish()?));
        let rows: Vec<Value> = r
            .items
            .iter()
            .take(ctx.max_rows)
            .map(|p| row_json(p, &cols))
            .collect();
        if rows.len() < r.items.len() {
            res.truncated = true;
        }
        s.insert("rows".into(), json!(rows));
        res.outputs.push(Output::file(p).with_role("sample"));
    }
    if let Some(w) = arg_str(args, "write") {
        let p = out_file(ctx, args, &format!("{stem}-query"), w);
        let n = match w {
            "las" | "laz" => write_las(&cloud, ctx, &filter, &p, 1)?,
            "csv" => {
                let mut c = CsvSink::create(&p, &cols)?;
                scan_filtered(&cloud, ctx, &filter, &mut |pts| {
                    for q in pts.iter().filter(|q| filter.matches(q)) {
                        c.push(q)?;
                    }
                    Ok(true)
                })?;
                c.finish()?
            }
            o => {
                return Err(FmtError::Args(format!(
                    "write `{o}`: expected las | laz | csv"
                )));
            }
        };
        s.insert("written".into(), json!({"path": p, "points": n}));
        res.outputs.push(Output::file(p).with_role("query"));
    }
    res.summary = Value::Object(s);
    Ok(res)
}

// ---------------------------------------------------------------- convert

pub fn convert(
    kind: Kind,
    ctx: &Ctx,
    path: &Path,
    to: &str,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let cloud = model::open(kind, path)?;
    let filter = Filter::parse(args)?;
    let to = to.trim_start_matches('.').to_ascii_lowercase();
    let stem = stem_of(path);
    let stem = stem.strip_suffix(".copc").unwrap_or(&stem);
    let ext = if to == "copc" {
        "copc.laz"
    } else {
        to.as_str()
    };
    let out = out_file(ctx, args, stem, ext);
    if out
        .canonicalize()
        .ok()
        .is_some_and(|o| Some(o) == path.canonicalize().ok())
    {
        return Err(FmtError::Args("output path equals the input".into()));
    }
    let mut s = Map::new();
    let max = arg_u64(args, "max_points");
    let stride_for = |cap: u64| cloud.count.div_ceil(cap.max(1)).max(1);
    let n = match to.as_str() {
        "copc" => {
            let leaf = arg_u64(args, "copc_leaf_points")
                .unwrap_or(crate::copc::LEAF_POINTS)
                .max(10);
            let mem = arg_u64(args, "copc_memory_points").unwrap_or(crate::copc::MEM_POINTS);
            let mut summary = crate::copc::write(&cloud, ctx, &filter, &out, leaf, mem)?;
            let n = summary["points"].as_u64().unwrap_or(0);
            if let Value::Object(m) = summary.take() {
                s.insert("copc".into(), Value::Object(m));
            }
            n
        }
        "las" | "laz" => {
            let stride = max.map(stride_for).unwrap_or(1);
            s.insert("stride".into(), json!(stride));
            write_las(&cloud, ctx, &filter, &out, stride)?
        }
        "csv" => {
            let cap = max.unwrap_or(DEFAULT_CSV_POINTS);
            let stride = stride_for(cap);
            s.insert("stride".into(), json!(stride));
            let cols = select_columns(&cloud.schema, args)?;
            let mut c = CsvSink::create(&out, &cols)?;
            let mut k = 0u64;
            scan_filtered(&cloud, ctx, &filter, &mut |pts| {
                for p in pts.iter().filter(|p| filter.matches(p)) {
                    if k.is_multiple_of(stride) && c.rows < cap {
                        c.push(p)?;
                    }
                    k += 1;
                }
                Ok(c.rows < cap)
            })?;
            s.insert("sampled".into(), json!(stride > 1));
            c.finish()?
        }
        o => {
            return Err(FmtError::Unsupported(format!(
                "convert {} -> {o}: targets are las, laz, copc, csv",
                kind.id()
            )));
        }
    };
    s.insert("from".into(), json!(kind.id()));
    s.insert("to".into(), json!(to));
    s.insert("source_points".into(), json!(cloud.count));
    s.insert("written_points".into(), json!(n));
    s.insert("path".into(), json!(out));
    if kind == Kind::E57 && !cloud.crs.is_null() {
        s.insert(
            "note".into(),
            json!("E57 coordinate metadata is not carried into LAS output"),
        );
    }
    Ok(OpResult {
        summary: Value::Object(s),
        outputs: vec![Output::file(out).with_role("converted")],
        truncated: false,
    })
}

// ---------------------------------------------------------------- render

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ColorBy {
    Rgb,
    Intensity,
    Height,
    Classification,
}

impl ColorBy {
    fn name(self) -> &'static str {
        match self {
            ColorBy::Rgb => "rgb",
            ColorBy::Intensity => "intensity",
            ColorBy::Height => "height",
            ColorBy::Classification => "classification",
        }
    }
}

pub fn pick_color(schema: &Schema, sample: &[P], asked: &str) -> Result<ColorBy, FmtError> {
    let has_rgb = schema.rgb && sample.iter().any(|p| p.rgb != [0, 0, 0]);
    let classes = {
        let mut seen = [false; 256];
        sample.iter().for_each(|p| seen[p.class as usize] = true);
        seen.iter().filter(|s| **s).count()
    };
    Ok(match asked {
        "auto" => {
            if has_rgb {
                ColorBy::Rgb
            } else if schema.classification && classes > 1 {
                ColorBy::Classification
            } else {
                ColorBy::Height
            }
        }
        "rgb" if schema.rgb => ColorBy::Rgb,
        "intensity" if schema.intensity => ColorBy::Intensity,
        "classification" if schema.classification => ColorBy::Classification,
        "height" => ColorBy::Height,
        o => {
            return Err(FmtError::Args(format!(
                "color_by `{o}` is not available; this cloud has {:?}",
                schema.attrs()
            )));
        }
    })
}

fn percentile(mut v: Vec<f64>, lo: f64, hi: f64) -> (f64, f64) {
    v.retain(|x| x.is_finite());
    if v.is_empty() {
        return (0.0, 1.0);
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    let (a, b) = (at(lo), at(hi));
    if b > a {
        (a, b)
    } else {
        (v[0], v[v.len() - 1].max(v[0] + 1e-9))
    }
}

/// Robust range of an attribute over a sample (2nd–98th percentile).
pub fn sample_range(sample: &[P], name: &str) -> (f64, f64) {
    let step = (sample.len() / 200_000).max(1);
    percentile(
        sample.iter().step_by(step).map(|p| attr(p, name)).collect(),
        0.02,
        0.98,
    )
}

pub fn colors(sample: &[P], by: ColorBy, range: (f64, f64)) -> Vec<[u8; 3]> {
    match by {
        ColorBy::Rgb => {
            let max = sample
                .iter()
                .map(|p| p.rgb[0].max(p.rgb[1]).max(p.rgb[2]))
                .max()
                .unwrap_or(0);
            // Some writers store 8-bit colour in the 16-bit fields.
            let shift = if max > 255 { 8 } else { 0 };
            sample
                .iter()
                .map(|p| p.rgb.map(|c| (c >> shift) as u8))
                .collect()
        }
        ColorBy::Classification => sample.iter().map(|p| class_color(p.class)).collect(),
        ColorBy::Intensity => {
            let (a, b) = range;
            sample
                .iter()
                .map(|p| {
                    let t = ((p.intensity as f64 - a) / (b - a)).clamp(0.0, 1.0);
                    let g = (30.0 + t * 225.0) as u8;
                    [g, g, g]
                })
                .collect()
        }
        ColorBy::Height => {
            let (a, b) = range;
            sample.iter().map(|p| ramp((p.z - a) / (b - a))).collect()
        }
    }
}

/// Stream `cloud`, keep every `stride`-th matching point. COPC sources instead read only the octree levels
/// (and, with a spatial filter, only the nodes) needed for `max_points`; the third value describes that choice.
pub fn decimate(
    cloud: &Cloud,
    ctx: &Ctx,
    filter: &Filter,
    max_points: u64,
) -> Result<(Vec<P>, u64, Option<Value>), FmtError> {
    let max_points = max_points.max(1);
    let region = filter.region();
    let (level, candidates, lod) = if cloud.kind == Kind::Copc {
        let plan = crate::copc::plan_lod(&cloud.path, region, max_points)?;
        (Some(plan.max_level), plan.points, Some(plan.json()))
    } else {
        (None, cloud.count, None)
    };
    let stride = candidates.div_ceil(max_points).max(1);
    let mut out = Vec::with_capacity((candidates / stride).min(max_points) as usize + 1);
    let mut k = 0u64;
    let mut keep = |pts: &[P]| {
        for p in pts.iter().filter(|p| filter.matches(p)) {
            if k.is_multiple_of(stride) {
                out.push(*p);
            }
            k += 1;
        }
        Ok(true)
    };
    if cloud.kind == Kind::Copc {
        crate::copc::scan(&cloud.path, ctx, level, region, &mut keep)?;
    } else {
        model::scan(cloud, ctx, &mut keep)?;
    }
    Ok((out, stride, lod))
}

pub struct View<'a> {
    pub by: ColorBy,
    pub range: (f64, f64),
    /// Fixed world box to frame (comparable before/after images); `None` frames the sample itself.
    pub extent: Option<([f64; 3], [f64; 3])>,
    pub origin: [f64; 3],
    pub views: &'a [String],
    pub width: u32,
}

pub fn draw(
    ctx: &Ctx,
    sample: &[P],
    v: &View,
    stem: &str,
    role: Option<&str>,
) -> Result<Vec<Output>, FmtError> {
    let rel = |x: f64, y: f64, z: f64| {
        [
            (x - v.origin[0]) as f32,
            (y - v.origin[1]) as f32,
            (z - v.origin[2]) as f32,
        ]
    };
    let pts: Vec<[f32; 3]> = sample.iter().map(|p| rel(p.x, p.y, p.z)).collect();
    let cols = colors(sample, v.by, v.range);
    let frame = v
        .extent
        .map(|(lo, hi)| (rel(lo[0], lo[1], lo[2]), rel(hi[0], hi[1], hi[2])));
    let mut outs = Vec::new();
    for view in v.views {
        ctx.check_deadline()?;
        let p = ctx.out_path(&format!("{stem}-{view}"), "png");
        formats::mesh::render_points_png_framed(&pts, Some(&cols), &p, view, v.width, frame)?;
        let role = match role {
            Some(r) => r.to_string(),
            None => view.clone(),
        };
        outs.push(Output::file(p).with_role(role));
    }
    Ok(outs)
}

/// Which source axis points up. Renders are drawn Z-up, so Y-up clouds are rotated (+90° about X).
fn resolve_up(
    cloud: &Cloud,
    args: &Value,
    lo: [f64; 3],
    hi: [f64; 3],
) -> Result<(bool, &'static str), FmtError> {
    match arg_str(args, "up_axis").unwrap_or("auto") {
        "z" => return Ok((false, "z (requested)")),
        "y" => return Ok((true, "y (requested)")),
        "auto" => {}
        o => {
            return Err(FmtError::Args(format!(
                "up_axis `{o}`: expected z | y | auto"
            )));
        }
    }
    match cloud.kind {
        Kind::Las | Kind::Copc => return Ok((false, "z (LAS is Z-up)")),
        Kind::E57 => {
            let posed = cloud.info["scans"]
                .as_array()
                .is_some_and(|s| s.iter().any(|s| !s["pose"].is_null()));
            if posed {
                return Ok((
                    false,
                    "z (E57 scan pose places points in the Z-up world frame)",
                ));
            }
        }
        Kind::Ply | Kind::Pcd | Kind::Xyz | Kind::Pts => {}
    }
    let e = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
    let horiz = e[0].max(e[1]);
    let georef = lo.iter().chain(hi.iter()).any(|v| v.abs() > 1e4);
    // Object-like (vertical comparable to the footprint), local coordinates, and Y clearly taller than Z.
    if !georef && e[2] > 0.5 * horiz && e[1] > 1.15 * e[2] {
        Ok((
            true,
            "y (auto: unposed object scan whose Y extent dominates Z)",
        ))
    } else {
        Ok((false, "z (auto)"))
    }
}

/// Rotate a Y-up point into the Z-up render frame.
fn y_to_z_up(p: &mut P) {
    let (y, z) = (p.y, p.z);
    p.y = -z;
    p.z = y;
}

fn y_to_z_up_box(lo: [f64; 3], hi: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    ([lo[0], -hi[2], lo[1]], [hi[0], -lo[2], hi[1]])
}

fn parse_views(args: &Value, default: &[&str]) -> Result<Vec<String>, FmtError> {
    let views: Vec<String> = match args.get("views").or_else(|| args.get("view")) {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => default.iter().map(|s| s.to_string()).collect(),
    };
    for v in &views {
        if !["top", "iso", "front", "right"].contains(&v.as_str()) {
            return Err(FmtError::Args(format!(
                "view `{v}`: expected top | iso | front | right"
            )));
        }
    }
    if views.is_empty() {
        return Err(FmtError::Args("views is empty".into()));
    }
    Ok(views)
}

fn legend(sample: &[P], by: ColorBy, range: (f64, f64)) -> Value {
    match by {
        ColorBy::Classification => {
            let mut counts = [0u64; 256];
            sample.iter().for_each(|p| counts[p.class as usize] += 1);
            json!(counts
                .iter()
                .enumerate()
                .filter(|(_, n)| **n > 0)
                .map(|(c, _)| {
                    let [r, g, b] = class_color(c as u8);
                    json!({"code": c, "name": class_name(c as u8), "color": format!("#{r:02x}{g:02x}{b:02x}")})
                })
                .collect::<Vec<_>>())
        }
        ColorBy::Height => {
            json!({"ramp": "blue (low) -> red (high)", "z_range": [num(range.0), num(range.1)]})
        }
        ColorBy::Intensity => {
            json!({"ramp": "dark (low) -> white (high)", "intensity_range": [num(range.0), num(range.1)]})
        }
        ColorBy::Rgb => json!("stored rgb"),
    }
}

fn range_for(sample: &[P], by: ColorBy) -> (f64, f64) {
    match by {
        ColorBy::Height => sample_range(sample, "z"),
        ColorBy::Intensity => sample_range(sample, "intensity"),
        _ => (0.0, 1.0),
    }
}

fn center(lo: [f64; 3], hi: [f64; 3]) -> [f64; 3] {
    [
        (lo[0] + hi[0]) / 2.0,
        (lo[1] + hi[1]) / 2.0,
        (lo[2] + hi[2]) / 2.0,
    ]
}

fn sample_bounds(sample: &[P]) -> ([f64; 3], [f64; 3]) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in sample {
        for (k, v) in [p.x, p.y, p.z].into_iter().enumerate() {
            lo[k] = lo[k].min(v);
            hi[k] = hi[k].max(v);
        }
    }
    (lo, hi)
}

pub fn render(kind: Kind, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let cloud = model::open(kind, path)?;
    let filter = Filter::parse(args)?;
    let views = parse_views(args, &["top", "iso"])?;
    let width = arg_u64(args, "width")
        .unwrap_or(DEFAULT_WIDTH as u64)
        .clamp(200, 8000) as u32;
    let max_points = arg_u64(args, "max_points")
        .unwrap_or(DEFAULT_RENDER_POINTS)
        .clamp(1, 20_000_000);
    let (mut sample, stride, lod) = decimate(&cloud, ctx, &filter, max_points)?;
    if sample.is_empty() {
        return Err(FmtError::Args(
            "no points to render (empty cloud or filter matched nothing)".into(),
        ));
    }
    let (lo, hi) = sample_bounds(&sample);
    let (y_up, up_reason) = resolve_up(&cloud, args, lo, hi)?;
    if y_up {
        sample.iter_mut().for_each(y_to_z_up);
    }
    let by = pick_color(
        &cloud.schema,
        &sample,
        arg_str(args, "color_by").unwrap_or("auto"),
    )?;
    let range = range_for(&sample, by);
    let (rlo, rhi) = sample_bounds(&sample);
    let v = View {
        by,
        range,
        extent: None,
        origin: center(rlo, rhi),
        views: &views,
        width,
    };
    let outputs = draw(ctx, &sample, &v, &stem_of(path), None)?;
    let summary = json!({
        "total_points": cloud.count,
        "rendered_points": sample.len(),
        "stride": stride,
        "color_by": by.name(),
        "legend": legend(&sample, by, range),
        "extent": bounds_json(lo, hi),
        "up_axis": up_reason,
        "copc_lod": lod,
        "views": views,
        "width": width,
    });
    Ok(OpResult {
        summary,
        outputs,
        truncated: stride > 1,
    })
}

// ---------------------------------------------------------------- diff

fn json_diff(a: &Value, b: &Value, prefix: &str, out: &mut Vec<Value>, cap: usize) {
    if out.len() >= cap {
        return;
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let keys: std::collections::BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            for k in keys {
                let p = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                json_diff(
                    x.get(k).unwrap_or(&Value::Null),
                    y.get(k).unwrap_or(&Value::Null),
                    &p,
                    out,
                    cap,
                );
            }
        }
        _ if a != b => out.push(json!({"field": prefix, "before": a, "after": b})),
        _ => {}
    }
}

fn stat_delta(a: &Stats, b: &Stats) -> Value {
    let mut m = Map::new();
    for name in a.names.iter().filter(|n| b.names.contains(n)) {
        let (x, y) = (
            a.acc(name).copied().unwrap_or_default(),
            b.acc(name).copied().unwrap_or_default(),
        );
        let (jx, jy) = (x.json(), y.json());
        if jx == jy {
            continue;
        }
        let mut e = json!({"before": jx, "after": jy});
        if x.n > 0 && y.n > 0 {
            let d = |u: f64, v: f64| num(v - u);
            e["delta"] = json!({"min": d(x.min, y.min), "max": d(x.max, y.max), "mean": d(x.mean(), y.mean())});
        }
        m.insert((*name).into(), e);
    }
    Value::Object(m)
}

const GRID: usize = 64;

/// Square-celled XY density grid: `nx` × `ny` cells of side `cell`.
struct Grid {
    lo: [f64; 2],
    cell: f64,
    nx: usize,
    ny: usize,
    a: Vec<u64>,
    b: Vec<u64>,
}

impl Grid {
    /// `n` cells along the longer XY side.
    fn new(lo: [f64; 3], hi: [f64; 3], n: usize) -> Self {
        let (w, h) = (hi[0] - lo[0], hi[1] - lo[1]);
        let cell = (w.max(h) / n as f64).max(1e-9);
        let nx = ((w / cell).ceil() as usize).clamp(1, n);
        let ny = ((h / cell).ceil() as usize).clamp(1, n);
        Grid {
            lo: [lo[0], lo[1]],
            cell,
            nx,
            ny,
            a: vec![0; nx * ny],
            b: vec![0; nx * ny],
        }
    }

    fn idx(&self, p: &P) -> Option<usize> {
        let i = ((p.x - self.lo[0]) / self.cell).floor();
        let j = ((p.y - self.lo[1]) / self.cell).floor();
        if !(i.is_finite() && j.is_finite()) || i < 0.0 || j < 0.0 {
            return None;
        }
        let (i, j) = ((i as usize).min(self.nx - 1), (j as usize).min(self.ny - 1));
        Some(j * self.nx + i)
    }
}

fn heatmap_svg(g: &Grid, title: &str) -> String {
    let px = (960.0 / g.nx.max(g.ny) as f64).floor().max(2.0);
    let (gw, gh) = (g.nx as f64 * px, g.ny as f64 * px);
    let (w, h) = (gw.max(560.0) + 40.0, gh + 110.0);
    let maxd =
        g.a.iter()
            .zip(&g.b)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(1)
            .max(1) as f64;
    let mut s = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}' viewBox='0 0 {w} {h}'>\
         <rect width='100%' height='100%' fill='#ffffff'/>\
         <text x='20' y='30' font-family='sans-serif' font-size='18' fill='#222'>{title}</text>"
    );
    for j in 0..g.ny {
        for i in 0..g.nx {
            let k = j * g.nx + i;
            let (a, b) = (g.a[k], g.b[k]);
            if a == 0 && b == 0 {
                continue;
            }
            let d = b as f64 - a as f64;
            let t = (d.abs() / maxd).sqrt();
            let fill = if d.abs() < 0.5 {
                "#d8d8d8".to_string()
            } else {
                let base = if d > 0.0 {
                    [30.0, 160.0, 60.0]
                } else {
                    [210.0, 40.0, 40.0]
                };
                let c = base.map(|v: f64| (235.0 + (v - 235.0) * (0.25 + 0.75 * t)).round() as u8);
                format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
            };
            // Row 0 is the lowest y: draw it at the bottom (north up).
            let (x, y) = (20.0 + i as f64 * px, 50.0 + (g.ny - 1 - j) as f64 * px);
            s.push_str(&format!(
                "<rect x='{x}' y='{y}' width='{px}' height='{px}' fill='{fill}'/>"
            ));
        }
    }
    let size = gh;
    let ly = 50.0 + size + 30.0;
    s.push_str(&format!(
        "<rect x='20' y='{}' width='14' height='14' fill='#1ea03c'/><text x='40' y='{ly}' font-family='sans-serif' font-size='14' fill='#222'>more points after</text>\
         <rect x='200' y='{}' width='14' height='14' fill='#d22828'/><text x='220' y='{ly}' font-family='sans-serif' font-size='14' fill='#222'>fewer points after</text>\
         <rect x='380' y='{}' width='14' height='14' fill='#d8d8d8'/><text x='400' y='{ly}' font-family='sans-serif' font-size='14' fill='#222'>unchanged</text></svg>",
        ly - 12.0,
        ly - 12.0,
        ly - 12.0
    ));
    s
}

pub fn diff(
    kind: Kind,
    kind_b: Kind,
    ctx: &Ctx,
    a: &Path,
    b: &Path,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let ca = model::open(kind, a)?;
    let cb = model::open(kind_b, b)?;
    let filter = Filter::parse(args)?;
    let cap = arg_u64(args, "max_scan_points").unwrap_or(DEFAULT_SCAN_POINTS);
    let (sa, complete_a) = stats_pass(&ca, ctx, &filter, cap)?;
    let (sb, complete_b) = stats_pass(&cb, ctx, &filter, cap)?;
    let mut s = Map::new();
    s.insert(
        "count".into(),
        json!({"before": sa.n, "after": sb.n, "delta": sb.n as i64 - sa.n as i64,
               "declared_before": ca.count, "declared_after": cb.count}),
    );
    s.insert("complete".into(), json!(complete_a && complete_b));
    let (ba, bb) = (sa.bounds(), sb.bounds());
    if let (Some((la, ha)), Some((lb, hb))) = (ba, bb) {
        s.insert(
            "bounds".into(),
            json!({"before": bounds_json(la, ha), "after": bounds_json(lb, hb),
                   "delta_min": [num(lb[0]-la[0]), num(lb[1]-la[1]), num(lb[2]-la[2])],
                   "delta_max": [num(hb[0]-ha[0]), num(hb[1]-ha[1]), num(hb[2]-ha[2])]}),
        );
    }
    let (aa, ab) = (ca.schema.attrs(), cb.schema.attrs());
    s.insert(
        "attributes".into(),
        json!({"added": ab.iter().filter(|x| !aa.contains(x)).collect::<Vec<_>>(),
               "removed": aa.iter().filter(|x| !ab.contains(x)).collect::<Vec<_>>()}),
    );
    s.insert("attribute_stats".into(), stat_delta(&sa, &sb));
    if ca.schema.classification || cb.schema.classification {
        let rows: Vec<Value> = (0..256)
            .filter(|c| sa.class[*c] != sb.class[*c])
            .map(|c| {
                json!({"code": c, "name": class_name(c as u8), "before": sa.class[c], "after": sb.class[c],
                       "delta": sb.class[c] as i64 - sa.class[c] as i64})
            })
            .collect();
        s.insert("classification_changes".into(), json!(rows));
    }
    let mut hdr = Vec::new();
    json_diff(&ca.info, &cb.info, "", &mut hdr, ctx.max_rows);
    s.insert("header_changes".into(), json!(hdr));
    if ca.crs != cb.crs {
        s.insert(
            "crs_change".into(),
            json!({"before": ca.crs, "after": cb.crs}),
        );
    }

    let mut res = OpResult::default();
    let union = match (ba, bb) {
        (Some((la, ha)), Some((lb, hb))) => Some((
            [la[0].min(lb[0]), la[1].min(lb[1]), la[2].min(lb[2])],
            [ha[0].max(hb[0]), ha[1].max(hb[1]), ha[2].max(hb[2])],
        )),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    };
    if let Some((lo, hi)) = union {
        let n = arg_u64(args, "grid").unwrap_or(GRID as u64).clamp(4, 256) as usize;
        let mut g = Grid::new(lo, hi, n);
        let (nx, ny, cell) = (g.nx, g.ny, g.cell);
        let max_points = arg_u64(args, "max_points")
            .unwrap_or(DEFAULT_RENDER_POINTS / 2)
            .clamp(1, 10_000_000);
        let mut samples = Vec::new();
        for (cloud, which) in [(&ca, 0), (&cb, 1)] {
            let stride = cloud.count.div_ceil(max_points).max(1);
            let mut k = 0u64;
            let mut sample = Vec::new();
            scan_filtered(cloud, ctx, &filter, &mut |pts| {
                for p in pts.iter().filter(|p| filter.matches(p)) {
                    if let Some(i) = g.idx(p) {
                        if which == 0 { g.a[i] += 1 } else { g.b[i] += 1 }
                    }
                    if k.is_multiple_of(stride) {
                        sample.push(*p);
                    }
                    k += 1;
                }
                Ok(true)
            })?;
            samples.push(sample);
        }
        let mut cells: Vec<(usize, i64)> = (0..nx * ny)
            .map(|i| (i, g.b[i] as i64 - g.a[i] as i64))
            .filter(|(_, d)| *d != 0)
            .collect();
        let changed = cells.len();
        cells.sort_by_key(|(_, d)| std::cmp::Reverse(d.abs()));
        let regions: Vec<Value> = cells
            .iter()
            .take(10)
            .map(|(i, d)| {
                let (ci, cj) = (i % nx, i / nx);
                let x0 = lo[0] + ci as f64 * cell;
                let y0 = lo[1] + cj as f64 * cell;
                json!({"bbox": [num(x0), num(y0), num(x0 + cell), num(y0 + cell)],
                       "before": g.a[*i], "after": g.b[*i], "delta": d,
                       "kind": if g.a[*i] == 0 { "added" } else if g.b[*i] == 0 { "removed" } else if *d > 0 { "denser" } else { "sparser" }})
            })
            .collect();
        s.insert(
            "spatial".into(),
            json!({"grid": [nx, ny], "cell_size": num(cell), "changed_cells": changed,
                   "occupied_cells": (0..nx*ny).filter(|i| g.a[*i] + g.b[*i] > 0).count(),
                   "largest_changes": regions}),
        );

        let views = parse_views(args, &["top"])?;
        let width = arg_u64(args, "width")
            .unwrap_or(DEFAULT_WIDTH as u64)
            .clamp(200, 8000) as u32;
        let (y_up, up_reason) = resolve_up(&ca, args, lo, hi)?;
        let (flo, fhi) = if y_up {
            samples
                .iter_mut()
                .for_each(|s| s.iter_mut().for_each(y_to_z_up));
            y_to_z_up_box(lo, hi)
        } else {
            (lo, hi)
        };
        let both: Vec<P> = samples.concat();
        if !both.is_empty() {
            let schema = if ca.schema.rgb && cb.schema.rgb {
                ca.schema.clone()
            } else {
                Schema {
                    rgb: false,
                    ..ca.schema.clone()
                }
            };
            let by = pick_color(&schema, &both, arg_str(args, "color_by").unwrap_or("auto"))
                .or_else(|_| {
                    pick_color(
                        &cb.schema,
                        &both,
                        arg_str(args, "color_by").unwrap_or("auto"),
                    )
                })?;
            let range = range_for(&both, by);
            s.insert("up_axis".into(), json!(up_reason));
            let v = View {
                by,
                range,
                extent: Some((flo, fhi)),
                origin: center(flo, fhi),
                views: &views,
                width,
            };
            for (sample, role) in samples.iter().zip(["before", "after"]) {
                let role_name = if views.len() == 1 {
                    role.to_string()
                } else {
                    String::new()
                };
                for out in draw(
                    ctx,
                    sample,
                    &v,
                    &format!("{}-{role}", stem_of(if role == "before" { a } else { b })),
                    None,
                )? {
                    let r = if role_name.is_empty() {
                        format!("{role}-{}", out.role.clone().unwrap_or_default())
                    } else {
                        role_name.clone()
                    };
                    res.outputs.push(Output {
                        role: Some(r),
                        ..out
                    });
                }
            }
            s.insert("color_by".into(), json!(by.name()));
            s.insert("legend".into(), legend(&both, by, range));
            let svg = heatmap_svg(
                &g,
                &format!(
                    "Point density change ({nx}×{ny} cells of {}, top view)",
                    fmt_val("x", cell)
                ),
            );
            let hp = ctx.out_path("diff-density", "png");
            formats::render::svg_to_png(&svg, &hp, width)?;
            res.outputs.push(Output::file(hp).with_role("change"));
        }
    }
    res.truncated = !(complete_a && complete_b);
    res.summary = Value::Object(s);
    Ok(res)
}
