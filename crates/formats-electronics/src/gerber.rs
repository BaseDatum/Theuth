//! Gerber RS-274X (and X2/X3 attributes) interpreter: apertures (standard and macros), linear/circular draws, flashes,
//! regions, polarity, load transforms and step-and-repeat → objects in millimetres → SVG fragments.

use crate::f;
use crate::kicad_pcb::BBox;
use formats::FmtError;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

pub type Pt = (f64, f64);

/// One aperture primitive in aperture-local mm; `dark == false` clears.
#[derive(Clone, Debug)]
pub enum Prim {
    Circle { c: Pt, r: f64, dark: bool },
    Poly { pts: Vec<Pt>, dark: bool },
}

#[derive(Clone, Debug)]
pub struct Aperture {
    pub code: u32,
    /// "C", "R", "O", "P" or the macro name.
    pub template: String,
    /// Parameters as written (file units).
    pub params: Vec<f64>,
    pub function: Option<String>,
    pub prims: Vec<Prim>,
    /// Circle diameter for stroking (mm), if a plain circle.
    pub circle_d: Option<f64>,
    /// Extent radius (mm).
    pub radius: f64,
}

#[derive(Clone, Debug)]
pub struct Seg {
    pub to: Pt,
    /// (center, clockwise) for circular segments.
    pub arc: Option<(Pt, bool)>,
}

#[derive(Clone, Debug)]
pub enum Obj {
    Draw {
        ap: u32,
        from: Pt,
        seg: Seg,
    },
    Flash {
        ap: u32,
        at: Pt,
        mirror: (bool, bool),
        rot: f64,
        scale: f64,
    },
    Region {
        contours: Vec<(Pt, Vec<Seg>)>,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Counts {
    pub draws: usize,
    pub arcs: usize,
    pub flashes: usize,
    pub regions: usize,
    pub clear_objects: usize,
    pub step_repeats: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Layer {
    pub attrs: BTreeMap<String, String>,
    pub units: String,
    pub format: String,
    pub apertures: BTreeMap<u32, Aperture>,
    pub macros: Vec<String>,
    /// (dark, object)
    pub objects: Vec<(bool, Obj)>,
    pub counts: Counts,
    pub bbox: BBox,
    pub warnings: Vec<String>,
    /// Flash/draw use count per aperture.
    pub usage: BTreeMap<u32, (usize, usize)>,
}

impl Default for BBox {
    fn default() -> Self {
        BBox::empty()
    }
}

// ----------------------------------------------------------------------------------------------------------------
// Macro expressions

fn eval_expr(s: &str, vars: &HashMap<usize, f64>) -> Result<f64, String> {
    let toks: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    let mut i = 0;
    let v = expr(&toks, &mut i, vars)?;
    if i != toks.len() {
        return Err(format!("trailing input in expression {s:?}"));
    }
    Ok(v)
}

fn expr(t: &[char], i: &mut usize, vars: &HashMap<usize, f64>) -> Result<f64, String> {
    let mut v = term(t, i, vars)?;
    while *i < t.len() && (t[*i] == '+' || t[*i] == '-') {
        let op = t[*i];
        *i += 1;
        let r = term(t, i, vars)?;
        v = if op == '+' { v + r } else { v - r };
    }
    Ok(v)
}

fn term(t: &[char], i: &mut usize, vars: &HashMap<usize, f64>) -> Result<f64, String> {
    let mut v = factor(t, i, vars)?;
    while *i < t.len() && matches!(t[*i], 'x' | 'X' | '/') {
        let op = t[*i];
        *i += 1;
        let r = factor(t, i, vars)?;
        v = if op == '/' {
            if r == 0.0 {
                0.0
            } else {
                v / r
            }
        } else {
            v * r
        };
    }
    Ok(v)
}

fn factor(t: &[char], i: &mut usize, vars: &HashMap<usize, f64>) -> Result<f64, String> {
    if *i >= t.len() {
        return Err("unexpected end of expression".into());
    }
    match t[*i] {
        '-' => {
            *i += 1;
            Ok(-factor(t, i, vars)?)
        }
        '+' => {
            *i += 1;
            factor(t, i, vars)
        }
        '(' => {
            *i += 1;
            let v = expr(t, i, vars)?;
            if *i < t.len() && t[*i] == ')' {
                *i += 1;
            }
            Ok(v)
        }
        '$' => {
            *i += 1;
            let s = *i;
            while *i < t.len() && t[*i].is_ascii_digit() {
                *i += 1;
            }
            let n: usize = t[s..*i]
                .iter()
                .collect::<String>()
                .parse()
                .map_err(|_| "bad variable".to_string())?;
            Ok(vars.get(&n).copied().unwrap_or(0.0))
        }
        _ => {
            let s = *i;
            while *i < t.len() && (t[*i].is_ascii_digit() || t[*i] == '.') {
                *i += 1;
            }
            if s == *i {
                return Err(format!("unexpected {:?} in expression", t[*i]));
            }
            t[s..*i]
                .iter()
                .collect::<String>()
                .parse()
                .map_err(|e| format!("number: {e}"))
        }
    }
}

fn rot_pt(p: Pt, deg: f64) -> Pt {
    if deg == 0.0 {
        return p;
    }
    let (s, c) = deg.to_radians().sin_cos();
    (p.0 * c - p.1 * s, p.0 * s + p.1 * c)
}

fn regular_poly(c: Pt, d: f64, n: usize, rot: f64) -> Vec<Pt> {
    let n = n.clamp(3, 64);
    (0..n)
        .map(|k| {
            let a = (rot + 360.0 * k as f64 / n as f64).to_radians();
            (c.0 + d / 2.0 * a.cos(), c.1 + d / 2.0 * a.sin())
        })
        .collect()
}

fn rect_poly(c: Pt, w: f64, h: f64) -> Vec<Pt> {
    vec![
        (c.0 - w / 2.0, c.1 - h / 2.0),
        (c.0 + w / 2.0, c.1 - h / 2.0),
        (c.0 + w / 2.0, c.1 + h / 2.0),
        (c.0 - w / 2.0, c.1 + h / 2.0),
    ]
}

fn obround(w: f64, h: f64) -> Vec<Pt> {
    let r = w.min(h) / 2.0;
    let mut v = Vec::new();
    let (cx, cy) = if w >= h {
        (w / 2.0 - r, 0.0)
    } else {
        (0.0, h / 2.0 - r)
    };
    let centers = [(cx, cy), (-cx, -cy)];
    let start = if w >= h { -90.0f64 } else { 0.0 };
    for (k, c) in centers.iter().enumerate() {
        for i in 0..=16 {
            let a = (start + 180.0 * k as f64 + 180.0 * i as f64 / 16.0).to_radians();
            v.push((c.0 + r * a.cos(), c.1 + r * a.sin()));
        }
    }
    v
}

/// Instantiate a macro body with parameters (all in file units; `k` converts to mm).
fn macro_prims(body: &[String], params: &[f64], k: f64, warnings: &mut Vec<String>) -> Vec<Prim> {
    let mut vars: HashMap<usize, f64> = params
        .iter()
        .enumerate()
        .map(|(i, v)| (i + 1, *v))
        .collect();
    let mut out = Vec::new();
    for stmt in body {
        let s = stmt.trim();
        if s.is_empty()
            || s.starts_with('0')
                && (s.len() == 1 || s.as_bytes()[1] == b' ' || s.as_bytes()[1] == b',')
        {
            continue;
        }
        if let Some(rest) = s.strip_prefix('$') {
            if let Some((n, e)) = rest.split_once('=') {
                if let (Ok(n), Ok(v)) = (n.trim().parse::<usize>(), eval_expr(e, &vars)) {
                    vars.insert(n, v);
                }
            }
            continue;
        }
        let parts: Vec<&str> = s.split(',').collect();
        let code = parts[0].trim();
        let vals: Vec<f64> = parts[1..]
            .iter()
            .map(|p| eval_expr(p, &vars).unwrap_or(0.0))
            .collect();
        let g = |i: usize| vals.get(i).copied().unwrap_or(0.0);
        let dark = g(0) != 0.0;
        match code {
            "1" => {
                let rot = g(4);
                let c = rot_pt((g(2) * k, g(3) * k), rot);
                out.push(Prim::Circle {
                    c,
                    r: g(1) * k / 2.0,
                    dark,
                });
            }
            "20" | "2" => {
                let (w, a, b, rot) = (g(1) * k, (g(2) * k, g(3) * k), (g(4) * k, g(5) * k), g(6));
                let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
                if len > 0.0 {
                    let (nx, ny) = (-(b.1 - a.1) / len * w / 2.0, (b.0 - a.0) / len * w / 2.0);
                    let pts = [
                        (a.0 + nx, a.1 + ny),
                        (b.0 + nx, b.1 + ny),
                        (b.0 - nx, b.1 - ny),
                        (a.0 - nx, a.1 - ny),
                    ];
                    out.push(Prim::Poly {
                        pts: pts.iter().map(|p| rot_pt(*p, rot)).collect(),
                        dark,
                    });
                }
            }
            "21" => {
                let pts = rect_poly((g(3) * k, g(4) * k), g(1) * k, g(2) * k);
                out.push(Prim::Poly {
                    pts: pts.iter().map(|p| rot_pt(*p, g(5))).collect(),
                    dark,
                });
            }
            "22" => {
                let (w, h) = (g(1) * k, g(2) * k);
                let pts = rect_poly((g(3) * k + w / 2.0, g(4) * k + h / 2.0), w, h);
                out.push(Prim::Poly {
                    pts: pts.iter().map(|p| rot_pt(*p, g(5))).collect(),
                    dark,
                });
            }
            "4" => {
                let n = g(1) as usize;
                let rot = g(2 + 2 * (n + 1));
                let pts: Vec<Pt> = (0..=n)
                    .map(|i| rot_pt((g(2 + 2 * i) * k, g(3 + 2 * i) * k), rot))
                    .collect();
                out.push(Prim::Poly { pts, dark });
            }
            "5" => {
                let pts = regular_poly((g(2) * k, g(3) * k), g(4) * k, g(1) as usize, 0.0);
                out.push(Prim::Poly {
                    pts: pts.iter().map(|p| rot_pt(*p, g(5))).collect(),
                    dark,
                });
            }
            "6" => {
                // Moiré: cx, cy, outer d, ring thickness, gap, max rings, cross thickness, cross length, rotation.
                let c = (vals.first().copied().unwrap_or(0.0) * k, g(1) * k);
                let (od, th, gap, n, ct, cl, rot) = (
                    g(2) * k,
                    g(3) * k,
                    g(4) * k,
                    g(5) as usize,
                    g(6) * k,
                    g(7) * k,
                    g(8),
                );
                let mut d = od;
                for _ in 0..n.min(32) {
                    if d <= 0.0 {
                        break;
                    }
                    out.push(Prim::Circle {
                        c: rot_pt(c, rot),
                        r: d / 2.0,
                        dark: true,
                    });
                    out.push(Prim::Circle {
                        c: rot_pt(c, rot),
                        r: (d / 2.0 - th).max(0.0),
                        dark: false,
                    });
                    d -= 2.0 * (th + gap);
                }
                for (w, h) in [(cl, ct), (ct, cl)] {
                    out.push(Prim::Poly {
                        pts: rect_poly(c, w, h).iter().map(|p| rot_pt(*p, rot)).collect(),
                        dark: true,
                    });
                }
            }
            "7" => {
                // Thermal: cx, cy, outer d, inner d, gap, rotation → four annulus quadrants.
                let c = (vals.first().copied().unwrap_or(0.0) * k, g(1) * k);
                let (ro, ri, gap, rot) = (g(2) * k / 2.0, g(3) * k / 2.0, g(4) * k, g(5));
                if ro > 0.0 {
                    for q in 0..4 {
                        let base = 90.0 * q as f64;
                        let da = |r: f64| {
                            if r > 0.0 {
                                ((gap / 2.0) / r).clamp(-1.0, 1.0).asin().to_degrees()
                            } else {
                                45.0
                            }
                        };
                        let (o0, o1) = (base + da(ro), base + 90.0 - da(ro));
                        let (i0, i1) = (base + da(ri), base + 90.0 - da(ri));
                        let mut pts = Vec::new();
                        for s in 0..=12 {
                            let a = (o0 + (o1 - o0) * s as f64 / 12.0).to_radians();
                            pts.push((c.0 + ro * a.cos(), c.1 + ro * a.sin()));
                        }
                        for s in (0..=12).rev() {
                            let a = (i0 + (i1 - i0) * s as f64 / 12.0).to_radians();
                            pts.push((c.0 + ri * a.cos(), c.1 + ri * a.sin()));
                        }
                        out.push(Prim::Poly {
                            pts: pts.iter().map(|p| rot_pt(*p, rot)).collect(),
                            dark: true,
                        });
                    }
                }
            }
            other => warnings.push(format!("unknown macro primitive {other:?} skipped")),
        }
    }
    out
}

// ----------------------------------------------------------------------------------------------------------------
// Parser

struct State {
    k: f64,
    int_digits: u32,
    dec_digits: u32,
    trailing: bool,
    incremental: bool,
    pos: Pt,
    interp: u8, // 1 linear, 2 cw, 3 ccw
    multi: bool,
    dcode: u32,
    ap: Option<u32>,
    dark: bool,
    region: Option<Vec<(Pt, Vec<Seg>)>>,
    mirror: (bool, bool),
    rot: f64,
    scale: f64,
    ta_function: Option<String>,
    sr: Option<(u32, u32, f64, f64, usize)>,
}

fn parse_coord(s: &str, st: &State) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains('.') {
        return s.parse::<f64>().ok().map(|v| v * st.k);
    }
    let (neg, digits) = match s.as_bytes()[0] {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let mut d = digits.to_string();
    if st.trailing {
        let total = (st.int_digits + st.dec_digits) as usize;
        while d.len() < total {
            d.push('0');
        }
    }
    let v: f64 = d.parse::<i64>().ok()? as f64 / 10f64.powi(st.dec_digits as i32);
    Some(if neg { -v } else { v } * st.k)
}

/// Split "X123Y-45I6D01" into letter → value pairs.
fn fields(word: &str) -> Vec<(char, &str)> {
    let mut out = Vec::new();
    let b = word.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        if c.is_ascii_alphabetic() {
            let s = i + 1;
            let mut e = s;
            while e < b.len() && !(b[e] as char).is_ascii_alphabetic() {
                e += 1;
            }
            out.push((c, &word[s..e]));
            i = e;
        } else {
            i += 1;
        }
    }
    out
}

pub fn parse(src: &str, deadline: std::time::Instant) -> Result<Layer, FmtError> {
    let mut l = Layer::default();
    let mut st = State {
        k: 1.0,
        int_digits: 3,
        dec_digits: 6,
        trailing: false,
        incremental: false,
        pos: (0.0, 0.0),
        interp: 1,
        multi: false,
        dcode: 2,
        ap: None,
        dark: true,
        region: None,
        mirror: (false, false),
        rot: 0.0,
        scale: 1.0,
        ta_function: None,
        sr: None,
    };
    let mut macros: HashMap<String, Vec<String>> = HashMap::new();
    let mut saw_units = false;
    let b = src.as_bytes();
    let mut i = 0;
    let mut n = 0usize;
    while i < b.len() {
        n += 1;
        if n.is_multiple_of(4096) && std::time::Instant::now() >= deadline {
            return Err(FmtError::Timeout);
        }
        match b[i] {
            b'%' => {
                let end = src[i + 1..]
                    .find('%')
                    .map(|p| i + 1 + p)
                    .ok_or_else(|| FmtError::Parse("unterminated % block".into()))?;
                let block = &src[i + 1..end];
                i = end + 1;
                extended(block, &mut st, &mut l, &mut macros, &mut saw_units)?;
            }
            b'\r' | b'\n' | b' ' | b'\t' => i += 1,
            _ => {
                let end = src[i..].find('*').map(|p| i + p).unwrap_or(b.len());
                let word: String = src[i..end].chars().filter(|c| !c.is_whitespace()).collect();
                i = end + 1;
                if word == "M02" || word == "M00" || word == "M30" {
                    break;
                }
                word_cmd(&word, &mut st, &mut l)?;
            }
        }
    }
    if let Some(sr) = st.sr.take() {
        apply_sr(&mut l, sr);
    }
    if !saw_units {
        l.warnings.push("no %MO units command; assumed mm".into());
    }
    if l.units.is_empty() {
        l.units = "mm".into();
    }
    // Usage and bbox.
    let mut bb = BBox::empty();
    for (dark, o) in &l.objects {
        if !dark {
            l.counts.clear_objects += 1;
        }
        match o {
            Obj::Draw { ap, from, seg } => {
                let r = l.apertures.get(ap).map(|a| a.radius).unwrap_or(0.0);
                l.usage.entry(*ap).or_default().1 += 1;
                bb.add_r(*from, r);
                bb.add_r(seg.to, r);
                if let Some((c, _)) = seg.arc {
                    let rad = ((from.0 - c.0).powi(2) + (from.1 - c.1).powi(2)).sqrt();
                    for p in arc_samples(*from, seg, rad) {
                        bb.add_r(p, r);
                    }
                }
            }
            Obj::Flash { ap, at, scale, .. } => {
                let r = l.apertures.get(ap).map(|a| a.radius).unwrap_or(0.0) * scale;
                l.usage.entry(*ap).or_default().0 += 1;
                bb.add_r(*at, r);
            }
            Obj::Region { contours } => {
                for (s, segs) in contours {
                    bb.add(*s);
                    let mut cur = *s;
                    for sg in segs {
                        if let Some((c, _)) = sg.arc {
                            let rad = ((cur.0 - c.0).powi(2) + (cur.1 - c.1).powi(2)).sqrt();
                            for p in arc_samples(cur, sg, rad) {
                                bb.add(p);
                            }
                        }
                        bb.add(sg.to);
                        cur = sg.to;
                    }
                }
            }
        }
    }
    l.bbox = bb;
    Ok(l)
}

fn arc_samples(from: Pt, seg: &Seg, r: f64) -> Vec<Pt> {
    let Some((c, cw)) = seg.arc else {
        return vec![seg.to];
    };
    let (a0, span) = arc_span(from, seg.to, c, cw);
    (0..=16)
        .map(|i| {
            let a = a0 + span * i as f64 / 16.0;
            (c.0 + r * a.cos(), c.1 + r * a.sin())
        })
        .collect()
}

/// Start angle and signed span (radians) of an arc; equal endpoints = full circle.
pub fn arc_span(from: Pt, to: Pt, c: Pt, cw: bool) -> (f64, f64) {
    let tau = std::f64::consts::TAU;
    let a0 = (from.1 - c.1).atan2(from.0 - c.0);
    let a1 = (to.1 - c.1).atan2(to.0 - c.0);
    let norm = |x: f64| ((x % tau) + tau) % tau;
    let full = (from.0 - to.0).abs() < 1e-9 && (from.1 - to.1).abs() < 1e-9;
    let span = if cw {
        let s = norm(a0 - a1);
        -(if full || s < 1e-12 { tau } else { s })
    } else {
        let s = norm(a1 - a0);
        if full || s < 1e-12 {
            tau
        } else {
            s
        }
    };
    (a0, span)
}

fn extended(
    block: &str,
    st: &mut State,
    l: &mut Layer,
    macros: &mut HashMap<String, Vec<String>>,
    saw_units: &mut bool,
) -> Result<(), FmtError> {
    let block = block.trim();
    if let Some(am) = block.strip_prefix("AM") {
        let mut parts = am.split('*');
        let name = parts.next().unwrap_or("").trim().to_string();
        let body: Vec<String> = parts
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty())
            .collect();
        l.macros.push(name.clone());
        macros.insert(name, body);
        return Ok(());
    }
    for stmt in block.split('*') {
        let s: String = stmt.trim().to_string();
        if s.is_empty() {
            continue;
        }
        let s = s.as_str();
        if let Some(fs) = s.strip_prefix("FS") {
            st.trailing = fs.starts_with('T');
            st.incremental = fs.get(1..2) == Some("I");
            if let Some(xi) = fs.find('X') {
                let d: Vec<u32> = fs[xi + 1..]
                    .chars()
                    .take(2)
                    .filter_map(|c| c.to_digit(10))
                    .collect();
                if d.len() == 2 {
                    st.int_digits = d[0];
                    st.dec_digits = d[1];
                }
            }
            l.format = format!(
                "{}.{} {} zeros omitted, {}",
                st.int_digits,
                st.dec_digits,
                if st.trailing { "trailing" } else { "leading" },
                if st.incremental {
                    "incremental"
                } else {
                    "absolute"
                }
            );
        } else if let Some(mo) = s.strip_prefix("MO") {
            *saw_units = true;
            if mo.starts_with("IN") {
                st.k = 25.4;
                l.units = "inch".into();
            } else {
                st.k = 1.0;
                l.units = "mm".into();
            }
        } else if let Some(ad) = s.strip_prefix("AD") {
            let ad = ad.trim_start_matches('D');
            let digits: String = ad.chars().take_while(|c| c.is_ascii_digit()).collect();
            let code: u32 = digits
                .parse()
                .map_err(|_| FmtError::Parse(format!("bad aperture definition {s:?}")))?;
            let rest = &ad[digits.len()..];
            let (template, params) = match rest.split_once(',') {
                Some((t, p)) => (
                    t.to_string(),
                    p.split('X')
                        .filter_map(|v| v.trim().parse::<f64>().ok())
                        .collect::<Vec<f64>>(),
                ),
                None => (rest.to_string(), vec![]),
            };
            let k = st.k;
            let g = |i: usize| params.get(i).copied().unwrap_or(0.0) * k;
            let mut prims = Vec::new();
            let mut circle_d = None;
            let hole = |prims: &mut Vec<Prim>, i: usize| {
                if params.len() > i && params[i] > 0.0 {
                    prims.push(Prim::Circle {
                        c: (0.0, 0.0),
                        r: params[i] * k / 2.0,
                        dark: false,
                    });
                }
            };
            match template.as_str() {
                "C" => {
                    circle_d = Some(g(0));
                    prims.push(Prim::Circle {
                        c: (0.0, 0.0),
                        r: g(0) / 2.0,
                        dark: true,
                    });
                    hole(&mut prims, 1);
                }
                "R" => {
                    prims.push(Prim::Poly {
                        pts: rect_poly((0.0, 0.0), g(0), g(1)),
                        dark: true,
                    });
                    hole(&mut prims, 2);
                }
                "O" => {
                    prims.push(Prim::Poly {
                        pts: obround(g(0), g(1)),
                        dark: true,
                    });
                    hole(&mut prims, 2);
                }
                "P" => {
                    let rot = params.get(2).copied().unwrap_or(0.0);
                    prims.push(Prim::Poly {
                        pts: regular_poly(
                            (0.0, 0.0),
                            g(0),
                            params.get(1).copied().unwrap_or(3.0) as usize,
                            rot,
                        ),
                        dark: true,
                    });
                    hole(&mut prims, 3);
                }
                name => match macros.get(name) {
                    Some(body) => prims = macro_prims(body, &params, k, &mut l.warnings),
                    None => l
                        .warnings
                        .push(format!("aperture D{code} uses undefined macro {name:?}")),
                },
            }
            let mut radius: f64 = 0.0;
            for p in &prims {
                match p {
                    Prim::Circle { c, r, .. } => {
                        radius = radius.max((c.0.powi(2) + c.1.powi(2)).sqrt() + r)
                    }
                    Prim::Poly { pts, .. } => {
                        for q in pts {
                            radius = radius.max((q.0.powi(2) + q.1.powi(2)).sqrt());
                        }
                    }
                }
            }
            l.apertures.insert(
                code,
                Aperture {
                    code,
                    template,
                    params,
                    function: st.ta_function.clone(),
                    prims,
                    circle_d,
                    radius,
                },
            );
        } else if let Some(lp) = s.strip_prefix("LP") {
            st.dark = !lp.starts_with('C');
        } else if let Some(lm) = s.strip_prefix("LM") {
            st.mirror = match lm {
                "X" => (true, false),
                "Y" => (false, true),
                "XY" => (true, true),
                _ => (false, false),
            };
        } else if let Some(lr) = s.strip_prefix("LR") {
            st.rot = lr.parse().unwrap_or(0.0);
        } else if let Some(ls) = s.strip_prefix("LS") {
            st.scale = ls.parse().unwrap_or(1.0);
        } else if let Some(sr) = s.strip_prefix("SR") {
            if let Some(prev) = st.sr.take() {
                apply_sr(l, prev);
            }
            let fl = fields(sr);
            let get = |c: char| {
                fl.iter()
                    .find(|(k, _)| *k == c)
                    .and_then(|(_, v)| v.parse::<f64>().ok())
            };
            let (x, y) = (
                get('X').unwrap_or(1.0) as u32,
                get('Y').unwrap_or(1.0) as u32,
            );
            if x > 1 || y > 1 {
                l.counts.step_repeats += 1;
                st.sr = Some((
                    x,
                    y,
                    get('I').unwrap_or(0.0) * st.k,
                    get('J').unwrap_or(0.0) * st.k,
                    l.objects.len(),
                ));
            }
        } else if let Some(tf) = s.strip_prefix("TF.") {
            let (k, v) = tf.split_once(',').unwrap_or((tf, ""));
            l.attrs.insert(k.to_string(), v.to_string());
        } else if let Some(ta) = s.strip_prefix("TA.AperFunction,") {
            st.ta_function = Some(ta.to_string());
        } else if s.starts_with("TD") {
            if s == "TD" || s.contains("AperFunction") {
                st.ta_function = None;
            }
        } else if s.starts_with("IP")
            || s.starts_with("IN")
            || s.starts_with("TO")
            || s.starts_with("TA")
            || s.starts_with("LN")
        {
            // Image polarity/name, object attributes: informational.
        } else if s.starts_with("AB") {
            l.warnings
                .push("block apertures (%AB) are not expanded".into());
        } else if s.starts_with("OF")
            || s.starts_with("SF")
            || s.starts_with("MI")
            || s.starts_with("IR")
            || s.starts_with("AS")
        {
            l.warnings
                .push(format!("deprecated image parameter {s:?} ignored"));
        } else if s.starts_with('G')
            || s.starts_with('D')
            || s.starts_with('X')
            || s.starts_with('Y')
        {
            word_cmd(s, st, l)?;
        }
    }
    Ok(())
}

fn apply_sr(l: &mut Layer, (nx, ny, dx, dy, start): (u32, u32, f64, f64, usize)) {
    let base: Vec<(bool, Obj)> = l.objects[start..].to_vec();
    for ix in 0..nx {
        for iy in 0..ny {
            if ix == 0 && iy == 0 {
                continue;
            }
            let (ox, oy) = (dx * ix as f64, dy * iy as f64);
            let t = |p: Pt| (p.0 + ox, p.1 + oy);
            let ts = |s: &Seg| Seg {
                to: t(s.to),
                arc: s.arc.map(|(c, cw)| (t(c), cw)),
            };
            for (dark, o) in &base {
                let o2 = match o {
                    Obj::Draw { ap, from, seg } => Obj::Draw {
                        ap: *ap,
                        from: t(*from),
                        seg: ts(seg),
                    },
                    Obj::Flash {
                        ap,
                        at,
                        mirror,
                        rot,
                        scale,
                    } => Obj::Flash {
                        ap: *ap,
                        at: t(*at),
                        mirror: *mirror,
                        rot: *rot,
                        scale: *scale,
                    },
                    Obj::Region { contours } => Obj::Region {
                        contours: contours
                            .iter()
                            .map(|(s, segs)| (t(*s), segs.iter().map(ts).collect()))
                            .collect(),
                    },
                };
                l.objects.push((*dark, o2));
            }
        }
    }
}

fn word_cmd(word: &str, st: &mut State, l: &mut Layer) -> Result<(), FmtError> {
    if word.starts_with("G04") || word.starts_with("G4 ") || word == "G4" {
        return Ok(());
    }
    let mut rest = word;
    // Leading G codes.
    while let Some(g) = rest.strip_prefix('G') {
        let digits: String = g.chars().take_while(|c| c.is_ascii_digit()).collect();
        let code: u32 = digits.parse().unwrap_or(999);
        rest = &g[digits.len()..];
        match code {
            1 => st.interp = 1,
            2 => st.interp = 2,
            3 => st.interp = 3,
            74 => st.multi = false,
            75 => st.multi = true,
            36 => st.region = Some(Vec::new()),
            37 => {
                if let Some(mut c) = st.region.take() {
                    c.retain(|(_, s)| !s.is_empty());
                    if !c.is_empty() {
                        l.counts.regions += 1;
                        l.objects.push((st.dark, Obj::Region { contours: c }));
                    }
                }
            }
            70 => st.k = 25.4,
            71 => st.k = 1.0,
            90 => st.incremental = false,
            91 => st.incremental = true,
            54 | 55 => {}
            4 => return Ok(()),
            _ => {}
        }
    }
    if rest.is_empty() {
        return Ok(());
    }
    let fl = fields(rest);
    let mut x = None;
    let mut y = None;
    let mut ii = None;
    let mut jj = None;
    let mut d = None;
    for (c, v) in &fl {
        match c {
            'X' => x = parse_coord(v, st),
            'Y' => y = parse_coord(v, st),
            'I' => ii = parse_coord(v, st),
            'J' => jj = parse_coord(v, st),
            'D' => d = v.parse::<u32>().ok(),
            'M' => return Ok(()),
            _ => {}
        }
    }
    if let Some(dc) = d {
        if dc >= 10 {
            st.ap = Some(dc);
            return Ok(());
        }
        st.dcode = dc;
    } else if x.is_none() && y.is_none() {
        return Ok(());
    }
    let target = if st.incremental {
        (st.pos.0 + x.unwrap_or(0.0), st.pos.1 + y.unwrap_or(0.0))
    } else {
        (x.unwrap_or(st.pos.0), y.unwrap_or(st.pos.1))
    };
    let from = st.pos;
    match st.dcode {
        1 => {
            let arc = if st.interp == 1 {
                None
            } else {
                let cw = st.interp == 2;
                let (i, j) = (ii.unwrap_or(0.0), jj.unwrap_or(0.0));
                let c = if st.multi {
                    (from.0 + i, from.1 + j)
                } else {
                    // Single quadrant: pick the sign combination whose arc fits ≤ 90° with equal radii.
                    let mut best = (f64::INFINITY, (from.0 + i, from.1 + j));
                    for (si, sj) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
                        let c = (from.0 + si * i.abs(), from.1 + sj * j.abs());
                        let r0 = ((from.0 - c.0).powi(2) + (from.1 - c.1).powi(2)).sqrt();
                        let r1 = ((target.0 - c.0).powi(2) + (target.1 - c.1).powi(2)).sqrt();
                        let (_, span) = arc_span(from, target, c, cw);
                        let pen = (r0 - r1).abs()
                            + if span.abs() > std::f64::consts::FRAC_PI_2 + 1e-6 {
                                1e6
                            } else {
                                0.0
                            };
                        if pen < best.0 {
                            best = (pen, c);
                        }
                    }
                    best.1
                };
                Some((c, cw))
            };
            if arc.is_some() {
                l.counts.arcs += 1;
            }
            let seg = Seg { to: target, arc };
            match st.region.as_mut() {
                Some(contours) => {
                    if contours
                        .last()
                        .is_none_or(|(s, segs)| segs.is_empty() && *s != from)
                    {
                        contours.push((from, Vec::new()));
                    }
                    if let Some(last) = contours.last_mut() {
                        last.1.push(seg);
                    }
                }
                None => {
                    l.counts.draws += 1;
                    if let Some(ap) = st.ap {
                        l.objects.push((st.dark, Obj::Draw { ap, from, seg }));
                    }
                }
            }
        }
        2 => {
            if let Some(contours) = st.region.as_mut() {
                contours.push((target, Vec::new()));
            }
        }
        3 => {
            l.counts.flashes += 1;
            if let Some(ap) = st.ap {
                l.objects.push((
                    st.dark,
                    Obj::Flash {
                        ap,
                        at: target,
                        mirror: st.mirror,
                        rot: st.rot,
                        scale: st.scale,
                    },
                ));
            }
        }
        _ => {}
    }
    st.pos = target;
    Ok(())
}

// ----------------------------------------------------------------------------------------------------------------
// SVG

fn prims_svg(prims: &[Prim], o: &mut String) {
    for p in prims {
        match p {
            Prim::Circle { c, r, .. } => {
                let _ = write!(
                    o,
                    r#"<circle cx="{}" cy="{}" r="{}"/>"#,
                    f(c.0),
                    f(c.1),
                    f(*r)
                );
            }
            Prim::Poly { pts, .. } => {
                let d: Vec<String> = pts
                    .iter()
                    .map(|p| format!("{},{}", f(p.0), f(p.1)))
                    .collect();
                let _ = write!(o, r#"<polygon points="{}"/>"#, d.join(" "));
            }
        }
    }
}

/// Nest (dark, svg) runs so that each clear run masks everything drawn before it.
/// Returns (defs, body). `ids` keeps mask ids unique across a document.
pub fn layered(runs: Vec<(bool, String)>, ids: &mut usize, extent: &BBox) -> (String, String) {
    let mut defs = String::new();
    let mut body = String::new();
    let (x, y, w, h) = (
        extent.min.0 - 10.0,
        extent.min.1 - 10.0,
        extent.w() + 20.0,
        extent.h() + 20.0,
    );
    for (dark, s) in runs {
        if dark {
            body.push_str(&s);
        } else if !body.is_empty() {
            *ids += 1;
            let id = format!("clr{}", *ids);
            let _ = write!(
                defs,
                r#"<mask id="{id}" maskUnits="userSpaceOnUse" x="{}" y="{}" width="{}" height="{}"><rect x="{}" y="{}" width="{}" height="{}" fill="white"/><g fill="black" stroke="black">{s}</g></mask>"#,
                f(x),
                f(y),
                f(w),
                f(h),
                f(x),
                f(y),
                f(w),
                f(h)
            );
            body = format!(r#"<g mask="url(#{id})">{body}</g>"#);
        }
    }
    (defs, body)
}

impl Layer {
    /// SVG fragment for this layer in Gerber coordinates (Y up; caller flips), filled/stroked with `color`.
    /// Returns (defs, body).
    pub fn svg(
        &self,
        color: &str,
        prefix: &str,
        ids: &mut usize,
        extent: &BBox,
    ) -> (String, String) {
        let mut defs = String::new();
        let mut used_aps: Vec<u32> = self
            .objects
            .iter()
            .filter_map(|(_, o)| {
                if let Obj::Flash { ap, .. } = o {
                    Some(*ap)
                } else {
                    None
                }
            })
            .collect();
        used_aps.sort();
        used_aps.dedup();
        for code in used_aps {
            let Some(ap) = self.apertures.get(&code) else {
                continue;
            };
            let runs = split_runs(&ap.prims);
            let (d, b) = layered(
                runs,
                ids,
                &BBox {
                    min: (-ap.radius - 1.0, -ap.radius - 1.0),
                    max: (ap.radius + 1.0, ap.radius + 1.0),
                },
            );
            defs.push_str(&d);
            let _ = write!(defs, r#"<g id="{prefix}a{code}">{b}</g>"#);
        }
        // Group consecutive objects of the same polarity.
        let mut runs: Vec<(bool, String)> = Vec::new();
        for (dark, o) in &self.objects {
            if runs.last().is_none_or(|r| r.0 != *dark) {
                runs.push((*dark, String::new()));
            }
            let s = &mut runs.last_mut().unwrap().1;
            self.obj_svg(o, prefix, s);
        }
        let (d2, body) = layered(runs, ids, extent);
        defs.push_str(&d2);
        (
            defs,
            format!(r#"<g fill="{color}" stroke="{color}" stroke-width="0">{body}</g>"#),
        )
    }

    fn obj_svg(&self, o: &Obj, prefix: &str, s: &mut String) {
        match o {
            Obj::Draw { ap, from, seg } => {
                let a = self.apertures.get(ap);
                let w = a
                    .map(|a| a.circle_d.unwrap_or(a.radius * 2.0))
                    .unwrap_or(0.0);
                if w <= 0.0 {
                    return;
                }
                // Rectangular aperture straight draws: exact swept hull.
                if let (Some(a), None) = (a, seg.arc) {
                    if a.circle_d.is_none() && a.template == "R" {
                        if let Some(Prim::Poly { pts, .. }) = a.prims.first() {
                            let mut all: Vec<Pt> =
                                pts.iter().map(|p| (p.0 + from.0, p.1 + from.1)).collect();
                            all.extend(pts.iter().map(|p| (p.0 + seg.to.0, p.1 + seg.to.1)));
                            let hull = convex_hull(all);
                            let d: Vec<String> = hull
                                .iter()
                                .map(|p| format!("{},{}", f(p.0), f(p.1)))
                                .collect();
                            let _ = write!(s, r#"<polygon points="{}"/>"#, d.join(" "));
                            return;
                        }
                    }
                }
                let cap = if a.is_some_and(|a| a.circle_d.is_some()) {
                    "round"
                } else {
                    "square"
                };
                let _ = write!(
                    s,
                    r#"<path d="M {} {} {}" fill="none" stroke-width="{}" stroke-linecap="{cap}"/>"#,
                    f(from.0),
                    f(from.1),
                    seg_path(*from, seg),
                    f(w)
                );
            }
            Obj::Flash {
                ap,
                at,
                mirror,
                rot,
                scale,
            } => {
                let mut t = format!("translate({} {})", f(at.0), f(at.1));
                if *rot != 0.0 {
                    let _ = write!(t, " rotate({})", f(*rot));
                }
                if *scale != 1.0 || mirror.0 || mirror.1 {
                    let _ = write!(
                        t,
                        " scale({} {})",
                        f(if mirror.0 { -scale } else { *scale }),
                        f(if mirror.1 { -scale } else { *scale })
                    );
                }
                let _ = write!(s, r##"<use href="#{prefix}a{ap}" transform="{t}"/>"##);
            }
            Obj::Region { contours } => {
                for (start, segs) in contours {
                    let mut d = format!("M {} {}", f(start.0), f(start.1));
                    let mut cur = *start;
                    for sg in segs {
                        d.push(' ');
                        d.push_str(&seg_path(cur, sg));
                        cur = sg.to;
                    }
                    let _ = write!(s, r#"<path d="{d} Z"/>"#);
                }
            }
        }
    }
}

fn split_runs(prims: &[Prim]) -> Vec<(bool, String)> {
    let mut runs: Vec<(bool, String)> = Vec::new();
    for p in prims {
        let dark = match p {
            Prim::Circle { dark, .. } | Prim::Poly { dark, .. } => *dark,
        };
        if runs.last().is_none_or(|r| r.0 != dark) {
            runs.push((dark, String::new()));
        }
        prims_svg(std::slice::from_ref(p), &mut runs.last_mut().unwrap().1);
    }
    runs
}

/// SVG path segment from `from` along `seg` (no leading M).
pub fn seg_path(from: Pt, seg: &Seg) -> String {
    match seg.arc {
        None => format!("L {} {}", f(seg.to.0), f(seg.to.1)),
        Some((c, cw)) => {
            let r = ((from.0 - c.0).powi(2) + (from.1 - c.1).powi(2)).sqrt();
            let (a0, span) = arc_span(from, seg.to, c, cw);
            let sweep = if cw { 0 } else { 1 };
            if span.abs() >= std::f64::consts::TAU - 1e-9 {
                // Full circle: two half arcs.
                let mid = (
                    c.0 + r * (a0 + span / 2.0).cos(),
                    c.1 + r * (a0 + span / 2.0).sin(),
                );
                format!(
                    "A {} {} 0 0 {sweep} {} {} A {} {} 0 0 {sweep} {} {}",
                    f(r),
                    f(r),
                    f(mid.0),
                    f(mid.1),
                    f(r),
                    f(r),
                    f(seg.to.0),
                    f(seg.to.1)
                )
            } else {
                let large = if span.abs() > std::f64::consts::PI {
                    1
                } else {
                    0
                };
                format!(
                    "A {} {} 0 {large} {sweep} {} {}",
                    f(r),
                    f(r),
                    f(seg.to.0),
                    f(seg.to.1)
                )
            }
        }
    }
}

fn convex_hull(mut p: Vec<Pt>) -> Vec<Pt> {
    p.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    p.dedup();
    if p.len() < 3 {
        return p;
    }
    let cross = |o: Pt, a: Pt, b: Pt| (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0);
    let mut lower: Vec<Pt> = Vec::new();
    for &q in &p {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], q) <= 0.0 {
            lower.pop();
        }
        lower.push(q);
    }
    let mut upper: Vec<Pt> = Vec::new();
    for &q in p.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], q) <= 0.0 {
            upper.pop();
        }
        upper.push(q);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Aperture signature independent of its D-code, for diffs: "C 0.3000 [Conductor]".
pub fn aperture_signature(a: &Aperture) -> String {
    let p: Vec<String> = a.params.iter().map(|v| format!("{v:.4}")).collect();
    format!(
        "{} {}{}",
        a.template,
        p.join("x"),
        a.function
            .as_ref()
            .map(|f| format!(" [{f}]"))
            .unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn expressions() {
        let mut v = std::collections::HashMap::new();
        v.insert(1, 0.5);
        v.insert(2, 2.0);
        assert_eq!(super::eval_expr("$1+$1", &v).unwrap(), 1.0);
        assert_eq!(super::eval_expr("($2-$1)x2", &v).unwrap(), 3.0);
        assert_eq!(super::eval_expr("-$2/4", &v).unwrap(), -0.5);
    }

    #[test]
    fn coordinates_and_ops() {
        let src = "%FSLAX24Y24*%%MOIN*%%ADD10C,0.010*%%ADD11R,0.05X0.1*%D10*X0Y0D02*X10000Y0D01*D11*X5000Y5000D03*G36*X0Y0D02*X10000Y0D01*Y10000D01*X0D01*Y0D01*G37*%LPC*%G75*G03X0Y0I5000J0D01*M02*";
        let l = super::parse(
            src,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(l.counts.draws, 2);
        assert_eq!(l.counts.flashes, 1);
        assert_eq!(l.counts.regions, 1);
        assert_eq!(l.counts.arcs, 1);
        assert_eq!(l.counts.clear_objects, 1);
        // Full circle centred at x=12.7 mm (r=12.7) stroked with D11 (half-diagonal 1.42 mm).
        assert!((l.bbox.max.0 - 26.82).abs() < 0.01, "{:?}", l.bbox);
    }
}
