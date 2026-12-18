//! OpenFOAM case directories: polyMesh (ASCII and binary, faceList and faceCompactList), boundary patches, cell
//! zones, vol*Field files per time directory (ASCII/binary, optionally gzip-compressed), and dictionary edits.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Value, json};

use crate::model::{BFace, Block, Field, Loc, Mesh, Poly, Reader, Set, Shape, Sim, Var};

fn perr(msg: impl std::fmt::Display) -> FmtError {
    FmtError::Parse(format!("openfoam: {msg}"))
}

// ---------------------------------------------------------------- tokenizer / dictionary parser

#[derive(Debug, Clone)]
pub enum Item {
    Word(String),
    Num(f64),
    /// Counted or bracketed list: flat numbers, per-element sizes for nested lists, words and named dicts.
    List(List),
    Dict(Dict),
}

#[derive(Debug, Clone, Default)]
pub struct List {
    pub vals: Vec<f64>,
    pub sizes: Vec<u32>,
    pub words: Vec<String>,
    pub dicts: Vec<(String, Dict)>,
}

pub type Dict = Vec<(String, Vec<Item>)>;

pub fn dict_get<'a>(d: &'a Dict, k: &str) -> Option<&'a Vec<Item>> {
    d.iter().find(|(n, _)| n == k).map(|(_, v)| v)
}

fn dict_word(d: &Dict, k: &str) -> Option<String> {
    dict_get(d, k).and_then(|v| match v.first() {
        Some(Item::Word(w)) => Some(w.trim_matches('"').to_string()),
        Some(Item::Num(n)) => Some(fmt_g(*n)),
        _ => None,
    })
}

fn dict_num(d: &Dict, k: &str) -> Option<f64> {
    dict_get(d, k).and_then(|v| match v.first() {
        Some(Item::Num(n)) => Some(*n),
        _ => None,
    })
}

fn dict_sub<'a>(d: &'a Dict, k: &str) -> Option<&'a Dict> {
    dict_get(d, k).and_then(|v| match v.first() {
        Some(Item::Dict(s)) => Some(s),
        _ => None,
    })
}

fn fmt_g(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Element type of a binary list.
#[derive(Clone, Copy)]
struct Bin {
    comps: usize,
    label: bool,
}

struct Lex<'a> {
    b: &'a [u8],
    i: usize,
    binary: bool,
    label64: bool,
    scalar32: bool,
}

fn is_delim(c: u8) -> bool {
    matches!(c, b'(' | b')' | b'{' | b'}' | b';' | b'[' | b']' | b'"') || c.is_ascii_whitespace()
}

fn class_bin(word: &str) -> Option<Bin> {
    let w = word.trim();
    let inner = w
        .strip_prefix("List<")
        .and_then(|r| r.strip_suffix('>'))
        .unwrap_or(w);
    Some(match inner {
        "scalar" | "scalarField" | "scalarList" => Bin {
            comps: 1,
            label: false,
        },
        "vector" | "vectorField" | "vectorList" => Bin {
            comps: 3,
            label: false,
        },
        "symmTensor" | "symmTensorField" => Bin {
            comps: 6,
            label: false,
        },
        "tensor" | "tensorField" => Bin {
            comps: 9,
            label: false,
        },
        "sphericalTensor" | "sphericalTensorField" => Bin {
            comps: 1,
            label: false,
        },
        "label" | "labelList" | "labelField" => Bin {
            comps: 1,
            label: true,
        },
        _ => return None,
    })
}

impl<'a> Lex<'a> {
    fn new(b: &'a [u8]) -> Self {
        Lex {
            b,
            i: 0,
            binary: false,
            label64: false,
            scalar32: false,
        }
    }
    fn skip(&mut self) {
        let b = self.b;
        while self.i < b.len() {
            let c = b[self.i];
            if c.is_ascii_whitespace() {
                self.i += 1;
            } else if c == b'/' && b.get(self.i + 1) == Some(&b'/') {
                while self.i < b.len() && b[self.i] != b'\n' {
                    self.i += 1;
                }
            } else if c == b'/' && b.get(self.i + 1) == Some(&b'*') {
                self.i += 2;
                while self.i + 1 < b.len() && !(b[self.i] == b'*' && b[self.i + 1] == b'/') {
                    self.i += 1;
                }
                self.i = (self.i + 2).min(b.len());
            } else {
                break;
            }
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.skip();
        self.b.get(self.i).copied()
    }
    fn expect(&mut self, c: u8) -> Result<(), FmtError> {
        match self.peek() {
            Some(x) if x == c => {
                self.i += 1;
                Ok(())
            }
            other => Err(perr(format!(
                "expected '{}' at byte {}, found {:?}",
                c as char,
                self.i,
                other.map(|x| x as char)
            ))),
        }
    }
    /// A bare token (word or number text) or quoted string.
    fn token(&mut self) -> Option<String> {
        let c = self.peek()?;
        if c == b'"' {
            let s = self.i;
            self.i += 1;
            while self.i < self.b.len() && self.b[self.i] != b'"' {
                if self.b[self.i] == b'\\' {
                    self.i += 1;
                }
                self.i += 1;
            }
            self.i = (self.i + 1).min(self.b.len());
            return Some(String::from_utf8_lossy(&self.b[s..self.i]).into_owned());
        }
        let s = self.i;
        let mut depth = 0i32;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            // Words such as `List<scalar>` or `div(phi,U)` keep their parentheses.
            if c == b'(' && self.i > s && !self.b[s].is_ascii_digit() && self.b[s] != b'-' {
                depth += 1;
            } else if c == b')' && depth > 0 {
                depth -= 1;
            } else if is_delim(c) {
                break;
            }
            self.i += 1;
        }
        if self.i == s {
            return None;
        }
        Some(String::from_utf8_lossy(&self.b[s..self.i]).into_owned())
    }

    fn read_bin(&mut self, n: usize, bin: Bin) -> Result<Vec<f64>, FmtError> {
        let w = if bin.label {
            if self.label64 { 8 } else { 4 }
        } else if self.scalar32 {
            4
        } else {
            8
        };
        let len = n * bin.comps * w;
        let end = self.i + len;
        if end > self.b.len() {
            return Err(perr(format!(
                "binary list of {n} elements overruns the file"
            )));
        }
        let raw = &self.b[self.i..end];
        let v: Vec<f64> = match (bin.label, w) {
            (true, 4) => raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| i32::from_le_bytes(*c) as f64)
                .collect(),
            (true, _) => raw
                .as_chunks::<8>()
                .0
                .iter()
                .map(|c| i64::from_le_bytes(*c) as f64)
                .collect(),
            (false, 4) => raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c) as f64)
                .collect(),
            (false, _) => raw
                .as_chunks::<8>()
                .0
                .iter()
                .map(|c| f64::from_le_bytes(*c))
                .collect(),
        };
        self.i = end;
        self.expect(b')')?;
        Ok(v)
    }

    /// After the opening '(' of an ASCII list: elements until ')'.
    fn list_body(&mut self, out: &mut List, hint: Option<Bin>) -> Result<(), FmtError> {
        loop {
            match self.peek() {
                None => return Err(perr("unterminated list")),
                Some(b')') => {
                    self.i += 1;
                    return Ok(());
                }
                Some(b'(') => {
                    self.i += 1;
                    let before = out.vals.len();
                    self.tuple(out)?;
                    out.sizes.push((out.vals.len() - before) as u32);
                }
                Some(_) => {
                    let t = self
                        .token()
                        .ok_or_else(|| perr(format!("bad list element at byte {}", self.i)))?;
                    if let Ok(x) = t.parse::<f64>() {
                        // `4(0 1 2 3)` nested counted list, or a plain number.
                        if self.peek() == Some(b'(')
                            && x.fract() == 0.0
                            && hint.is_none_or(|h| h.comps > 1 || !h.label)
                        {
                            self.i += 1;
                            let before = out.vals.len();
                            if self.binary {
                                let v = self.read_bin(
                                    x as usize,
                                    Bin {
                                        comps: 1,
                                        label: true,
                                    },
                                )?;
                                out.vals.extend(v);
                            } else {
                                self.tuple(out)?;
                            }
                            out.sizes.push((out.vals.len() - before) as u32);
                        } else {
                            out.vals.push(x);
                        }
                    } else if self.peek() == Some(b'{') {
                        self.i += 1;
                        let d = self.dict_body()?;
                        out.dicts.push((t, d));
                    } else {
                        out.words.push(t);
                    }
                }
            }
        }
    }

    /// After '(' of an uncounted tuple: numbers (and nested tuples) flattened until ')'.
    fn tuple(&mut self, out: &mut List) -> Result<(), FmtError> {
        loop {
            match self.peek() {
                None => return Err(perr("unterminated tuple")),
                Some(b')') => {
                    self.i += 1;
                    return Ok(());
                }
                Some(b'(') => {
                    self.i += 1;
                    self.tuple(out)?;
                }
                Some(_) => {
                    let t = self.token().ok_or_else(|| perr("bad tuple element"))?;
                    match t.parse::<f64>() {
                        Ok(x) => out.vals.push(x),
                        Err(_) => out.words.push(t),
                    }
                }
            }
        }
    }

    /// A counted list after its count `n`: `n(...)`, binary `n(raw)`, or uniform `n{v}`.
    fn counted(&mut self, n: usize, hint: Option<Bin>) -> Result<List, FmtError> {
        let mut out = List::default();
        match self.peek() {
            Some(b'{') => {
                self.i += 1;
                let mut one = List::default();
                match self.peek() {
                    Some(b'(') => {
                        self.i += 1;
                        self.tuple(&mut one)?;
                    }
                    _ => {
                        let t = self.token().ok_or_else(|| perr("bad uniform list"))?;
                        one.vals.push(
                            t.parse::<f64>()
                                .map_err(|_| perr(format!("uniform list value {t:?}")))?,
                        );
                    }
                }
                self.expect(b'}')?;
                for _ in 0..n {
                    out.vals.extend_from_slice(&one.vals);
                }
            }
            Some(b'(') => {
                self.i += 1;
                match (self.binary, hint) {
                    (true, Some(bin)) => out.vals = self.read_bin(n, bin)?,
                    _ => {
                        out.vals.reserve(n * hint.map_or(1, |h| h.comps));
                        self.list_body(&mut out, hint)?;
                    }
                }
            }
            other => {
                return Err(perr(format!(
                    "expected list after count {n}, found {:?}",
                    other.map(|c| c as char)
                )));
            }
        }
        Ok(out)
    }

    /// Value items of an entry until ';' (or the closing '}' of a malformed entry).
    fn value(&mut self) -> Result<Vec<Item>, FmtError> {
        let mut items = Vec::new();
        let mut hint: Option<Bin> = None;
        loop {
            match self.peek() {
                None => return Ok(items),
                Some(b';') => {
                    self.i += 1;
                    return Ok(items);
                }
                Some(b'}') => return Ok(items),
                Some(b'{') => {
                    self.i += 1;
                    items.push(Item::Dict(self.dict_body()?));
                    // `key { ... }` entries end at the brace; a `;` after it is optional.
                    if self.peek() == Some(b';') {
                        self.i += 1;
                    }
                    return Ok(items);
                }
                Some(b'(') => {
                    self.i += 1;
                    let mut l = List::default();
                    self.list_body(&mut l, None)?;
                    items.push(Item::List(l));
                }
                Some(b'[') => {
                    let s = self.i;
                    while self.i < self.b.len() && self.b[self.i] != b']' {
                        self.i += 1;
                    }
                    self.i = (self.i + 1).min(self.b.len());
                    items.push(Item::Word(
                        String::from_utf8_lossy(&self.b[s..self.i]).into_owned(),
                    ));
                }
                Some(_) => {
                    let t = self
                        .token()
                        .ok_or_else(|| perr(format!("unexpected byte at {}", self.i)))?;
                    if let Some(b) = class_bin(&t) {
                        hint = Some(b);
                    }
                    match t.parse::<f64>() {
                        Ok(x)
                            if x.fract() == 0.0
                                && x >= 0.0
                                && matches!(self.peek(), Some(b'(') | Some(b'{')) =>
                        {
                            items.push(Item::List(self.counted(x as usize, hint)?));
                        }
                        Ok(x) => items.push(Item::Num(x)),
                        Err(_) => items.push(Item::Word(t)),
                    }
                }
            }
        }
    }

    /// Entries until '}' (consumed) or EOF.
    fn dict_body(&mut self) -> Result<Dict, FmtError> {
        let mut d = Dict::new();
        loop {
            match self.peek() {
                None => return Ok(d),
                Some(b'}') => {
                    self.i += 1;
                    return Ok(d);
                }
                Some(b';') => self.i += 1,
                Some(_) => {
                    let k = self
                        .token()
                        .ok_or_else(|| perr(format!("bad key at byte {}", self.i)))?;
                    if k.starts_with('#') {
                        // Directive: rest of the line.
                        let s = self.i;
                        while self.i < self.b.len() && self.b[self.i] != b'\n' {
                            self.i += 1;
                        }
                        let rest = String::from_utf8_lossy(&self.b[s..self.i])
                            .trim()
                            .to_string();
                        d.push((k, vec![Item::Word(rest)]));
                        continue;
                    }
                    let v = self.value()?;
                    d.push((k, v));
                }
            }
        }
    }
}

/// A parsed OpenFOAM file: header, top-level dictionary and top-level lists (polyMesh files).
pub struct FoamFile {
    pub header: Dict,
    pub body: Dict,
    pub lists: Vec<List>,
}

impl FoamFile {
    pub fn class(&self) -> String {
        dict_word(&self.header, "class").unwrap_or_default()
    }
}

/// Read a file, transparently gunzipping `.gz` (or `name` with a `name.gz` sibling).
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, FmtError> {
    let gz = if path.exists() {
        None
    } else {
        Some(PathBuf::from(format!("{}.gz", path.display())))
    };
    let p = gz.as_deref().unwrap_or(path);
    let raw = std::fs::read(p).map_err(|e| {
        FmtError::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", p.display()),
        ))
    })?;
    if raw.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::MultiGzDecoder::new(&raw[..]).read_to_end(&mut out)?;
        return Ok(out);
    }
    Ok(raw)
}

pub fn parse(bytes: &[u8]) -> Result<FoamFile, FmtError> {
    let mut lx = Lex::new(bytes);
    let mut header = Dict::new();
    let mut body = Dict::new();
    let mut lists = Vec::new();
    // Header.
    if lx.peek().is_some() {
        let save = lx.i;
        if lx.token().as_deref() == Some("FoamFile") {
            lx.expect(b'{')?;
            header = lx.dict_body()?;
        } else {
            lx.i = save;
        }
    }
    let format = dict_word(&header, "format").unwrap_or_else(|| "ascii".into());
    lx.binary = format == "binary";
    if let Some(arch) = dict_word(&header, "arch") {
        lx.label64 = arch.contains("label=64");
        lx.scalar32 = arch.contains("scalar=32");
    }
    let class = dict_word(&header, "class").unwrap_or_default();
    let top_hint = match class.as_str() {
        "faceCompactList" | "labelList" | "cellList" => Some(Bin {
            comps: 1,
            label: true,
        }),
        "faceList" => None,
        c => class_bin(c),
    };
    while let Some(c) = lx.peek() {
        if c.is_ascii_digit() {
            let t = lx.token().unwrap_or_default();
            let n: usize = t
                .parse()
                .map_err(|_| perr(format!("bad list count {t:?}")))?;
            lists.push(lx.counted(n, top_hint)?);
            continue;
        }
        if c == b';' {
            lx.i += 1;
            continue;
        }
        if c == b'}' {
            lx.i += 1;
            continue;
        }
        let k = lx
            .token()
            .ok_or_else(|| perr(format!("unexpected byte {:?} at {}", c as char, lx.i)))?;
        if k.starts_with('#') {
            let s = lx.i;
            while lx.i < lx.b.len() && lx.b[lx.i] != b'\n' {
                lx.i += 1;
            }
            body.push((
                k,
                vec![Item::Word(
                    String::from_utf8_lossy(&lx.b[s..lx.i]).trim().to_string(),
                )],
            ));
            continue;
        }
        let v = lx.value()?;
        body.push((k, v));
    }
    Ok(FoamFile {
        header,
        body,
        lists,
    })
}

/// Only the header (cheap: first 4 KiB).
fn header_class(path: &Path) -> Option<(String, String)> {
    let bytes = if path.extension().is_some_and(|e| e == "gz") {
        read_bytes(path).ok()?
    } else {
        let mut f = std::fs::File::open(path).ok()?;
        let mut buf = vec![0u8; 4096];
        let n = f.read(&mut buf).ok()?;
        buf.truncate(n);
        buf
    };
    let s = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned();
    let start = s.find("FoamFile")?;
    let end = s[start..].find('}')? + start + 1;
    let mut lx = Lex::new(&s.as_bytes()[start..end]);
    lx.token()?;
    lx.expect(b'{').ok()?;
    let h = lx.dict_body().ok()?;
    Some((
        dict_word(&h, "class").unwrap_or_default(),
        dict_word(&h, "object").unwrap_or_default(),
    ))
}

// ---------------------------------------------------------------- case

/// Case root for a path: the directory itself, a `.foam` file's directory, or the nearest ancestor holding
/// `system/controlDict` or `constant/polyMesh`.
pub fn case_root(path: &Path) -> Option<PathBuf> {
    let is_case =
        |d: &Path| d.join("system/controlDict").is_file() || d.join("constant/polyMesh").is_dir();
    let start = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    let mut d = Some(start.as_path());
    while let Some(p) = d {
        if is_case(p) {
            return Some(p.to_path_buf());
        }
        d = p.parent();
    }
    None
}

fn ncomp_of(class: &str) -> Option<usize> {
    let c = class.trim_start_matches("vol");
    Some(match c {
        "ScalarField" => 1,
        "VectorField" => 3,
        "SymmTensorField" => 6,
        "TensorField" => 9,
        "SphericalTensorField" => 1,
        _ => return None,
    })
}

fn time_dirs(root: &Path) -> Vec<(f64, String)> {
    let mut v: Vec<(f64, String)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.parse::<f64>()
                .ok()
                .filter(|t| t.is_finite())
                .map(|t| (t, n))
        })
        .collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v
}

fn labels(l: &List) -> Vec<u32> {
    l.vals.iter().map(|&x| x as u32).collect()
}

fn mesh_file(dir: &Path, name: &str) -> Result<FoamFile, FmtError> {
    let p = dir.join(name);
    parse(&read_bytes(&p)?).map_err(|e| perr(format!("{}: {e}", p.display())))
}

pub struct FoamReader {
    root: PathBuf,
    /// Per var: the per-step file names.
    dirs: Vec<String>,
    /// Patch name → set index.
    patch_idx: HashMap<String, u32>,
    ncells: usize,
}

pub fn open(path: &Path, ctx: &Ctx) -> Result<Sim, FmtError> {
    let root = case_root(path).ok_or_else(|| {
        FmtError::Parse(format!(
            "{}: not inside an OpenFOAM case (no system/controlDict or constant/polyMesh found)",
            path.display()
        ))
    })?;
    let pm = root.join("constant/polyMesh");
    if !pm.join("faces").exists() && !pm.join("faces.gz").exists() {
        let procs = std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("processor"))
            .count();
        return Err(FmtError::Unsupported(if procs > 0 {
            format!(
                "decomposed case ({procs} processor directories, no constant/polyMesh): run reconstructPar, or open processorN/ as its own case"
            )
        } else {
            "no constant/polyMesh/faces: run blockMesh/snappyHexMesh first".into()
        }));
    }
    let points_f = mesh_file(&pm, "points")?;
    let pts = points_f
        .lists
        .first()
        .ok_or_else(|| perr("points: no list"))?;
    let points: Vec<[f64; 3]> = pts.vals.as_chunks::<3>().0.to_vec();
    ctx.check_deadline()?;
    let faces_f = mesh_file(&pm, "faces")?;
    let (face_off, face_nodes): (Vec<usize>, Vec<u32>) = if faces_f.class() == "faceCompactList"
        || faces_f.lists.len() >= 2 && faces_f.lists[0].sizes.is_empty()
    {
        let offs: Vec<usize> = faces_f.lists[0].vals.iter().map(|&x| x as usize).collect();
        let flat = faces_f.lists.get(1).map(labels).unwrap_or_default();
        (offs, flat)
    } else {
        let l = faces_f
            .lists
            .first()
            .ok_or_else(|| perr("faces: no list"))?;
        let mut offs = Vec::with_capacity(l.sizes.len() + 1);
        offs.push(0);
        let mut acc = 0;
        for &s in &l.sizes {
            acc += s as usize;
            offs.push(acc);
        }
        (offs, labels(l))
    };
    drop(faces_f);
    let nfaces = face_off.len().saturating_sub(1);
    ctx.check_deadline()?;
    let owner_f = mesh_file(&pm, "owner")?;
    let owner = owner_f.lists.first().map(labels).unwrap_or_default();
    let note = dict_word(&owner_f.header, "note").unwrap_or_default();
    let neighbour = mesh_file(&pm, "neighbour")?
        .lists
        .first()
        .map(labels)
        .unwrap_or_default();
    let ninternal = neighbour.len();
    let ncells = owner
        .iter()
        .chain(neighbour.iter())
        .copied()
        .max()
        .map_or(0, |m| m as usize + 1);
    if owner.len() < nfaces {
        return Err(perr(format!(
            "owner has {} entries for {nfaces} faces",
            owner.len()
        )));
    }
    let boundary_f = mesh_file(&pm, "boundary")?;
    let patches: Vec<(String, Dict)> = boundary_f
        .lists
        .first()
        .map(|l| l.dicts.clone())
        .unwrap_or_default();

    // Cells → faces.
    let mut cell_faces: HashMap<u32, Vec<u32>> = HashMap::with_capacity(ncells);
    for (f, &o) in owner.iter().enumerate().take(nfaces) {
        cell_faces.entry(o).or_default().push(f as u32);
        if f < ninternal {
            cell_faces.entry(neighbour[f]).or_default().push(f as u32);
        }
    }
    ctx.check_deadline()?;
    let mut mesh = Mesh {
        points,
        dim: 3,
        ..Default::default()
    };
    let mut tmp: Vec<u32> = Vec::new();
    for c in 0..ncells {
        if c % 65536 == 0 {
            ctx.check_deadline()?;
        }
        tmp.clear();
        if let Some(fs) = cell_faces.get(&(c as u32)) {
            for &f in fs {
                tmp.extend_from_slice(&face_nodes[face_off[f as usize]..face_off[f as usize + 1]]);
            }
        }
        tmp.sort_unstable();
        tmp.dedup();
        mesh.push_cell(Shape::Polyhedron, &tmp);
    }
    if mesh.offs.is_empty() {
        mesh.offs.push(0);
    }
    mesh.blocks.push(Block {
        name: "internalMesh".into(),
        id: 0,
        etype: "polyhedra".into(),
        start: 0,
        end: ncells,
        zone: String::new(),
    });

    // Patches → sets + boundary faces.
    let mut boundary = Vec::new();
    let mut patch_idx = HashMap::new();
    for (name, d) in &patches {
        let n = dict_num(d, "nFaces").unwrap_or(0.0) as usize;
        let start = dict_num(d, "startFace").unwrap_or(0.0) as usize;
        let k0 = boundary.len();
        let si = mesh.sets.len() as u32;
        let mut nodes = Vec::new();
        let mut cells = Vec::new();
        for f in start..(start + n).min(nfaces) {
            let fnodes = face_nodes[face_off[f]..face_off[f + 1]].to_vec();
            nodes.extend_from_slice(&fnodes);
            cells.push(owner[f]);
            boundary.push(BFace {
                nodes: fnodes,
                cell: owner[f],
                patch: si,
            });
        }
        nodes.sort_unstable();
        nodes.dedup();
        patch_idx.insert(name.clone(), si);
        mesh.sets.push(Set {
            name: name.clone(),
            kind: "patch".into(),
            id: si as i64,
            nodes,
            cells,
            faces: n,
            stype: dict_word(d, "type").unwrap_or_default(),
            boundary_range: Some((k0, boundary.len())),
            face_list: Vec::new(),
        });
    }
    mesh.boundary = Some(boundary);
    // Cell zones.
    if pm.join("cellZones").exists()
        && let Ok(cz) = mesh_file(&pm, "cellZones")
    {
        for (name, d) in cz
            .lists
            .first()
            .map(|l| l.dicts.clone())
            .unwrap_or_default()
        {
            let cells: Vec<u32> = dict_get(&d, "cellLabels")
                .and_then(|v| {
                    v.iter().find_map(|i| {
                        if let Item::List(l) = i {
                            Some(labels(l))
                        } else {
                            None
                        }
                    })
                })
                .unwrap_or_default();
            let mut nodes: Vec<u32> = cells
                .iter()
                .filter(|&&c| (c as usize) < ncells)
                .flat_map(|&c| mesh.cell(c as usize).to_vec())
                .collect();
            nodes.sort_unstable();
            nodes.dedup();
            mesh.sets.push(Set {
                name,
                kind: "cell_zone".into(),
                id: mesh.sets.len() as i64,
                nodes,
                cells,
                ..Default::default()
            });
        }
    }
    mesh.poly = Some(Poly {
        cell_faces,
        face_off,
        face_nodes,
    });

    // Time directories and fields.
    let tdirs = time_dirs(&root);
    let mut vars: Vec<Var> = Vec::new();
    let mut other_fields: Vec<Value> = Vec::new();
    let mut moving = Vec::new();
    for (si, (_, dname)) in tdirs.iter().enumerate() {
        ctx.check_deadline()?;
        let dir = root.join(dname);
        if dir.join("polyMesh").is_dir() {
            moving.push(dname.clone());
        }
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        entries.sort();
        for p in entries {
            let fname = p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let name = fname.strip_suffix(".gz").unwrap_or(&fname).to_string();
            if name.starts_with('.') || name.ends_with(".orig") || name.ends_with('~') {
                continue;
            }
            let Some((class, _)) = header_class(&p) else {
                continue;
            };
            match ncomp_of(&class) {
                Some(nc) => match vars.iter_mut().find(|v| v.name == name) {
                    Some(v) => v.steps.push(si),
                    None => vars.push(Var {
                        name,
                        loc: Loc::Cell,
                        ncomp: nc,
                        steps: vec![si],
                        units: None,
                        class: Some(class),
                    }),
                },
                None => {
                    if other_fields.len() < 50
                        && !other_fields.iter().any(|o| o["name"] == name.as_str())
                    {
                        other_fields.push(json!({"name": name, "class": class, "note": "not a cell (vol) field; not rendered"}));
                    }
                }
            }
        }
    }
    let control = root.join("system/controlDict");
    let control_v = if control.is_file() {
        match read_bytes(&control).and_then(|b| parse(&b)) {
            Ok(f) => {
                let keys = [
                    "application",
                    "startFrom",
                    "startTime",
                    "stopAt",
                    "endTime",
                    "deltaT",
                    "writeControl",
                    "writeInterval",
                    "writeFormat",
                    "writePrecision",
                    "timeFormat",
                    "adjustTimeStep",
                    "maxCo",
                ];
                Value::Object(
                    keys.iter()
                        .filter_map(|k| dict_word(&f.body, k).map(|v| (k.to_string(), json!(v))))
                        .collect(),
                )
            }
            Err(e) => json!({"error": e.to_string()}),
        }
    } else {
        Value::Null
    };
    let procs: Vec<String> = std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("processor"))
        .collect();
    let meta = json!({
        "case": root.display().to_string(),
        "mesh_format": dict_word(&points_f.header, "format").unwrap_or_else(|| "ascii".into()),
        "faces": nfaces, "internal_faces": ninternal, "boundary_faces": nfaces - ninternal.min(nfaces),
        "owner_note": note,
        "controlDict": control_v,
        "other_fields": other_fields,
        "moving_mesh_times": moving,
        "processor_dirs": procs.len(),
    });
    let reader = FoamReader {
        root,
        dirs: tdirs.iter().map(|t| t.1.clone()).collect(),
        patch_idx,
        ncells,
    };
    Ok(Sim {
        format: "openfoam",
        mesh,
        times: tdirs.iter().map(|t| t.0).collect(),
        step_labels: tdirs.iter().map(|t| t.1.clone()).collect(),
        vars,
        globals: vec![],
        set_vars: vec![],
        meta,
        reader: Box::new(reader),
    })
}

/// Values of an entry like `uniform (1 0 0)` / `nonuniform List<vector> N(...)`; `n` elements of `nc` comps.
fn field_values(items: &[Item], n: usize, nc: usize) -> Option<Vec<f64>> {
    let kind = match items.first()? {
        Item::Word(w) => w.as_str(),
        _ => return None,
    };
    match kind {
        "uniform" => {
            let one: Vec<f64> = match items.get(1)? {
                Item::Num(x) => vec![*x],
                Item::List(l) => l.vals.clone(),
                _ => return None,
            };
            if one.len() != nc {
                return None;
            }
            let mut v = Vec::with_capacity(n * nc);
            for _ in 0..n {
                v.extend_from_slice(&one);
            }
            Some(v)
        }
        "nonuniform" => items.iter().find_map(|i| {
            if let Item::List(l) = i {
                Some(l.vals.clone())
            } else {
                None
            }
        }),
        _ => None,
    }
}

impl Reader for FoamReader {
    fn read(&self, sim: &Sim, var: usize, step: usize, ctx: &Ctx) -> Result<Field, FmtError> {
        let v = &sim.vars[var];
        let p = self.root.join(&self.dirs[step]).join(&v.name);
        ctx.check_deadline()?;
        let f = parse(&read_bytes(&p)?).map_err(|e| perr(format!("{}: {e}", p.display())))?;
        let nc = v.ncomp;
        let internal = dict_get(&f.body, "internalField")
            .ok_or_else(|| perr(format!("{}: no internalField", p.display())))?;
        let data = field_values(internal, self.ncells, nc)
            .ok_or_else(|| perr(format!("{}: unreadable internalField", p.display())))?;
        if data.len() != self.ncells * nc {
            return Err(perr(format!(
                "{}: internalField has {} values, expected {} cells × {nc}",
                p.display(),
                data.len(),
                self.ncells
            )));
        }
        let mut patches = HashMap::new();
        if let Some(bf) = dict_sub(&f.body, "boundaryField") {
            for (pname, entry) in bf {
                let Some(Item::Dict(pd)) = entry.first() else {
                    continue;
                };
                let Some(&si) = self.patch_idx.get(pname) else {
                    continue;
                };
                let nf = sim.mesh.sets[si as usize].faces;
                if let Some(val) = dict_get(pd, "value").and_then(|it| field_values(it, nf, nc))
                    && val.len() == nf * nc
                {
                    patches.insert(si, val);
                }
            }
        }
        Ok(Field {
            ncomp: nc,
            data,
            patches,
        })
    }
}

// ---------------------------------------------------------------- edit

pub fn edit_schema() -> Value {
    json!({"type": "object", "description": "Edit an OpenFOAM case's system/controlDict and constant/polyMesh/boundary. Without in_place, the case (system/, constant/ and the first time directory) is copied to `out` or <case>.edited and edited there; result time directories are not copied.", "properties": {
        "end_time": {"type": "number", "description": "controlDict endTime."},
        "delta_t": {"type": "number", "description": "controlDict deltaT (> 0)."},
        "start_time": {"type": "number", "description": "controlDict startTime."},
        "write_interval": {"type": "number", "description": "controlDict writeInterval."},
        "set": {"type": "object", "additionalProperties": {"type": ["string", "number"]}, "description": "Other top-level controlDict entries to set, e.g. {\"writeFormat\": \"binary\", \"stopAt\": \"endTime\"}."},
        "patch_types": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Boundary patch name → new type (patch, wall, symmetryPlane, empty, ...). Also updates a matching inGroups entry."},
        "out": {"type": "string", "description": "Output case directory (default <case>.edited next to the case)."},
        "in_place": {"type": "boolean", "default": false, "description": "Edit the case's own files."}
    }})
}

/// Set a top-level `key value;` entry of a dictionary text (outside every `{}`); appends it when missing.
pub fn set_entry(text: &str, key: &str, value: &str) -> (String, Option<String>) {
    let mut depth = 0i32;
    let mut out = String::with_capacity(text.len() + 32);
    let mut old = None;
    let mut done = false;
    let mut in_block_comment = false;
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        let code = if in_block_comment {
            ""
        } else {
            t.split("//").next().unwrap_or("")
        };
        if !done && depth == 0 && !in_block_comment {
            let mut it = code.splitn(2, |c: char| c.is_whitespace());
            if it.next() == Some(key)
                && let Some(rest) = it.next()
                && let Some(semi) = rest.find(';')
            {
                old = Some(rest[..semi].trim().to_string());
                let indent = &line[..line.len() - t.len()];
                let pad = 16usize.saturating_sub(key.len()).max(1);
                out.push_str(&format!("{indent}{key}{}{value};\n", " ".repeat(pad)));
                done = true;
                continue;
            }
        }
        if t.starts_with("/*") && !t.contains("*/") {
            in_block_comment = true;
        } else if in_block_comment && t.contains("*/") {
            in_block_comment = false;
        }
        if !in_block_comment {
            for c in code.chars() {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
            }
        }
        out.push_str(line);
    }
    if !done {
        let pad = 16usize.saturating_sub(key.len()).max(1);
        let entry = format!("{key}{}{value};\n", " ".repeat(pad));
        match out.rfind("\n// ****") {
            Some(pos) => out.insert_str(pos + 1, &format!("{entry}\n")),
            None => out.push_str(&entry),
        }
    }
    (out, old)
}

/// Change the `type` of patch `name` in a polyMesh/boundary text. Returns the old type.
pub fn set_patch_type(
    text: &str,
    name: &str,
    new_type: &str,
) -> Result<(String, String), FmtError> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut i = lines
        .iter()
        .position(|l| l.trim() == name)
        .ok_or_else(|| FmtError::Args(format!("no patch {name:?} in boundary")))?;
    let mut out: Vec<String> = lines[..=i].iter().map(|s| s.to_string()).collect();
    i += 1;
    let mut old = None;
    let mut depth = 0;
    while i < lines.len() {
        let l = lines[i];
        let t = l.trim();
        if t.starts_with('{') {
            depth += 1;
        }
        let indent = &l[..l.len() - l.trim_start().len()];
        if depth == 1 && t.starts_with("type") && t[4..].starts_with(char::is_whitespace) {
            let o = t[4..].trim().trim_end_matches(';').trim().to_string();
            out.push(format!("{indent}type            {new_type};\n"));
            old = Some(o);
        } else if depth == 1
            && t.starts_with("inGroups")
            && old
                .as_ref()
                .is_some_and(|o| t.contains(&format!("({o})")) || t.contains(&format!(" {o})")))
        {
            let o = old.clone().unwrap_or_default();
            out.push(l.replacen(&format!("{o})"), &format!("{new_type})"), 1));
        } else {
            out.push(l.to_string());
        }
        if t.starts_with('}') || t.ends_with('}') {
            depth -= 1;
            if depth <= 0 {
                i += 1;
                break;
            }
        }
        i += 1;
    }
    out.extend(lines[i..].iter().map(|s| s.to_string()));
    let old = old.ok_or_else(|| FmtError::Parse(format!("patch {name:?} has no type entry")))?;
    Ok((out.concat(), old))
}

fn copy_dir(src: &Path, dst: &Path) -> Result<(), FmtError> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let p = e.path();
        let t = dst.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &t)?;
        } else {
            std::fs::copy(&p, &t)?;
        }
    }
    Ok(())
}

pub fn edit(_ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let root = case_root(path).ok_or_else(|| {
        FmtError::Args(format!("{}: not inside an OpenFOAM case", path.display()))
    })?;
    let mut control_sets: Vec<(String, String)> = Vec::new();
    let num_arg = |k: &str| -> Result<Option<f64>, FmtError> {
        match args.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_f64()
                .map(Some)
                .ok_or_else(|| FmtError::Args(format!("{k} must be a number"))),
        }
    };
    if let Some(v) = num_arg("end_time")? {
        control_sets.push(("endTime".into(), fmt_g(v)));
    }
    if let Some(v) = num_arg("delta_t")? {
        if v <= 0.0 {
            return Err(FmtError::Args("delta_t must be > 0".into()));
        }
        control_sets.push(("deltaT".into(), fmt_g(v)));
    }
    if let Some(v) = num_arg("start_time")? {
        control_sets.push(("startTime".into(), fmt_g(v)));
    }
    if let Some(v) = num_arg("write_interval")? {
        control_sets.push(("writeInterval".into(), fmt_g(v)));
    }
    if let Some(m) = args.get("set").and_then(Value::as_object) {
        for (k, v) in m {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => {
                    if *b {
                        "yes".into()
                    } else {
                        "no".into()
                    }
                }
                other => {
                    return Err(FmtError::Args(format!(
                        "set.{k}: unsupported value {other}"
                    )));
                }
            };
            if k.is_empty() || k.contains(char::is_whitespace) || s.contains(';') {
                return Err(FmtError::Args(format!("set.{k}: invalid key or value")));
            }
            control_sets.push((k.clone(), s));
        }
    }
    let patch_types: Vec<(String, String)> = args
        .get("patch_types")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                .collect()
        })
        .unwrap_or_default();
    if patch_types
        .iter()
        .any(|(_, t)| t.is_empty() || t.contains(char::is_whitespace))
    {
        return Err(FmtError::Args(
            "patch_types values must be single words".into(),
        ));
    }
    if control_sets.is_empty() && patch_types.is_empty() {
        return Err(FmtError::Args("nothing to edit: give end_time, delta_t, start_time, write_interval, set or patch_types".into()));
    }
    // Target case.
    let in_place = args.get("in_place").and_then(Value::as_bool) == Some(true);
    let target = if in_place {
        root.clone()
    } else {
        let t = match args
            .get("out")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(o) => PathBuf::from(o),
            None => {
                let name = root
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "case".into());
                root.with_file_name(format!("{name}.edited"))
            }
        };
        if t == root {
            return Err(FmtError::Args(
                "out is the case itself; use in_place".into(),
            ));
        }
        for sub in ["system", "constant"] {
            if root.join(sub).is_dir() {
                copy_dir(&root.join(sub), &t.join(sub))?;
            }
        }
        if let Some((_, first)) = time_dirs(&root).first() {
            copy_dir(&root.join(first), &t.join(first))?;
        }
        for marker in std::fs::read_dir(&root)?.flatten() {
            let p = marker.path();
            if p.is_file() {
                std::fs::copy(&p, t.join(marker.file_name()))?;
            }
        }
        t
    };
    let mut outputs = Vec::new();
    let mut changes = Vec::new();
    if !control_sets.is_empty() {
        let p = target.join("system/controlDict");
        let mut text =
            String::from_utf8(read_bytes(&p)?).map_err(|_| perr("controlDict is not UTF-8"))?;
        for (k, v) in &control_sets {
            let (t, old) = set_entry(&text, k, v);
            text = t;
            changes.push(json!({"file": "system/controlDict", "key": k, "old": old, "new": v}));
        }
        parse(text.as_bytes())
            .map_err(|e| perr(format!("edited controlDict does not parse: {e}")))?;
        std::fs::write(&p, text)?;
        outputs.push(Output::file(p));
    }
    if !patch_types.is_empty() {
        let p = target.join("constant/polyMesh/boundary");
        let mut text =
            String::from_utf8(read_bytes(&p)?).map_err(|_| perr("boundary is not UTF-8"))?;
        for (name, ty) in &patch_types {
            let (t, old) = set_patch_type(&text, name, ty)?;
            text = t;
            changes.push(
                json!({"file": "constant/polyMesh/boundary", "patch": name, "old": old, "new": ty}),
            );
        }
        parse(text.as_bytes()).map_err(|e| perr(format!("edited boundary does not parse: {e}")))?;
        std::fs::write(&p, text)?;
        outputs.push(Output::file(p));
    }
    Ok(OpResult {
        summary: json!({"case": target.display().to_string(), "in_place": in_place, "changes": changes}),
        outputs,
        truncated: false,
    })
}
