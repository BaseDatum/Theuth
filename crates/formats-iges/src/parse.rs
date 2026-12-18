//! IGES fixed-format ASCII: section split, Global/Directory/Parameter parsing, and a writer that re-emits all five
//! sections in 80-column form (used by `edit`).

use std::collections::HashMap;

use formats::FmtError;

/// One Directory Entry (two D lines) with its parameter data.
#[derive(Debug, Clone)]
pub struct Entity {
    /// Sequence number of the first D line (the "DE pointer" other entities use).
    pub de: u32,
    pub etype: i32,
    pub structure: i64,
    pub font: i64,
    /// Positive level number, or negative pointer to a 406 form-1 definition-levels property.
    pub level: i64,
    pub view: i64,
    /// Pointer to a 124 transformation matrix (0 = none).
    pub transform: i64,
    pub label_assoc: i64,
    /// Status digits: blank, subordinate switch, entity use flag, hierarchy.
    pub status: [u8; 4],
    pub weight: i64,
    /// 0..8 colour number, or negative pointer to a 314 colour definition.
    pub color: i64,
    pub form: i64,
    pub label: String,
    pub subscript: i64,
    /// Raw parameter tokens after the entity-type token (Hollerith strings kept as `nH...`).
    pub params: Vec<String>,
    /// The two raw D lines (columns 1-72), kept so unedited fields round-trip byte for byte.
    pub d1: String,
    pub d2: String,
}

/// A parsed IGES file.
#[derive(Debug, Clone)]
pub struct Iges {
    pub start: Vec<String>,
    /// Raw Global tokens (index 0 = field 1).
    pub global: Vec<String>,
    pub pd: char,
    pub rd: char,
    pub entities: Vec<Entity>,
    by_de: HashMap<u32, usize>,
}

/// Decode a token as an integer (`""` → None). Accepts reals that are whole numbers.
pub fn tok_int(t: &str) -> Option<i64> {
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<i64>().ok().or_else(|| {
        tok_real(t)
            .filter(|v| v.fract() == 0.0 && v.abs() < 9e15)
            .map(|v| v as i64)
    })
}

/// Decode a token as a real (`D` exponents allowed).
pub fn tok_real(t: &str) -> Option<f64> {
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    let s: String = t
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if c == 'D' || c == 'd' { 'E' } else { c })
        .collect();
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Decode a Hollerith token `nHtext` (or return the raw token).
pub fn tok_str(t: &str) -> String {
    let t = t.trim_start();
    if let Some(h) = t.find(['H', 'h'])
        && h > 0
        && t[..h].bytes().all(|b| b.is_ascii_digit())
    {
        let n: usize = t[..h].parse().unwrap_or(0);
        let rest = &t[h + 1..];
        return rest.chars().take(n).collect();
    }
    t.trim().to_string()
}

/// Encode a string as a Hollerith token.
pub fn hollerith(s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else {
        format!("{}H{}", s.chars().count(), s)
    }
}

/// Format a real so IGES readers see a real (always a decimal point, `E` exponent).
pub fn fmt_real(v: f64) -> String {
    if !v.is_finite() {
        return "0.".into();
    }
    let s = format!("{v:?}");
    let (mant, exp) = match s.find('e') {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s.as_str(), None),
    };
    let mut m = mant.to_string();
    if !m.contains('.') {
        m.push('.');
    }
    if let Some(stripped) = m.strip_suffix(".0") {
        m = format!("{stripped}.");
    }
    match exp {
        Some(e) => format!("{m}E{e}"),
        None => m,
    }
}

/// Split `s` into tokens at `pd`, stopping at the first top-level `rd`. Hollerith strings may contain delimiters.
pub fn tokenize(s: &str, pd: char, rd: char) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == pd || c == rd {
            out.push(cur.trim().to_string());
            cur.clear();
            if c == rd {
                return out;
            }
            i += 1;
            continue;
        }
        if (c == 'H' || c == 'h')
            && !cur.trim().is_empty()
            && cur.trim().bytes().all(|b| b.is_ascii_digit())
        {
            let n: usize = cur.trim().parse().unwrap_or(0);
            let mut tok = format!("{}H", cur.trim());
            let end = (i + 1 + n).min(chars.len());
            tok.extend(&chars[i + 1..end]);
            cur = tok;
            i = end;
            continue;
        }
        cur.push(c);
        i += 1;
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn field(line: &str, i: usize) -> &str {
    let a = (i * 8).min(line.len());
    let b = (i * 8 + 8).min(line.len());
    line.get(a..b).unwrap_or("").trim()
}

fn field_int(line: &str, i: usize) -> i64 {
    tok_int(field(line, i)).unwrap_or(0)
}

/// Global field names (1-based field number → name).
pub const GLOBAL_FIELDS: [&str; 26] = [
    "parameter_delimiter",
    "record_delimiter",
    "sender_product_id",
    "file_name",
    "native_system_id",
    "preprocessor_version",
    "integer_bits",
    "single_max_power",
    "single_digits",
    "double_max_power",
    "double_digits",
    "receiver_product_id",
    "model_scale",
    "units_flag",
    "units_name",
    "max_line_weight_gradations",
    "max_line_width",
    "exchange_date",
    "min_resolution",
    "max_coordinate",
    "author",
    "organization",
    "version_flag",
    "drafting_standard",
    "model_date",
    "application_protocol",
];

/// Units flag → (name, metres per unit).
pub fn unit_info(flag: i64) -> Option<(&'static str, f64)> {
    Some(match flag {
        1 => ("IN", 0.0254),
        2 => ("MM", 0.001),
        4 => ("FT", 0.3048),
        5 => ("MI", 1609.344),
        6 => ("M", 1.0),
        7 => ("KM", 1000.0),
        8 => ("MIL", 0.0000254),
        9 => ("UM", 0.000001),
        10 => ("CM", 0.01),
        11 => ("UIN", 0.0000000254),
        _ => return None,
    })
}

/// Unit name (`"MM"`, `"in"`, `"2HMM"`, `"inch"`, …) → flag.
pub fn unit_flag(name: &str) -> Option<i64> {
    let n = name.trim().to_ascii_uppercase();
    let n = n
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .trim_start_matches('H');
    Some(match n {
        "IN" | "INCH" | "INCHES" => 1,
        "MM" | "MILLIMETER" | "MILLIMETRE" | "MILLIMETERS" | "MILLIMETRES" => 2,
        "FT" | "FOOT" | "FEET" => 4,
        "MI" | "MILE" | "MILES" => 5,
        "M" | "METER" | "METRE" | "METERS" | "METRES" => 6,
        "KM" | "KILOMETER" | "KILOMETRE" => 7,
        "MIL" | "MILS" => 8,
        "UM" | "MICRON" | "MICRONS" | "MICROMETER" | "MICROMETRE" => 9,
        "CM" | "CENTIMETER" | "CENTIMETRE" => 10,
        "UIN" | "MICROINCH" => 11,
        _ => return None,
    })
}

impl Iges {
    pub fn parse(bytes: &[u8]) -> Result<Self, FmtError> {
        let text = String::from_utf8_lossy(bytes);
        let mut start = Vec::new();
        let mut glines = String::new();
        let mut dlines: Vec<String> = Vec::new();
        let mut plines: Vec<(String, u32)> = Vec::new();
        let mut saw_t = false;
        for (n, raw) in text.split('\n').enumerate() {
            let line = raw.trim_end_matches(['\r', '\x1a']);
            if line.trim().is_empty() {
                continue;
            }
            let chars: Vec<char> = line.chars().collect();
            if chars.len() < 73 {
                return Err(FmtError::Parse(format!(
                    "line {}: {} columns; fixed-format IGES lines have the section letter in column 73",
                    n + 1,
                    chars.len()
                )));
            }
            let data: String = chars[..72].iter().collect();
            match chars[72] {
                'S' => start.push(data.trim_end().to_string()),
                'G' => glines.push_str(&data),
                'D' => dlines.push(data),
                'P' => {
                    let body: String = chars[..64.min(chars.len())].iter().collect();
                    let back: String = chars[64..72].iter().collect();
                    plines.push((body, tok_int(&back).unwrap_or(0).max(0) as u32));
                }
                'T' => saw_t = true,
                'C' => {
                    return Err(FmtError::Unsupported(
                        "compressed ASCII IGES (C section); decompress it first".into(),
                    ));
                }
                'B' => return Err(FmtError::Unsupported("binary IGES".into())),
                c => {
                    return Err(FmtError::Parse(format!(
                        "line {}: unknown section letter {c:?} in column 73",
                        n + 1
                    )));
                }
            }
        }
        if dlines.is_empty() && glines.is_empty() {
            return Err(FmtError::Parse(
                "no Global or Directory section: not an IGES file".into(),
            ));
        }
        let _ = saw_t;
        // Delimiters: field 1 and 2 are `1H<c>` or empty (defaults `,` and `;`).
        let g = glines.trim_start();
        let (mut pd, mut rd) = (',', ';');
        let gc: Vec<char> = g.chars().collect();
        let mut i = 0;
        if gc.len() >= 3 && gc[0] == '1' && (gc[1] == 'H' || gc[1] == 'h') {
            pd = gc[2];
            i = 3;
        }
        if gc.get(i) == Some(&pd) {
            i += 1;
        }
        if gc.len() >= i + 3 && gc[i] == '1' && (gc[i + 1] == 'H' || gc[i + 1] == 'h') {
            rd = gc[i + 2];
        }
        let global = tokenize(g, pd, rd);

        if !dlines.len().is_multiple_of(2) {
            return Err(FmtError::Parse(format!(
                "Directory section has {} lines (must be even)",
                dlines.len()
            )));
        }
        let mut entities = Vec::with_capacity(dlines.len() / 2);
        let mut by_de = HashMap::with_capacity(dlines.len() / 2);
        for (k, pair) in dlines.chunks(2).enumerate() {
            let (d1, d2) = (&pair[0], &pair[1]);
            let de = (2 * k + 1) as u32;
            let etype = field_int(d1, 0) as i32;
            let pptr = field_int(d1, 1);
            let pcount = field_int(d2, 3);
            let st = field(d1, 8);
            let st = format!("{st:0>8}");
            let sd = |a: usize| {
                st.get(a..a + 2)
                    .and_then(|s| s.trim().parse::<u8>().ok())
                    .unwrap_or(0)
            };
            let mut params = Vec::new();
            if pptr > 0 && pcount > 0 {
                let a = (pptr - 1) as usize;
                let b = (a + pcount as usize).min(plines.len());
                if a < plines.len() {
                    let mut s = String::new();
                    for (body, _) in &plines[a..b] {
                        s.push_str(body);
                    }
                    let mut toks = tokenize(&s, pd, rd);
                    if !toks.is_empty() {
                        toks.remove(0);
                    }
                    params = toks;
                }
            }
            by_de.insert(de, entities.len());
            entities.push(Entity {
                de,
                etype,
                structure: field_int(d1, 2),
                font: field_int(d1, 3),
                level: field_int(d1, 4),
                view: field_int(d1, 5),
                transform: field_int(d1, 6),
                label_assoc: field_int(d1, 7),
                status: [sd(0), sd(2), sd(4), sd(6)],
                weight: field_int(d2, 1),
                color: field_int(d2, 2),
                form: field_int(d2, 4),
                label: field(d2, 7).to_string(),
                subscript: field_int(d2, 8),
                params,
                d1: d1.clone(),
                d2: d2.clone(),
            });
        }
        Ok(Self {
            start,
            global,
            pd,
            rd,
            entities,
            by_de,
        })
    }

    /// Entity by DE pointer (sign ignored).
    pub fn get(&self, de: i64) -> Option<&Entity> {
        let de = u32::try_from(de.unsigned_abs()).ok()?;
        self.by_de.get(&de).map(|&i| &self.entities[i])
    }

    pub fn gfield(&self, n: usize) -> &str {
        self.global.get(n - 1).map(String::as_str).unwrap_or("")
    }
    pub fn gstr(&self, n: usize) -> String {
        tok_str(self.gfield(n))
    }
    pub fn greal(&self, n: usize) -> Option<f64> {
        tok_real(self.gfield(n))
    }
    pub fn gint(&self, n: usize) -> Option<i64> {
        tok_int(self.gfield(n))
    }
    pub fn set_gfield(&mut self, n: usize, tok: String) {
        while self.global.len() < n {
            self.global.push(String::new());
        }
        self.global[n - 1] = tok;
    }

    /// Model scale (field 13, default 1).
    pub fn model_scale(&self) -> f64 {
        self.greal(13).filter(|v| *v > 0.0).unwrap_or(1.0)
    }

    /// (units flag, unit name).
    pub fn units(&self) -> (i64, String) {
        let flag = self.gint(14).unwrap_or(1);
        let name = self.gstr(15);
        let name = if name.is_empty() {
            unit_info(flag).map(|u| u.0.to_string()).unwrap_or_default()
        } else {
            name
        };
        (flag, name)
    }

    /// Re-emit the file in fixed 80-column form. Parameter data is rewritten from `params`, so P pointers and line
    /// counts in the Directory are recomputed; other D fields come from the raw lines with edited fields patched.
    pub fn write(&self) -> String {
        let mut out = String::new();
        let push = |out: &mut String, data: &str, sec: char, seq: usize| {
            out.push_str(&format!("{data:<72}{sec}{seq:>7}\n"));
        };
        let start = if self.start.is_empty() {
            vec![String::new()]
        } else {
            self.start.clone()
        };
        for (k, s) in start.iter().enumerate() {
            let s: String = s.chars().take(72).collect();
            push(&mut out, &s, 'S', k + 1);
        }
        let glines = wrap(&self.global, self.pd, self.rd, 72);
        for (k, s) in glines.iter().enumerate() {
            push(&mut out, s, 'G', k + 1);
        }
        // Parameter section first (to learn pointers), then emit D before P.
        let mut plines: Vec<String> = Vec::new();
        let mut dl = Vec::with_capacity(self.entities.len() * 2);
        for e in &self.entities {
            let mut toks = Vec::with_capacity(e.params.len() + 1);
            toks.push(e.etype.to_string());
            toks.extend(e.params.iter().cloned());
            let lines = wrap(&toks, self.pd, self.rd, 64);
            let ptr = plines.len() + 1;
            for l in &lines {
                plines.push(format!("{l:<64} {:>7}", e.de));
            }
            let mut d1 = format!("{:<72}", e.d1);
            let mut d2 = format!("{:<72}", e.d2);
            set_field(&mut d1, 0, &e.etype.to_string());
            set_field(&mut d1, 1, &ptr.to_string());
            set_field(&mut d1, 4, &e.level.to_string());
            set_field(&mut d1, 6, &e.transform.to_string());
            set_field(&mut d2, 0, &e.etype.to_string());
            set_field(&mut d2, 2, &e.color.to_string());
            set_field(&mut d2, 3, &lines.len().to_string());
            set_field(&mut d2, 4, &e.form.to_string());
            dl.push(d1);
            dl.push(d2);
        }
        for (k, s) in dl.iter().enumerate() {
            push(&mut out, s, 'D', k + 1);
        }
        for (k, s) in plines.iter().enumerate() {
            push(&mut out, s, 'P', k + 1);
        }
        let t = format!(
            "S{:>7}G{:>7}D{:>7}P{:>7}",
            start.len(),
            glines.len(),
            dl.len(),
            plines.len()
        );
        push(&mut out, &t, 'T', 1);
        out
    }
}

/// Right-justify `v` into 8-column field `i` of a 72-column D line.
fn set_field(line: &mut String, i: usize, v: &str) {
    let v = if v == "0" {
        String::new()
    } else {
        v.to_string()
    };
    let cell = format!("{v:>8}");
    let mut chars: Vec<char> = line.chars().collect();
    chars.resize(72.max(chars.len()), ' ');
    for (k, c) in cell.chars().take(8).enumerate() {
        chars[i * 8 + k] = c;
    }
    *line = chars.into_iter().collect();
}

/// Join tokens with `pd`, end with `rd`, and wrap into `width`-column lines. Breaks fall after a delimiter; a token
/// longer than a line (only Hollerith strings) is split across lines, which IGES allows.
fn wrap(toks: &[String], pd: char, rd: char, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    let n = toks.len();
    for (k, t) in toks.iter().enumerate() {
        let piece = format!("{t}{}", if k + 1 == n { rd } else { pd });
        let plen = piece.chars().count();
        if cur.chars().count() + plen > width && !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
        }
        if plen > width {
            for c in piece.chars() {
                if cur.chars().count() == width {
                    lines.push(std::mem::take(&mut cur));
                }
                cur.push(c);
            }
        } else {
            cur.push_str(&piece);
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Entity type → name.
pub fn type_name(t: i32) -> &'static str {
    match t {
        0 => "Null",
        100 => "Circular Arc",
        102 => "Composite Curve",
        104 => "Conic Arc",
        106 => "Copious Data",
        108 => "Plane",
        110 => "Line",
        112 => "Parametric Spline Curve",
        114 => "Parametric Spline Surface",
        116 => "Point",
        118 => "Ruled Surface",
        120 => "Surface of Revolution",
        122 => "Tabulated Cylinder",
        123 => "Direction",
        124 => "Transformation Matrix",
        125 => "Flash",
        126 => "Rational B-Spline Curve",
        128 => "Rational B-Spline Surface",
        130 => "Offset Curve",
        132 => "Connect Point",
        134 => "Node",
        136 => "Finite Element",
        140 => "Offset Surface",
        141 => "Boundary",
        142 => "Curve on a Parametric Surface",
        143 => "Bounded Surface",
        144 => "Trimmed Surface",
        150 => "Block",
        152 => "Right Angular Wedge",
        154 => "Right Circular Cylinder",
        156 => "Right Circular Cone Frustum",
        158 => "Sphere",
        160 => "Torus",
        162 => "Solid of Revolution",
        164 => "Solid of Linear Extrusion",
        168 => "Ellipsoid",
        180 => "Boolean Tree",
        182 => "Selected Component",
        184 => "Solid Assembly",
        186 => "Manifold Solid B-Rep Object",
        190 => "Plane Surface",
        192 => "Right Circular Cylindrical Surface",
        194 => "Right Circular Conical Surface",
        196 => "Spherical Surface",
        198 => "Toroidal Surface",
        202 => "Angular Dimension",
        204 => "Curve Dimension",
        206 => "Diameter Dimension",
        208 => "Flag Note",
        210 => "General Label",
        212 => "General Note",
        213 => "New General Note",
        214 => "Leader (Arrow)",
        216 => "Linear Dimension",
        218 => "Ordinate Dimension",
        220 => "Point Dimension",
        222 => "Radius Dimension",
        228 => "General Symbol",
        230 => "Sectioned Area",
        302 => "Associativity Definition",
        304 => "Line Font Definition",
        306 => "Macro Definition",
        308 => "Subfigure Definition",
        310 => "Text Font Definition",
        312 => "Text Display Template",
        314 => "Color Definition",
        316 => "Units Data",
        320 => "Network Subfigure Definition",
        322 => "Attribute Table Definition",
        402 => "Associativity Instance",
        404 => "Drawing",
        406 => "Property",
        408 => "Singular Subfigure Instance",
        410 => "View",
        412 => "Rectangular Array Subfigure Instance",
        414 => "Circular Array Subfigure Instance",
        416 => "External Reference",
        418 => "Nodal Load/Constraint",
        420 => "Network Subfigure Instance",
        422 => "Attribute Table Instance",
        430 => "Solid Instance",
        502 => "Vertex List",
        504 => "Edge List",
        508 => "Loop",
        510 => "Face",
        514 => "Shell",
        _ => "Unknown",
    }
}

/// Annotation entity types (dimensions, notes, leaders, symbols).
pub fn is_annotation(t: i32) -> bool {
    matches!(t, 202..=230)
}

/// Dimension entity types.
pub fn is_dimension(t: i32) -> bool {
    matches!(t, 202 | 204 | 206 | 216 | 218 | 220 | 222)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_reals() {
        assert_eq!(
            tokenize("1H,,1H;,3Ha,b,1.5D2;junk", ',', ';'),
            vec!["1H,", "1H;", "3Ha,b", "1.5D2"]
        );
        assert_eq!(tok_real("1.5D2"), Some(150.0));
        assert_eq!(tok_str("3Ha,b"), "a,b");
        assert_eq!(fmt_real(150.0), "150.");
        assert_eq!(fmt_real(1e-7), "1.E-7");
        assert_eq!(fmt_real(-2.5), "-2.5");
        assert_eq!(unit_flag("2HMM"), Some(2));
        assert_eq!(unit_flag("inch"), Some(1));
    }
}
