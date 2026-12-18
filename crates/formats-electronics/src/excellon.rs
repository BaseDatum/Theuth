//! Excellon (NC drill) reader: header tool table, units and zero format, drill hits, G85 slots and G00/M15 routes.

use crate::kicad_pcb::BBox;
use formats::FmtError;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct Tool {
    pub diameter_mm: f64,
    pub function: Option<String>,
}

/// A slot or routed segment: (tool, from, to) in mm.
pub type Slot = (u32, (f64, f64), (f64, f64));

#[derive(Clone, Debug, Default)]
pub struct Drill {
    pub units: String,
    pub zeros: String,
    pub tools: BTreeMap<u32, Tool>,
    /// (tool, x, y) in mm.
    pub holes: Vec<(u32, f64, f64)>,
    /// Slots and routed paths: (tool, from, to) in mm.
    pub slots: Vec<Slot>,
    pub file_function: Option<String>,
    pub plated: Option<bool>,
    pub generator: Option<String>,
    pub bbox: BBox,
    pub warnings: Vec<String>,
}

impl Drill {
    pub fn diameter(&self, t: u32) -> f64 {
        self.tools.get(&t).map(|t| t.diameter_mm).unwrap_or(0.0)
    }
}

pub fn looks_like(head: &str) -> bool {
    let h = head.trim_start();
    h.starts_with("M48")
        || h.starts_with(";") && h.contains("M48")
        || (h.contains("\nM48") || h.contains("\r\nM48"))
}

pub fn parse(src: &str) -> Result<Drill, FmtError> {
    let mut d = Drill {
        units: "inch".into(),
        zeros: "LZ".into(),
        ..Default::default()
    };
    let mut metric = false;
    let mut lz = true; // leading zeros kept → trailing suppressed
    let mut int_digits = 2u32;
    let mut dec_digits = 4u32;
    let mut explicit_fmt = false;
    let mut header = false;
    let mut seen_m48 = false;
    let mut tool = 0u32;
    let mut pos = (0.0f64, 0.0f64);
    let mut incremental = false;
    let mut pending_fn: Option<String> = None;
    let mut route_down = false;
    let mut route_mode = false;
    for raw in src.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(c) = line.strip_prefix(';') {
            let c = c.trim();
            if let Some(attr) = c.strip_prefix("#@! ") {
                if let Some(ff) = attr.strip_prefix("TF.FileFunction,") {
                    d.file_function = Some(ff.to_string());
                    if ff.contains("NonPlated") {
                        d.plated = Some(false);
                    } else if ff.contains("Plated") {
                        d.plated = Some(true);
                    }
                } else if let Some(g) = attr.strip_prefix("TF.GenerationSoftware,") {
                    d.generator = Some(g.to_string());
                } else if let Some(af) = attr.strip_prefix("TA.AperFunction,") {
                    pending_fn = Some(af.to_string());
                }
            } else if let Some(fmt) = c.strip_prefix("FORMAT={") {
                // KiCad: FORMAT={3:3/ absolute / metric / suppress trailing zeros}
                let spec = fmt.split('/').next().unwrap_or("").trim();
                if let Some((a, b)) = spec.split_once(':') {
                    if let (Ok(a), Ok(b)) = (a.trim().parse(), b.trim().parse()) {
                        int_digits = a;
                        dec_digits = b;
                        explicit_fmt = true;
                    }
                }
            }
            continue;
        }
        let up = line.to_ascii_uppercase();
        if up.starts_with("M48") {
            header = true;
            seen_m48 = true;
            continue;
        }
        if header && (up == "%" || up.starts_with("M95")) {
            header = false;
            continue;
        }
        if up.starts_with("INCH") || up.starts_with("METRIC") {
            metric = up.starts_with("METRIC");
            d.units = if metric { "mm".into() } else { "inch".into() };
            if up.contains(",TZ") {
                lz = false;
            } else if up.contains(",LZ") {
                lz = true;
            }
            if !explicit_fmt {
                if metric {
                    int_digits = 3;
                    dec_digits = 3;
                } else {
                    int_digits = 2;
                    dec_digits = 4;
                }
            }
            if let Some(p) = up.find(",0") {
                // e.g. METRIC,LZ,000.000
                let spec = &up[p + 1..];
                if let Some((a, b)) = spec.split_once('.') {
                    int_digits = a.len() as u32;
                    dec_digits = b.len() as u32;
                    explicit_fmt = true;
                }
            }
            continue;
        }
        if up == "M71" {
            metric = true;
            d.units = "mm".into();
            continue;
        }
        if up == "M72" {
            metric = false;
            d.units = "inch".into();
            continue;
        }
        if up.starts_with("M30") || up.starts_with("M00") {
            break;
        }
        if up.starts_with("G90") {
            incremental = false;
            continue;
        }
        if up.starts_with("G91") {
            incremental = true;
            continue;
        }
        let k = if metric { 1.0 } else { 25.4 };
        // Tool definition (header) or selection (body).
        if let Some(t) = up.strip_prefix('T') {
            let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
            let Ok(n) = digits.parse::<u32>() else {
                continue;
            };
            let rest = &t[digits.len()..];
            if let Some(ci) = rest.find('C') {
                let num: String = rest[ci + 1..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.')
                    .collect();
                if let Ok(dia) = num.parse::<f64>() {
                    d.tools.insert(
                        n,
                        Tool {
                            diameter_mm: dia * k,
                            function: pending_fn.take(),
                        },
                    );
                }
            }
            tool = n;
            continue;
        }
        if header {
            continue;
        }
        if up.starts_with("M15") {
            route_down = true;
            continue;
        }
        if up.starts_with("M16") || up.starts_with("M17") {
            route_down = false;
            continue;
        }
        if up.starts_with("G05") || up.starts_with("G5") || up.starts_with("G81") {
            route_mode = false;
            continue;
        }
        let parse_xy = |s: &str, pos: (f64, f64)| -> (f64, f64) {
            let mut x = None;
            let mut y = None;
            let b = s.as_bytes();
            let mut i = 0;
            while i < b.len() {
                let c = b[i] as char;
                if c == 'X' || c == 'Y' {
                    let st = i + 1;
                    let mut e = st;
                    while e < b.len()
                        && (b[e].is_ascii_digit() || b[e] == b'.' || b[e] == b'-' || b[e] == b'+')
                    {
                        e += 1;
                    }
                    let v = num(&s[st..e], lz, int_digits, dec_digits) * k;
                    if c == 'X' {
                        x = Some(v)
                    } else {
                        y = Some(v)
                    }
                    i = e;
                } else {
                    i += 1;
                }
            }
            if incremental {
                (pos.0 + x.unwrap_or(0.0), pos.1 + y.unwrap_or(0.0))
            } else {
                (x.unwrap_or(pos.0), y.unwrap_or(pos.1))
            }
        };
        if let Some(gi) = up.find("G85") {
            let a = parse_xy(&up[..gi], pos);
            let b = parse_xy(&up[gi + 3..], a);
            d.slots.push((tool, a, b));
            pos = b;
            continue;
        }
        if up.starts_with("G00") || up.starts_with("G0X") || up.starts_with("G0Y") {
            route_mode = true;
            route_down = false;
            pos = parse_xy(&up[up.find(['X', 'Y']).unwrap_or(up.len())..], pos);
            continue;
        }
        if up.starts_with("G01") || up.starts_with("G1X") {
            let p = parse_xy(&up[up.find(['X', 'Y']).unwrap_or(up.len())..], pos);
            if route_down {
                d.slots.push((tool, pos, p));
            }
            pos = p;
            continue;
        }
        if up.starts_with('X') || up.starts_with('Y') {
            let p = parse_xy(&up, pos);
            if route_mode && route_down {
                d.slots.push((tool, pos, p));
            } else if !route_mode {
                d.holes.push((tool, p.0, p.1));
            }
            pos = p;
            continue;
        }
        if up.starts_with("G02") || up.starts_with("G03") {
            d.warnings
                .push("routed arcs (G02/G03) drawn as straight slots".into());
            let p = parse_xy(&up[up.find(['X', 'Y']).unwrap_or(up.len())..], pos);
            if route_down {
                d.slots.push((tool, pos, p));
            }
            pos = p;
        }
    }
    if !seen_m48 && d.tools.is_empty() {
        return Err(FmtError::Parse(
            "not an Excellon file (no M48 header or tool table)".into(),
        ));
    }
    d.zeros = if lz {
        "LZ (leading kept)".into()
    } else {
        "TZ (trailing kept)".into()
    };
    d.warnings.dedup();
    let mut bb = BBox::empty();
    for (t, x, y) in &d.holes {
        bb.add_r((*x, *y), d.diameter(*t) / 2.0);
    }
    for (t, a, b) in &d.slots {
        bb.add_r(*a, d.diameter(*t) / 2.0);
        bb.add_r(*b, d.diameter(*t) / 2.0);
    }
    d.bbox = bb;
    Ok(d)
}

/// A coordinate with an explicit decimal point, or an implicit one per the zero mode.
fn num(s: &str, lz: bool, int_digits: u32, dec_digits: u32) -> f64 {
    if s.contains('.') {
        return s.parse().unwrap_or(0.0);
    }
    let (neg, digits) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let v = if lz {
        // Leading zeros present, trailing suppressed: digits are the first N of int+dec.
        let mut dd = digits.to_string();
        while dd.len() < (int_digits + dec_digits) as usize {
            dd.push('0');
        }
        dd.parse::<f64>().unwrap_or(0.0) / 10f64.powi(dec_digits as i32)
    } else {
        digits.parse::<f64>().unwrap_or(0.0) / 10f64.powi(dec_digits as i32)
    };
    if neg {
        -v
    } else {
        v
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn implicit_and_slots() {
        let src =
            "M48\nINCH,LZ\nT1C0.0280\nT2C0.040\n%\nT1\nX01Y02\nX-005Y0125\nT2\nX0Y0G85X01Y0\nM30\n";
        let d = super::parse(src).unwrap();
        assert_eq!(d.holes.len(), 2);
        assert!(
            (d.holes[0].1 - 25.4).abs() < 1e-9 && (d.holes[0].2 - 50.8).abs() < 1e-9,
            "{:?}",
            d.holes
        );
        assert!((d.holes[1].1 + 12.7).abs() < 1e-9, "{:?}", d.holes);
        assert_eq!(d.slots.len(), 1);
        assert!((d.diameter(2) - 1.016).abs() < 1e-9);
    }
}
