//! SPICE netlist parser: physical lines → logical statements (continuations, comments, `.control` blocks) →
//! elements, subcircuits, models, parameters, includes and analyses, with source spans so edits can rewrite the
//! original text without disturbing its formatting.

use std::collections::{HashMap, HashSet};

/// Text encoding of the source, kept so edits write the file back the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Encoding {
    Utf8,
    Latin1,
    Utf16Le,
}

/// Decode netlist bytes (UTF-8, UTF-16LE as LTspice writes, else Latin-1).
pub(crate) fn decode(bytes: &[u8]) -> (String, Encoding) {
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if b.len() >= 2 && ((b[0] == 0xFF && b[1] == 0xFE) || (b[1] == 0 && b[0] != 0)) {
        let body = if b[0] == 0xFF && b[1] == 0xFE {
            &b[2..]
        } else {
            b
        };
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return (String::from_utf16_lossy(&units), Encoding::Utf16Le);
    }
    match std::str::from_utf8(b) {
        Ok(s) => (s.to_string(), Encoding::Utf8),
        Err(_) => (b.iter().map(|&c| c as char).collect(), Encoding::Latin1),
    }
}

/// Encode text back into `enc`.
pub(crate) fn encode(text: &str, enc: Encoding) -> Result<Vec<u8>, String> {
    match enc {
        Encoding::Utf8 => Ok(text.as_bytes().to_vec()),
        Encoding::Latin1 => text
            .chars()
            .map(|c| {
                u8::try_from(c as u32)
                    .map_err(|_| format!("character {c:?} cannot be written in Latin-1"))
            })
            .collect(),
        Encoding::Utf16Le => Ok(text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()),
    }
}

/// Parse a SPICE number with scale suffix (`1k`, `4.7u`, `10meg`, `2k5`, `3.3V`, `1e-9`). `None` when the text does
/// not start with a number.
pub(crate) fn parse_spice_number(s: &str) -> Option<f64> {
    let s = s.trim();
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let ds = i;
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
        i += 1;
    }
    if i == ds || (i == ds + 1 && b[ds] == b'.') {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }
    let base: f64 = s[..i].parse().ok()?;
    let rest = s[i..].to_ascii_lowercase();
    let (mult, used) = if rest.starts_with("meg") {
        (1e6, 3)
    } else if rest.starts_with("mil") {
        (25.4e-6, 3)
    } else if rest.starts_with('µ') {
        (1e-6, 'µ'.len_utf8())
    } else {
        match rest.as_bytes().first() {
            Some(b'f') => (1e-15, 1),
            Some(b'p') => (1e-12, 1),
            Some(b'n') => (1e-9, 1),
            Some(b'u') => (1e-6, 1),
            Some(b'm') => (1e-3, 1),
            Some(b'k') => (1e3, 1),
            Some(b'g') => (1e9, 1),
            Some(b't') => (1e12, 1),
            _ => (1.0, 0),
        }
    };
    // LTspice "2k5" = 2.5k.
    let tail = &rest[used..];
    if used > 0 && !s[..i].contains(['.', 'e', 'E']) {
        let frac: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !frac.is_empty() {
            let f: f64 = format!("0.{frac}").parse().ok()?;
            return Some((base + f.copysign(base)) * mult);
        }
    }
    Some(base * mult)
}

/// A piece of a physical line contributing to a logical statement.
#[derive(Clone, Debug)]
struct Seg {
    /// Start offset in the logical text.
    logical: usize,
    /// Physical line (0-based).
    line: usize,
    /// Byte column in the physical line where this segment starts.
    col: usize,
    len: usize,
}

/// One logical statement (a line plus its `+` continuations, comments removed).
#[derive(Clone, Debug)]
pub(crate) struct Stmt {
    pub text: String,
    segs: Vec<Seg>,
    /// 1-based first physical line.
    pub line: usize,
}

impl Stmt {
    /// Physical (line, col range) for a logical byte range, when it sits on one physical line.
    pub fn phys(&self, start: usize, end: usize) -> Option<(usize, usize, usize)> {
        let seg = self
            .segs
            .iter()
            .find(|s| start >= s.logical && start <= s.logical + s.len)?;
        if end > seg.logical + seg.len {
            return None;
        }
        Some((
            seg.line,
            seg.col + (start - seg.logical),
            seg.col + (end - seg.logical),
        ))
    }
}

/// A token of a statement; `key` is set for `key=value` (merged across spaces around `=`).
#[derive(Clone, Debug)]
pub(crate) struct Tok {
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub key: Option<String>,
    /// Value part of `key=value` (logical range).
    pub vstart: usize,
}

impl Tok {
    pub fn value(&self) -> &str {
        if self.key.is_some() {
            let off = self.vstart - self.start;
            self.text.get(off..).unwrap_or("")
        } else {
            &self.text
        }
    }
}

fn raw_tokens(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let start = i;
        let mut depth: i32 = 0;
        let mut quote: Option<u8> = None;
        while i < b.len() {
            let c = b[i];
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                }
            } else if c == b'\'' || c == b'"' {
                quote = Some(c);
            } else if c == b'(' || c == b'{' {
                depth += 1;
            } else if c == b')' || c == b'}' {
                depth -= 1;
            } else if depth <= 0 && (c.is_ascii_whitespace() || c == b',') {
                break;
            }
            i += 1;
        }
        out.push((start, i));
    }
    out
}

/// Tokenise a statement, merging `k = v`, `k= v`, `k =v` into one keyed token.
pub(crate) fn tokens(s: &str) -> Vec<Tok> {
    let raw = raw_tokens(s);
    let mut out: Vec<Tok> = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let (a, b) = raw[i];
        let t = &s[a..b];
        let eq_inside = t.find('=').filter(|&p| {
            p > 0 && !t.starts_with(['(', '{', '\'', '"']) && !t[..p].contains(['(', '{'])
        });
        // `key = value` / `key =value` / `key= value`
        let next_is_eq = raw
            .get(i + 1)
            .map(|&(x, y)| s[x..y].starts_with('='))
            .unwrap_or(false);
        if eq_inside.is_none() && next_is_eq && !t.starts_with(['(', '{', '\'', '"']) {
            let (x, y) = raw[i + 1];
            let nt = &s[x..y];
            if nt == "=" {
                if let Some(&(vx, vy)) = raw.get(i + 2) {
                    out.push(Tok {
                        text: s[a..vy].to_string(),
                        start: a,
                        end: vy,
                        key: Some(t.to_string()),
                        vstart: vx,
                    });
                    i += 3;
                    continue;
                }
            } else {
                out.push(Tok {
                    text: s[a..y].to_string(),
                    start: a,
                    end: y,
                    key: Some(t.to_string()),
                    vstart: x + 1,
                });
                i += 2;
                continue;
            }
        }
        if let Some(p) = eq_inside {
            if p + 1 == t.len()
                && let Some(&(vx, vy)) = raw.get(i + 1)
            {
                out.push(Tok {
                    text: s[a..vy].to_string(),
                    start: a,
                    end: vy,
                    key: Some(t[..p].to_string()),
                    vstart: vx,
                });
                i += 2;
                continue;
            }
            out.push(Tok {
                text: t.to_string(),
                start: a,
                end: b,
                key: Some(t[..p].to_string()),
                vstart: a + p + 1,
            });
            i += 1;
            continue;
        }
        out.push(Tok {
            text: t.to_string(),
            start: a,
            end: b,
            key: None,
            vstart: a,
        });
        i += 1;
    }
    out
}

/// Cut an inline comment (`;` LTspice, ` $ ` ngspice/HSPICE, `//`) outside quotes/braces; returns the kept length.
fn comment_cut(line: &str) -> usize {
    let b = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    for i in 0..b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            b'\'' | b'"' => quote = Some(c),
            b'{' => depth += 1,
            b'}' => depth -= 1,
            b';' if depth <= 0 => return i,
            b'$' if depth <= 0 && (i == 0 || b[i - 1].is_ascii_whitespace()) => return i,
            b'/' if depth <= 0
                && b.get(i + 1) == Some(&b'/')
                && (i == 0 || b[i - 1].is_ascii_whitespace()) =>
            {
                return i;
            }
            _ => {}
        }
    }
    b.len()
}

/// Split source into logical statements. The first line is the title (SPICE convention) unless it is a dot
/// command. Lines inside `.control … .endc` are skipped and counted.
pub(crate) fn statements(lines: &[&str]) -> (Option<String>, Vec<Stmt>, usize) {
    let mut out: Vec<Stmt> = Vec::new();
    let mut title = None;
    let mut control_blocks = 0;
    let mut in_control = false;
    for (li, raw) in lines.iter().enumerate() {
        let line = raw.trim_end_matches(['\r', '\n']);
        if li == 0 {
            let t = line.trim();
            if !t.starts_with('.') {
                title = Some(t.trim_start_matches('*').trim().to_string());
                continue;
            }
        }
        let trimmed = line.trim_start();
        let lead = line.len() - trimmed.len();
        if in_control {
            if trimmed.to_ascii_lowercase().starts_with(".endc") {
                in_control = false;
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('*') || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.to_ascii_lowercase().starts_with(".control") {
            in_control = true;
            control_blocks += 1;
            continue;
        }
        let cut = comment_cut(line);
        let body = &line[..cut];
        if trimmed.starts_with('+') {
            let col = lead + 1;
            let piece = &body[col.min(body.len())..];
            if let Some(st) = out.last_mut() {
                st.text.push(' ');
                let logical = st.text.len();
                st.text.push_str(piece);
                st.segs.push(Seg {
                    logical,
                    line: li,
                    col,
                    len: piece.len(),
                });
            }
            continue;
        }
        let piece = &body[lead.min(body.len())..];
        if piece.trim().is_empty() {
            continue;
        }
        out.push(Stmt {
            text: piece.to_string(),
            segs: vec![Seg {
                logical: 0,
                line: li,
                col: lead,
                len: piece.len(),
            }],
            line: li + 1,
        });
    }
    (title, out, control_blocks)
}

/// Electrical element of a netlist.
#[derive(Clone, Debug)]
pub(crate) struct Element {
    pub name: String,
    /// Uppercase type letter (`R`, `M`, `X`, …) or `?` for dialect-specific symbols.
    pub kind: char,
    pub scope: Option<String>,
    pub line: usize,
    pub stmt: usize,
    pub nodes: Vec<String>,
    pub node_spans: Vec<(usize, usize)>,
    pub model: Option<String>,
    pub model_span: Option<(usize, usize)>,
    pub value: Option<String>,
    pub value_span: Option<(usize, usize)>,
    /// Referenced element names (controlling V source of F/H/W, inductors of K).
    pub refs: Vec<String>,
    pub params: Vec<(String, String)>,
    pub param_spans: Vec<(usize, usize)>,
}

#[derive(Clone, Debug)]
pub(crate) struct Subckt {
    pub name: String,
    pub ports: Vec<String>,
    pub port_spans: Vec<(usize, usize)>,
    pub params: Vec<(String, String)>,
    pub line: usize,
    pub end_line: Option<usize>,
    pub stmt: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct Model {
    pub name: String,
    pub mtype: String,
    pub params: String,
    pub scope: Option<String>,
    pub line: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct Param {
    pub name: String,
    pub expr: String,
    pub scope: Option<String>,
    pub line: usize,
    pub stmt: usize,
    pub span: (usize, usize),
}

#[derive(Clone, Debug)]
pub(crate) struct Include {
    pub kind: String,
    pub path: String,
    pub section: Option<String>,
    pub line: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct Directive {
    pub name: String,
    pub args: String,
    pub line: usize,
}

/// A parsed netlist.
#[derive(Clone, Debug, Default)]
pub(crate) struct Netlist {
    pub title: Option<String>,
    pub stmts: Vec<Stmt>,
    pub elements: Vec<Element>,
    pub subckts: Vec<Subckt>,
    pub models: Vec<Model>,
    pub params: Vec<Param>,
    pub includes: Vec<Include>,
    pub analyses: Vec<Directive>,
    pub other_directives: Vec<Directive>,
    pub globals: Vec<String>,
    pub control_blocks: usize,
    pub warnings: Vec<String>,
}

const ANALYSES: &[&str] = &[
    ".tran", ".ac", ".dc", ".op", ".noise", ".tf", ".pz", ".sens", ".disto", ".four", ".sp",
    ".step", ".meas", ".measure", ".fft", ".net", ".pss", ".hb",
];

/// Canonical node key: case-insensitive, `gnd` is node 0.
pub(crate) fn canon(node: &str) -> String {
    let l = node.to_ascii_lowercase();
    if l == "gnd" || l == "gnd!" || l == "0" {
        "0".into()
    } else {
        l
    }
}

/// A plain number (`1.5`, `10k`, `3.3V`, `1e-9`), not a model name like `2N2222` (letters followed by digits).
fn is_numeric(t: &str) -> bool {
    let b = t.as_bytes();
    let alpha_digit = b.windows(2).any(|w| {
        w[0].is_ascii_alphabetic() && !matches!(w[0], b'e' | b'E') && w[1].is_ascii_digit()
    });
    !alpha_digit && parse_spice_number(t).is_some()
}

fn unquote(s: &str) -> String {
    s.trim_matches(['"', '\'']).to_string()
}

/// Parse netlist text.
pub(crate) fn parse(text: &str) -> Netlist {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let (title, stmts, control_blocks) = statements(&lines);
    let mut nl = Netlist {
        title,
        control_blocks,
        ..Default::default()
    };

    // Pass 1: names of models and subcircuits (for resolving the model position of Q/M/… lines).
    let mut known: HashSet<String> = HashSet::new();
    let mut subckt_names: HashSet<String> = HashSet::new();
    let has_endl = stmts
        .iter()
        .any(|s| s.text.to_ascii_lowercase().starts_with(".endl"));
    for s in &stmts {
        let toks = tokens(&s.text);
        let Some(first) = toks.first() else { continue };
        let d = first.text.to_ascii_lowercase();
        if (d == ".model" || d == ".subckt" || d == ".macro") && toks.len() > 1 {
            known.insert(toks[1].text.to_ascii_lowercase());
            if d != ".model" {
                subckt_names.insert(toks[1].text.to_ascii_lowercase());
            }
        }
    }

    let mut scope: Vec<String> = Vec::new();
    for (si, s) in stmts.iter().enumerate() {
        let toks = tokens(&s.text);
        let Some(first) = toks.first() else { continue };
        let cur = scope.last().cloned();
        if first.text.starts_with('.') {
            let d = first.text.to_ascii_lowercase();
            let rest_text = s.text[first.end..].trim().to_string();
            match d.as_str() {
                ".subckt" | ".macro" => {
                    let Some(name) = toks.get(1) else {
                        nl.warnings
                            .push(format!("line {}: .subckt without a name", s.line));
                        continue;
                    };
                    let mut ports = Vec::new();
                    let mut port_spans = Vec::new();
                    let mut params = Vec::new();
                    let mut in_params = false;
                    for t in &toks[2..] {
                        if t.text.eq_ignore_ascii_case("params:") {
                            in_params = true;
                            continue;
                        }
                        if let Some(k) = &t.key {
                            params
                                .push((k.trim_end_matches(':').to_string(), t.value().to_string()));
                        } else if !in_params {
                            ports.push(t.text.clone());
                            port_spans.push((t.start, t.end));
                        }
                    }
                    nl.subckts.push(Subckt {
                        name: name.text.clone(),
                        ports,
                        port_spans,
                        params,
                        line: s.line,
                        end_line: None,
                        stmt: si,
                    });
                    scope.push(name.text.clone());
                }
                ".ends" | ".eom" => {
                    if let Some(name) = scope.pop() {
                        if let Some(sc) = nl.subckts.iter_mut().rev().find(|x| x.name == name) {
                            sc.end_line = Some(s.line);
                        }
                    } else {
                        nl.warnings
                            .push(format!("line {}: .ends without .subckt", s.line));
                    }
                }
                ".model" => {
                    if toks.len() < 3 {
                        nl.warnings
                            .push(format!("line {}: incomplete .model", s.line));
                        continue;
                    }
                    let t2 = &toks[2].text;
                    let (mtype, inline) = match t2.find('(') {
                        Some(p) => (t2[..p].to_string(), t2[p..].to_string()),
                        None => (t2.clone(), String::new()),
                    };
                    let tail = s.text[toks[2].end..].trim();
                    let params = format!("{inline} {tail}").trim().to_string();
                    nl.models.push(Model {
                        name: toks[1].text.clone(),
                        mtype,
                        params,
                        scope: cur,
                        line: s.line,
                    });
                }
                ".param" | ".parameter" | ".parameters" | ".csparam" => {
                    for t in &toks[1..] {
                        if let Some(k) = &t.key {
                            nl.params.push(Param {
                                name: k.clone(),
                                expr: t.value().to_string(),
                                scope: cur.clone(),
                                line: s.line,
                                stmt: si,
                                span: (t.vstart, t.end),
                            });
                        }
                    }
                }
                ".include" | ".inc" | ".lib" | ".hdl" => {
                    let path = toks.get(1).map(|t| unquote(&t.text)).unwrap_or_default();
                    let section = toks.get(2).map(|t| unquote(&t.text));
                    if d == ".lib" && section.is_none() && has_endl {
                        // `.lib name` opening a section inside a library file.
                        nl.other_directives.push(Directive {
                            name: d,
                            args: rest_text,
                            line: s.line,
                        });
                    } else {
                        nl.includes.push(Include {
                            kind: d.trim_start_matches('.').into(),
                            path,
                            section,
                            line: s.line,
                        });
                    }
                }
                ".global" => nl.globals.extend(toks[1..].iter().map(|t| t.text.clone())),
                ".title" => nl.title = Some(rest_text),
                ".end" => break,
                _ if ANALYSES.contains(&d.as_str()) => nl.analyses.push(Directive {
                    name: d,
                    args: rest_text,
                    line: s.line,
                }),
                _ => nl.other_directives.push(Directive {
                    name: d,
                    args: rest_text,
                    line: s.line,
                }),
            }
            continue;
        }
        let el = parse_element(&toks, si, s.line, cur, &known, &subckt_names);
        nl.elements.push(el);
    }
    for open in scope {
        nl.warnings
            .push(format!(".subckt {open} has no matching .ends"));
    }
    nl.stmts = stmts;
    nl
}

fn parse_element(
    toks: &[Tok],
    si: usize,
    line: usize,
    scope: Option<String>,
    known: &HashSet<String>,
    subckts: &HashSet<String>,
) -> Element {
    let name = toks[0].text.clone();
    let c = name.chars().next().unwrap_or('?').to_ascii_uppercase();
    let kind = if c.is_ascii_alphabetic() { c } else { '?' };
    let mut el = Element {
        name,
        kind,
        scope,
        line,
        stmt: si,
        nodes: Vec::new(),
        node_spans: Vec::new(),
        model: None,
        model_span: None,
        value: None,
        value_span: None,
        refs: Vec::new(),
        params: Vec::new(),
        param_spans: Vec::new(),
    };
    // Positional tokens stop at `params:`; keyed tokens are parameters.
    let mut pos: Vec<&Tok> = Vec::new();
    let mut stop = false;
    for t in &toks[1..] {
        if t.text.eq_ignore_ascii_case("params:") {
            stop = true;
            continue;
        }
        if let Some(k) = &t.key {
            el.params.push((k.clone(), t.value().to_string()));
            el.param_spans.push((t.vstart, t.end));
        } else if !stop {
            pos.push(t);
        }
    }
    let set_nodes = |el: &mut Element, ts: &[&Tok]| {
        for t in ts {
            el.nodes.push(t.text.clone());
            el.node_spans.push((t.start, t.end));
        }
    };
    let set_model = |el: &mut Element, t: Option<&&Tok>| {
        if let Some(t) = t {
            el.model = Some(t.text.clone());
            el.model_span = Some((t.start, t.end));
        }
    };
    let set_value_rest = |el: &mut Element, ts: &[&Tok]| {
        if let (Some(a), Some(b)) = (ts.first(), ts.last()) {
            el.value = Some(
                ts.iter()
                    .map(|t| t.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            el.value_span = Some((a.start, b.end));
        }
    };
    let n = pos.len();
    // Position of the model among positional tokens, for variable-node devices.
    let model_at = |min: usize, default: usize| -> usize {
        if n <= min {
            return n;
        }
        if let Some(i) = (min..n).find(|&i| known.contains(&pos[i].text.to_ascii_lowercase())) {
            return i;
        }
        (min..n)
            .rev()
            .find(|&i| !is_numeric(&pos[i].text) && !pos[i].text.eq_ignore_ascii_case("off"))
            .unwrap_or(default.min(n - 1))
    };
    match kind {
        'R' | 'C' | 'L' => {
            set_nodes(&mut el, &pos[..n.min(2)]);
            if n > 2 {
                el.value = Some(pos[2].text.clone());
                el.value_span = Some((pos[2].start, pos[2].end));
                if n > 3 && !is_numeric(&pos[3].text) {
                    set_model(&mut el, pos.get(3));
                }
            } else {
                let key = kind.to_string();
                if let Some(i) = el.params.iter().position(|(k, _)| {
                    k.eq_ignore_ascii_case(&key)
                        || k.eq_ignore_ascii_case("value")
                        || k.eq_ignore_ascii_case("q")
                        || k.eq_ignore_ascii_case("flux")
                }) {
                    el.value = Some(el.params[i].1.clone());
                    el.value_span = Some(el.param_spans[i]);
                }
            }
        }
        'D' => {
            set_nodes(&mut el, &pos[..n.min(2)]);
            set_model(&mut el, pos.get(2));
            if n > 3 {
                el.value = Some(pos[3].text.clone());
                el.value_span = Some((pos[3].start, pos[3].end));
            }
        }
        'Q' | 'M' | 'J' | 'Z' => {
            let (min, default) = match kind {
                'Q' => (3, 3),
                'M' => (3, 4),
                _ => (3, 3),
            };
            let m = model_at(min, default);
            set_nodes(&mut el, &pos[..m]);
            set_model(&mut el, pos.get(m));
            if m + 1 < n {
                el.value = Some(pos[m + 1].text.clone());
                el.value_span = Some((pos[m + 1].start, pos[m + 1].end));
            }
        }
        'V' | 'I' | 'B' => {
            set_nodes(&mut el, &pos[..n.min(2)]);
            if n > 2 {
                set_value_rest(&mut el, &pos[2..]);
            } else if let Some(i) = el.params.iter().position(|(k, _)| {
                ["v", "i", "r", "p", "value"].contains(&k.to_ascii_lowercase().as_str())
            }) {
                el.value = Some(format!("{}={}", el.params[i].0, el.params[i].1));
                el.value_span = Some(el.param_spans[i]);
            }
        }
        'E' | 'G' => {
            let poly = pos.get(2).map(|t| {
                let u = t.text.to_ascii_uppercase();
                u.starts_with("POLY")
                    || u.starts_with("VALUE")
                    || u.starts_with("TABLE")
                    || u.starts_with("LAPLACE")
                    || u.starts_with("FREQ")
            });
            if n >= 5 && poly != Some(true) {
                set_nodes(&mut el, &pos[..4]);
                set_value_rest(&mut el, &pos[4..]);
            } else {
                set_nodes(&mut el, &pos[..n.min(2)]);
                if n > 2 {
                    set_value_rest(&mut el, &pos[2..]);
                }
            }
        }
        'F' | 'H' => {
            set_nodes(&mut el, &pos[..n.min(2)]);
            let poly = pos
                .get(2)
                .map(|t| t.text.to_ascii_uppercase().starts_with("POLY"))
                == Some(true);
            if n > 3 && !poly {
                el.refs.push(pos[2].text.clone());
                set_value_rest(&mut el, &pos[3..]);
            } else if n > 2 {
                set_value_rest(&mut el, &pos[2..]);
            }
        }
        'K' => {
            if n >= 2 {
                el.refs = pos[..n - 1].iter().map(|t| t.text.clone()).collect();
                el.value = Some(pos[n - 1].text.clone());
                el.value_span = Some((pos[n - 1].start, pos[n - 1].end));
            }
        }
        'S' => {
            set_nodes(&mut el, &pos[..n.min(4)]);
            set_model(&mut el, pos.get(4));
        }
        'W' => {
            set_nodes(&mut el, &pos[..n.min(2)]);
            if let Some(t) = pos.get(2) {
                el.refs.push(t.text.clone());
            }
            set_model(&mut el, pos.get(3));
        }
        'T' => set_nodes(&mut el, &pos[..n.min(4)]),
        'O' => {
            set_nodes(&mut el, &pos[..n.min(4)]);
            set_model(&mut el, pos.get(4));
        }
        'U' => {
            set_nodes(&mut el, &pos[..n.min(3)]);
            set_model(&mut el, pos.get(3));
        }
        'Y' if n >= 5 => {
            set_nodes(&mut el, &pos[..4]);
            set_model(&mut el, pos.get(4));
        }
        'Y' => {
            set_nodes(&mut el, &pos[..n.min(2)]);
            if n > 2 {
                set_value_rest(&mut el, &pos[2..]);
            }
        }
        'A' => {
            if n >= 1 {
                for t in &pos[..n - 1] {
                    if t.text.starts_with('%') {
                        continue;
                    }
                    let clean = t.text.trim_matches(['[', ']']).trim_start_matches('~');
                    if clean.is_empty() || clean.eq_ignore_ascii_case("null") {
                        continue;
                    }
                    let off = t.text.find(clean).unwrap_or(0);
                    el.nodes.push(clean.to_string());
                    el.node_spans
                        .push((t.start + off, t.start + off + clean.len()));
                }
                set_model(&mut el, pos.last());
            }
        }
        _ => {
            // X, N, P and dialect symbols: nodes then the subcircuit/model name.
            if n >= 1 {
                // A numeric trailing token (rare HSPICE multiplier) is not a model.
                let m = if kind == 'X' {
                    (0..n)
                        .rev()
                        .find(|&i| subckts.contains(&pos[i].text.to_ascii_lowercase()))
                        .unwrap_or(n - 1)
                } else {
                    n - 1
                };
                set_nodes(&mut el, &pos[..m]);
                set_model(&mut el, pos.get(m));
                if m + 1 < n {
                    set_value_rest(&mut el, &pos[m + 1..]);
                }
            }
        }
    }
    el
}

/// Terminal names for an element's nodes.
pub(crate) fn terminal_names(el: &Element, subckt_ports: Option<&[String]>) -> Vec<String> {
    let fixed: &[&str] = match el.kind {
        'R' | 'C' | 'L' | 'V' | 'I' | 'B' | 'F' | 'H' | 'W' => &["p", "n"],
        'D' => &["anode", "cathode"],
        'Q' => &["c", "b", "e", "s", "tj"],
        'M' => &["d", "g", "s", "b"],
        'J' | 'Z' => &["d", "g", "s"],
        'E' | 'G' | 'S' => &["p", "n", "cp", "cn"],
        'T' | 'O' | 'Y' => &["p1", "n1", "p2", "n2"],
        'U' => &["n1", "n2", "ncom"],
        _ => &[],
    };
    (0..el.nodes.len())
        .map(|i| {
            if el.kind == 'X'
                && let Some(p) = subckt_ports.and_then(|p| p.get(i))
            {
                return p.clone();
            }
            fixed
                .get(i)
                .map(|s| s.to_string())
                .unwrap_or_else(|| (i + 1).to_string())
        })
        .collect()
}

/// Human name of an element type letter.
pub(crate) fn kind_name(k: char) -> &'static str {
    match k {
        'R' => "resistor",
        'C' => "capacitor",
        'L' => "inductor",
        'K' => "coupling",
        'D' => "diode",
        'Q' => "bjt",
        'M' => "mosfet",
        'J' => "jfet",
        'Z' => "mesfet",
        'V' => "voltage_source",
        'I' => "current_source",
        'E' => "vcvs",
        'F' => "cccs",
        'G' => "vccs",
        'H' => "ccvs",
        'B' => "behavioral_source",
        'X' => "subckt_instance",
        'S' => "voltage_switch",
        'W' => "current_switch",
        'T' => "transmission_line",
        'O' => "lossy_line",
        'U' => "rc_line",
        'Y' => "txl_or_resonator",
        'A' => "xspice",
        'N' => "osdi_device",
        'P' => "coupled_lines",
        _ => "other",
    }
}

/// One net within a scope (`None` = top level; ground and `.global` nodes are always top level).
#[derive(Clone, Debug)]
pub(crate) struct Net {
    pub scope: Option<String>,
    pub name: String,
    /// (element index, terminal index)
    pub pins: Vec<(usize, usize)>,
    pub is_port: bool,
}

/// Build nets: key (scope, canonical node).
pub(crate) fn nets(nl: &Netlist) -> Vec<Net> {
    let globals: HashSet<String> = nl.globals.iter().map(|g| canon(g)).collect();
    let mut idx: HashMap<(Option<String>, String), usize> = HashMap::new();
    let mut out: Vec<Net> = Vec::new();
    let key_of = |scope: &Option<String>, node: &str| -> (Option<String>, String) {
        let c = canon(node);
        if c == "0" || globals.contains(&c) {
            (None, c)
        } else {
            (scope.clone(), c)
        }
    };
    for sc in &nl.subckts {
        for p in &sc.ports {
            let k = key_of(&Some(sc.name.clone()), p);
            let i = *idx.entry(k.clone()).or_insert_with(|| {
                out.push(Net {
                    scope: k.0.clone(),
                    name: p.clone(),
                    pins: Vec::new(),
                    is_port: false,
                });
                out.len() - 1
            });
            if out[i].scope.is_some() {
                out[i].is_port = true;
            }
        }
    }
    for (ei, el) in nl.elements.iter().enumerate() {
        for (ti, node) in el.nodes.iter().enumerate() {
            let k = key_of(&el.scope, node);
            let i = *idx.entry(k.clone()).or_insert_with(|| {
                out.push(Net {
                    scope: k.0.clone(),
                    name: node.clone(),
                    pins: Vec::new(),
                    is_port: false,
                });
                out.len() - 1
            });
            out[i].pins.push((ei, ti));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(parse_spice_number("10k"), Some(10e3));
        assert_eq!(parse_spice_number("4.7u"), Some(4.7e-6));
        assert_eq!(parse_spice_number("10meg"), Some(10e6));
        assert!((parse_spice_number("2k5").unwrap() - 2500.0).abs() < 1e-9);
        assert_eq!(parse_spice_number("3.3V"), Some(3.3));
        assert_eq!(parse_spice_number("1e-9"), Some(1e-9));
        assert!((parse_spice_number("10µF").unwrap() - 10e-6).abs() < 1e-15);
        assert_eq!(parse_spice_number("abc"), None);
        assert_eq!(parse_spice_number("{rval}"), None);
    }

    #[test]
    fn tokens_merge_keys() {
        let t = tokens("C2 a b c = 10µF tc1 = 40 PULSE(0 1 2) x= {a b}");
        let keys: Vec<_> = t.iter().map(|t| t.key.clone()).collect();
        assert_eq!(t[3].key.as_deref(), Some("c"));
        assert_eq!(t[3].value(), "10µF");
        assert_eq!(t[4].value(), "40");
        assert_eq!(t[5].text, "PULSE(0 1 2)");
        assert_eq!(t[6].value(), "{a b}");
        assert_eq!(keys.len(), 7);
    }
}
