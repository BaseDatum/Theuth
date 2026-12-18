//! Gmsh MSH reader (2.x and 4.1, ASCII and binary) and writer (2.2 / 4.1 ASCII).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use formats::{Ctx, FmtError};
use serde_json::json;

use crate::model::{Element, Kind, Model, Set};

const TET10: &[usize] = &[0, 1, 2, 3, 4, 5, 6, 7, 9, 8];
const HEX20: &[usize] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 11, 13, 9, 16, 18, 19, 17, 10, 12, 14, 15,
];
const HEX27: &[usize] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 11, 13, 9, 16, 18, 19, 17, 10, 12, 14, 15, 20, 21, 22, 23, 24, 25,
    26,
];
const WEDGE15: &[usize] = &[0, 1, 2, 3, 4, 5, 6, 9, 7, 12, 14, 13, 8, 10, 11];
const PYR13: &[usize] = &[0, 1, 2, 3, 4, 5, 8, 10, 6, 7, 9, 11, 12];

/// (kind, node count, gmsh→canonical permutation).
fn type_info(t: i32) -> Option<(Kind, usize, Option<&'static [usize]>)> {
    Some(match t {
        1 => (Kind::Line2, 2, None),
        2 => (Kind::Tri3, 3, None),
        3 => (Kind::Quad4, 4, None),
        4 => (Kind::Tet4, 4, None),
        5 => (Kind::Hex8, 8, None),
        6 => (Kind::Wedge6, 6, None),
        7 => (Kind::Pyr5, 5, None),
        8 => (Kind::Line3, 3, None),
        9 => (Kind::Tri6, 6, None),
        10 => (Kind::Quad9, 9, None),
        11 => (Kind::Tet10, 10, Some(TET10)),
        12 => (Kind::Hex27, 27, Some(HEX27)),
        13 => (Kind::Other, 18, None),
        14 => (Kind::Other, 14, None),
        15 => (Kind::Point1, 1, None),
        16 => (Kind::Quad8, 8, None),
        17 => (Kind::Hex20, 20, Some(HEX20)),
        18 => (Kind::Wedge15, 15, Some(WEDGE15)),
        19 => (Kind::Pyr13, 13, Some(PYR13)),
        20 => (Kind::Other, 9, None),
        21 => (Kind::Other, 10, None),
        22 => (Kind::Other, 12, None),
        23 | 24 => (Kind::Other, 15, None),
        25 => (Kind::Other, 21, None),
        26 => (Kind::Other, 4, None),
        27 => (Kind::Other, 5, None),
        28 => (Kind::Other, 6, None),
        29 => (Kind::Other, 20, None),
        30 => (Kind::Other, 35, None),
        31 => (Kind::Other, 56, None),
        36 => (Kind::Other, 16, None),
        37 => (Kind::Other, 25, None),
        92 => (Kind::Other, 64, None),
        93 => (Kind::Other, 125, None),
        _ => return None,
    })
}

fn gmsh_type(k: Kind) -> Option<(i32, Option<&'static [usize]>)> {
    Some(match k {
        Kind::Line2 => (1, None),
        Kind::Tri3 => (2, None),
        Kind::Quad4 => (3, None),
        Kind::Tet4 => (4, None),
        Kind::Hex8 => (5, None),
        Kind::Wedge6 => (6, None),
        Kind::Pyr5 => (7, None),
        Kind::Line3 => (8, None),
        Kind::Tri6 => (9, None),
        Kind::Quad9 => (10, None),
        Kind::Tet10 => (11, Some(TET10)),
        Kind::Hex27 => (12, Some(HEX27)),
        Kind::Point1 => (15, None),
        Kind::Quad8 => (16, None),
        Kind::Hex20 => (17, Some(HEX20)),
        Kind::Wedge15 => (18, Some(WEDGE15)),
        Kind::Pyr13 => (19, Some(PYR13)),
        Kind::Rigid | Kind::Other => return None,
    })
}

fn dim_of_type(t: i32) -> u8 {
    match t {
        15 => 0,
        1 | 8 | 26..=28 => 1,
        2 | 3 | 9 | 10 | 16 | 20..=25 | 36 | 37 => 2,
        _ => 3,
    }
}

struct Cur<'a> {
    b: &'a [u8],
    pos: usize,
    swap: bool,
    size_t: usize,
}

fn perr(msg: impl Into<String>) -> FmtError {
    FmtError::Parse(msg.into())
}

impl<'a> Cur<'a> {
    fn eof(&self) -> bool {
        self.pos >= self.b.len()
    }
    fn line(&mut self) -> &'a str {
        let start = self.pos;
        let end = memchr(b'\n', &self.b[start..])
            .map(|i| start + i)
            .unwrap_or(self.b.len());
        self.pos = (end + 1).min(self.b.len());
        let s = &self.b[start..end];
        let s = s.strip_suffix(b"\r").unwrap_or(s);
        std::str::from_utf8(s).unwrap_or("").trim()
    }
    fn nonempty_line(&mut self) -> &'a str {
        loop {
            if self.eof() {
                return "";
            }
            let l = self.line();
            if !l.is_empty() {
                return l;
            }
        }
    }
    fn token(&mut self) -> Result<&'a str, FmtError> {
        while self.pos < self.b.len() && self.b[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
        let start = self.pos;
        while self.pos < self.b.len() && !self.b[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(perr("unexpected end of file"));
        }
        Ok(std::str::from_utf8(&self.b[start..self.pos]).unwrap_or(""))
    }
    fn tok<T: std::str::FromStr>(&mut self) -> Result<T, FmtError> {
        let t = self.token()?;
        t.parse()
            .map_err(|_| perr(format!("bad number {t:?} at byte {}", self.pos)))
    }
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], FmtError> {
        if self.pos + n > self.b.len() {
            return Err(perr("binary data runs past end of file"));
        }
        let s = &self.b[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn i32(&mut self) -> Result<i32, FmtError> {
        let mut a: [u8; 4] = self.bytes(4)?.try_into().map_err(|_| perr("i32"))?;
        if self.swap {
            a.reverse();
        }
        Ok(i32::from_le_bytes(a))
    }
    fn f64(&mut self) -> Result<f64, FmtError> {
        let mut a: [u8; 8] = self.bytes(8)?.try_into().map_err(|_| perr("f64"))?;
        if self.swap {
            a.reverse();
        }
        Ok(f64::from_le_bytes(a))
    }
    fn usize(&mut self) -> Result<u64, FmtError> {
        if self.size_t == 4 {
            return Ok(self.i32()? as u32 as u64);
        }
        let mut a: [u8; 8] = self.bytes(8)?.try_into().map_err(|_| perr("size_t"))?;
        if self.swap {
            a.reverse();
        }
        Ok(u64::from_le_bytes(a))
    }
    fn skip_to_end(&mut self, name: &str) -> Result<(), FmtError> {
        let pat = format!("$End{name}");
        match find(&self.b[self.pos..], pat.as_bytes()) {
            Some(i) => {
                self.pos += i;
                self.line();
                Ok(())
            }
            None => Err(perr(format!("missing $End{name}"))),
        }
    }
}

fn memchr(c: u8, s: &[u8]) -> Option<usize> {
    s.iter().position(|&b| b == c)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

pub fn sniff(head: &[u8]) -> bool {
    let s = String::from_utf8_lossy(&head[..head.len().min(64)]);
    s.trim_start().starts_with("$MeshFormat")
}

struct Entity {
    phys: Vec<i32>,
}

pub fn parse(ctx: &Ctx, bytes: &[u8]) -> Result<Model, FmtError> {
    let mut m = Model::new("gmsh");
    let mut c = Cur {
        b: bytes,
        pos: 0,
        swap: false,
        size_t: 8,
    };
    let mut version = 0.0f64;
    let mut binary = false;
    let mut phys_names: HashMap<(i32, i32), String> = HashMap::new();
    let mut entities: HashMap<(i32, i32), Entity> = HashMap::new();
    let mut entity_counts = [0usize; 4];
    // physical (dim, tag) → element ids
    let mut phys_members: BTreeMap<(i32, i32), Vec<u64>> = BTreeMap::new();
    let mut sections = Vec::new();
    while !c.eof() {
        let l = c.nonempty_line();
        if l.is_empty() {
            break;
        }
        let Some(name) = l.strip_prefix('$') else {
            continue;
        };
        let name = name.to_string();
        sections.push(name.clone());
        ctx.check_deadline()?;
        match name.as_str() {
            "MeshFormat" => {
                let f = c.line().to_string();
                let mut it = f.split_whitespace();
                version = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| perr("bad $MeshFormat"))?;
                binary = it.next() == Some("1");
                c.size_t = it.next().and_then(|v| v.parse().ok()).unwrap_or(8);
                if binary {
                    let one = c.bytes(4)?;
                    c.swap = one != 1i32.to_le_bytes();
                    c.line();
                }
                if (4.0..4.1).contains(&version) {
                    return Err(FmtError::Unsupported(
                        "MSH 4.0 (superseded in 2019); re-save as 4.1 or 2.2 with Gmsh".into(),
                    ));
                }
                if version >= 5.0 || version < 2.0 {
                    return Err(FmtError::Unsupported(format!("MSH version {version}")));
                }
                m.version = Some(f);
                c.skip_to_end(&name)?;
            }
            "PhysicalNames" => {
                let n: usize = c.tok()?;
                for _ in 0..n {
                    let l = c.nonempty_line();
                    let mut it = l.splitn(3, char::is_whitespace);
                    let d: i32 = it
                        .next()
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(|| perr("bad physical name"))?;
                    let t: i32 = it
                        .next()
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(|| perr("bad physical name"))?;
                    let nm = it.next().unwrap_or("").trim().trim_matches('"').to_string();
                    phys_names.insert((d, t), nm);
                }
                c.skip_to_end(&name)?;
            }
            "Entities" if version >= 4.0 => {
                let counts: [u64; 4] = if binary {
                    [c.usize()?, c.usize()?, c.usize()?, c.usize()?]
                } else {
                    [c.tok()?, c.tok()?, c.tok()?, c.tok()?]
                };
                for (dim, &n) in counts.iter().enumerate() {
                    entity_counts[dim] = n as usize;
                    for _ in 0..n {
                        let (tag, phys) = if binary {
                            let tag = c.i32()?;
                            for _ in 0..if dim == 0 { 3 } else { 6 } {
                                c.f64()?;
                            }
                            let np = c.usize()?;
                            let phys = (0..np).map(|_| c.i32()).collect::<Result<Vec<_>, _>>()?;
                            if dim > 0 {
                                let nb = c.usize()?;
                                c.bytes(4 * nb as usize)?;
                            }
                            (tag, phys)
                        } else {
                            let tag: i32 = c.tok()?;
                            for _ in 0..if dim == 0 { 3 } else { 6 } {
                                c.token()?;
                            }
                            let np: usize = c.tok()?;
                            let phys = (0..np).map(|_| c.tok()).collect::<Result<Vec<i32>, _>>()?;
                            if dim > 0 {
                                let nb: usize = c.tok()?;
                                for _ in 0..nb {
                                    c.token()?;
                                }
                            }
                            (tag, phys)
                        };
                        entities.insert((dim as i32, tag), Entity { phys });
                    }
                }
                c.skip_to_end(&name)?;
            }
            "Nodes" => {
                if version >= 4.0 {
                    read_nodes4(ctx, &mut c, binary, &mut m)?;
                } else {
                    let n: usize = c.line().parse().map_err(|_| perr("bad node count"))?;
                    m.nodes.reserve(n);
                    for i in 0..n {
                        if i % 65536 == 0 {
                            ctx.check_deadline()?;
                        }
                        let (id, xyz) = if binary {
                            (c.i32()? as u64, [c.f64()?, c.f64()?, c.f64()?])
                        } else {
                            (c.tok()?, [c.tok()?, c.tok()?, c.tok()?])
                        };
                        m.nodes.push(crate::model::Node { id, part: 0, xyz });
                    }
                }
                c.skip_to_end(&name)?;
            }
            "Elements" => {
                if version >= 4.0 {
                    read_elements4(
                        ctx,
                        &mut c,
                        binary,
                        &mut m,
                        &entities,
                        &phys_names,
                        &mut phys_members,
                    )?;
                } else {
                    read_elements2(ctx, &mut c, binary, &mut m, &phys_names, &mut phys_members)?;
                }
                c.skip_to_end(&name)?;
            }
            _ => c.skip_to_end(&name)?,
        }
    }
    if version == 0.0 {
        return Err(perr("no $MeshFormat section"));
    }
    for ((d, t), ids) in phys_members {
        let name = phys_names
            .get(&(d, t))
            .cloned()
            .unwrap_or_else(|| format!("physical {d}:{t}"));
        m.elem_sets.push(Set { name, part: 0, ids });
    }
    let mut pg: Vec<_> = phys_names
        .iter()
        .map(|((d, t), n)| json!({"dim": d, "tag": t, "name": n}))
        .collect();
    pg.sort_by_key(|v| (v["dim"].as_i64(), v["tag"].as_i64()));
    m.meta.insert("binary".into(), json!(binary));
    m.meta.insert("physical_names".into(), json!(pg));
    if version >= 4.0 {
        m.meta.insert(
            "entities".into(),
            json!({"points": entity_counts[0], "curves": entity_counts[1], "surfaces": entity_counts[2], "volumes": entity_counts[3]}),
        );
    }
    m.meta.insert("sections".into(), json!(sections));
    Ok(m)
}

fn read_nodes4(ctx: &Ctx, c: &mut Cur, binary: bool, m: &mut Model) -> Result<(), FmtError> {
    let (nb, nn) = if binary {
        let h = [c.usize()?, c.usize()?, c.usize()?, c.usize()?];
        (h[0], h[1])
    } else {
        let h: [u64; 4] = [c.tok()?, c.tok()?, c.tok()?, c.tok()?];
        (h[0], h[1])
    };
    m.nodes.reserve(nn as usize);
    for _ in 0..nb {
        ctx.check_deadline()?;
        let (dim, param, n) = if binary {
            let d = c.i32()?;
            let _tag = c.i32()?;
            let p = c.i32()?;
            (d, p, c.usize()? as usize)
        } else {
            let d: i32 = c.tok()?;
            let _tag: i32 = c.tok()?;
            let p: i32 = c.tok()?;
            (d, p, c.tok()?)
        };
        let ncoord = 3 + if param != 0 { dim.max(0) as usize } else { 0 };
        let mut tags = Vec::with_capacity(n);
        for _ in 0..n {
            tags.push(if binary { c.usize()? } else { c.tok()? });
        }
        for id in tags {
            let mut v = [0.0; 3];
            for k in 0..ncoord {
                // Parametric coordinates after xyz are read and dropped.
                let x = if binary { c.f64()? } else { c.tok()? };
                if k < 3 {
                    v[k] = x;
                }
            }
            m.nodes.push(crate::model::Node {
                id,
                part: 0,
                xyz: v,
            });
        }
    }
    Ok(())
}

fn group_name(
    phys_names: &HashMap<(i32, i32), String>,
    dim: i32,
    phys: &[i32],
    entity: i32,
) -> String {
    match phys.first() {
        Some(&p) => phys_names
            .get(&(dim, p.abs()))
            .cloned()
            .unwrap_or_else(|| format!("physical {dim}:{}", p.abs())),
        None => format!("entity {dim}:{entity}"),
    }
}

fn make_elem(t: i32, id: u64, mut nodes: Vec<u64>, group: String) -> Result<Element, FmtError> {
    let (kind, n, perm) = type_info(t).unwrap_or((Kind::Other, nodes.len(), None));
    if nodes.len() < n {
        return Err(perr(format!(
            "element {id}: type {t} needs {n} nodes, got {}",
            nodes.len()
        )));
    }
    nodes.truncate(n);
    if let Some(p) = perm {
        nodes = p.iter().map(|&i| nodes[i]).collect();
    }
    Ok(Element {
        id,
        part: 0,
        kind,
        raw: format!("gmsh:{t}"),
        nodes,
        group,
        prop: None,
    })
}

fn read_elements2(
    ctx: &Ctx,
    c: &mut Cur,
    binary: bool,
    m: &mut Model,
    phys_names: &HashMap<(i32, i32), String>,
    members: &mut BTreeMap<(i32, i32), Vec<u64>>,
) -> Result<(), FmtError> {
    let n: usize = c.line().parse().map_err(|_| perr("bad element count"))?;
    m.elements.reserve(n);
    let mut push =
        |m: &mut Model, t: i32, id: u64, tags: &[i32], nodes: Vec<u64>| -> Result<(), FmtError> {
            let dim = dim_of_type(t) as i32;
            let phys = tags.first().copied().filter(|&p| p != 0);
            let entity = tags.get(1).copied().unwrap_or(0);
            let group = group_name(phys_names, dim, phys.as_slice(), entity);
            if let Some(p) = phys {
                members.entry((dim, p)).or_default().push(id);
            }
            m.elements.push(make_elem(t, id, nodes, group)?);
            Ok(())
        };
    if binary {
        let mut done = 0;
        while done < n {
            ctx.check_deadline()?;
            let t = c.i32()?;
            let follow = c.i32()? as usize;
            let ntags = c.i32()? as usize;
            let nn = type_info(t)
                .ok_or_else(|| perr(format!("unknown element type {t} in binary file")))?
                .1;
            for _ in 0..follow {
                let id = c.i32()? as u64;
                let tags = (0..ntags).map(|_| c.i32()).collect::<Result<Vec<_>, _>>()?;
                let nodes = (0..nn)
                    .map(|_| c.i32().map(|v| v as u64))
                    .collect::<Result<Vec<_>, _>>()?;
                push(m, t, id, &tags, nodes)?;
            }
            done += follow.max(1);
        }
    } else {
        for i in 0..n {
            if i % 65536 == 0 {
                ctx.check_deadline()?;
            }
            let l = c.nonempty_line();
            let v: Vec<i64> = l
                .split_whitespace()
                .map(|t| {
                    t.parse()
                        .map_err(|_| perr(format!("bad element line {l:?}")))
                })
                .collect::<Result<_, _>>()?;
            if v.len() < 3 {
                return Err(perr(format!("bad element line {l:?}")));
            }
            let ntags = v[2] as usize;
            let tags: Vec<i32> = v.iter().skip(3).take(ntags).map(|&x| x as i32).collect();
            let nodes = v.iter().skip(3 + ntags).map(|&x| x as u64).collect();
            push(m, v[1] as i32, v[0] as u64, &tags, nodes)?;
        }
    }
    Ok(())
}

fn read_elements4(
    ctx: &Ctx,
    c: &mut Cur,
    binary: bool,
    m: &mut Model,
    entities: &HashMap<(i32, i32), Entity>,
    phys_names: &HashMap<(i32, i32), String>,
    members: &mut BTreeMap<(i32, i32), Vec<u64>>,
) -> Result<(), FmtError> {
    let (nb, ne) = if binary {
        let h = [c.usize()?, c.usize()?, c.usize()?, c.usize()?];
        (h[0], h[1])
    } else {
        let h: [u64; 4] = [c.tok()?, c.tok()?, c.tok()?, c.tok()?];
        (h[0], h[1])
    };
    m.elements.reserve(ne as usize);
    for _ in 0..nb {
        ctx.check_deadline()?;
        let (dim, etag, t, n) = if binary {
            (c.i32()?, c.i32()?, c.i32()?, c.usize()? as usize)
        } else {
            (c.tok()?, c.tok()?, c.tok()?, c.tok()?)
        };
        let phys: &[i32] = entities
            .get(&(dim, etag))
            .map(|e| e.phys.as_slice())
            .unwrap_or(&[]);
        let group = group_name(phys_names, dim, phys, etag);
        let nn = type_info(t).map(|i| i.1);
        if !binary {
            c.line();
        }
        for _ in 0..n {
            let (id, nodes) = if binary {
                let nn =
                    nn.ok_or_else(|| perr(format!("unknown element type {t} in binary file")))?;
                let id = c.usize()?;
                (
                    id,
                    (0..nn).map(|_| c.usize()).collect::<Result<Vec<_>, _>>()?,
                )
            } else {
                let l = c.nonempty_line();
                let v: Vec<u64> = l
                    .split_whitespace()
                    .map(|t| {
                        t.parse()
                            .map_err(|_| perr(format!("bad element line {l:?}")))
                    })
                    .collect::<Result<_, _>>()?;
                if v.is_empty() {
                    return Err(perr("empty element line"));
                }
                (v[0], v[1..].to_vec())
            };
            for &p in phys {
                members.entry((dim, p.abs())).or_default().push(id);
            }
            m.elements.push(make_elem(t, id, nodes, group.clone())?);
        }
    }
    Ok(())
}

/// Write `m` as MSH 4.1 (`v4 == true`) or 2.2 ASCII. Elements are grouped into one entity per (dimension, group);
/// each group becomes a named physical group. Nodes must have unique ids (flatten multi-part models first).
pub fn write(m: &Model, v4: bool, warnings: &mut Vec<String>) -> String {
    // (dim, group) → (entity/physical tag)
    let mut ents: BTreeMap<(u8, String), i32> = BTreeMap::new();
    let mut next = [0i32; 4];
    let mut skipped = 0usize;
    let mut elems: Vec<(u8, i32, i32, &Element, Option<&'static [usize]>)> = Vec::new();
    for e in &m.elements {
        let (t, perm) = match gmsh_type(e.kind) {
            Some(x) => x,
            None => match e
                .raw
                .strip_prefix("gmsh:")
                .and_then(|t| t.parse::<i32>().ok())
            {
                Some(t) => (t, None),
                None => {
                    skipped += 1;
                    continue;
                }
            },
        };
        let dim = dim_of_type(t);
        let tag = *ents.entry((dim, e.group.clone())).or_insert_with(|| {
            next[dim as usize] += 1;
            next[dim as usize]
        });
        elems.push((dim, tag, t, e, perm));
    }
    if skipped > 0 {
        warnings.push(format!(
            "{skipped} elements without a Gmsh equivalent (rigid/unknown) were skipped"
        ));
    }
    let mut s = String::new();
    let _ = writeln!(
        s,
        "$MeshFormat\n{} 0 8\n$EndMeshFormat",
        if v4 { "4.1" } else { "2.2" }
    );
    if !ents.is_empty() {
        let _ = writeln!(s, "$PhysicalNames\n{}", ents.len());
        for ((d, g), t) in &ents {
            let _ = writeln!(s, "{d} {t} \"{}\"", g.replace('"', "'"));
        }
        let _ = writeln!(s, "$EndPhysicalNames");
    }
    let mut ids: Vec<u64> = m.nodes.iter().map(|n| n.id).collect();
    ids.sort_unstable();
    let (nmin, nmax) = (
        ids.first().copied().unwrap_or(0),
        ids.last().copied().unwrap_or(0),
    );
    let fmt = |v: f64| format!("{v:?}");
    if v4 {
        let idx = m.node_index();
        let bbox = |dim: u8, group: &str| {
            let mut lo = [f64::INFINITY; 3];
            let mut hi = [f64::NEG_INFINITY; 3];
            for (_, _, _, e, _) in elems.iter().filter(|x| x.0 == dim && x.3.group == group) {
                for n in &e.nodes {
                    if let Some(&i) = idx.get(&(e.part, *n)) {
                        let p = m.nodes[i as usize].xyz;
                        for k in 0..3 {
                            lo[k] = lo[k].min(p[k]);
                            hi[k] = hi[k].max(p[k]);
                        }
                    }
                }
            }
            if lo[0].is_finite() {
                (lo, hi)
            } else {
                ([0.0; 3], [0.0; 3])
            }
        };
        let mut counts = next;
        let maxdim = (0..4).rev().find(|&d| next[d] > 0).unwrap_or(0);
        if counts[maxdim] == 0 {
            counts[maxdim] = 1; // a bare entity to hold the nodes of an element-less mesh
        }
        let _ = writeln!(
            s,
            "$Entities\n{} {} {} {}",
            counts[0], counts[1], counts[2], counts[3]
        );
        for d in 0..4u8 {
            if next[d as usize] == 0 && counts[d as usize] == 1 {
                let _ = writeln!(
                    s,
                    "1 0 0 0{} 0{}",
                    if d > 0 { " 0 0 0" } else { "" },
                    if d > 0 { " 0" } else { "" }
                );
                continue;
            }
            for ((ed, g), t) in ents.iter().filter(|((ed, _), _)| *ed == d) {
                let (lo, hi) = bbox(*ed, g);
                if d == 0 {
                    let _ = writeln!(s, "{t} {} {} {} 1 {t}", fmt(lo[0]), fmt(lo[1]), fmt(lo[2]));
                } else {
                    let _ = writeln!(
                        s,
                        "{t} {} {} {} {} {} {} 1 {t} 0",
                        fmt(lo[0]),
                        fmt(lo[1]),
                        fmt(lo[2]),
                        fmt(hi[0]),
                        fmt(hi[1]),
                        fmt(hi[2])
                    );
                }
            }
        }
        let _ = writeln!(s, "$EndEntities");
        let _ = writeln!(
            s,
            "$Nodes\n1 {} {nmin} {nmax}\n{maxdim} 1 0 {}",
            m.nodes.len(),
            m.nodes.len()
        );
        for n in &m.nodes {
            let _ = writeln!(s, "{}", n.id);
        }
        for n in &m.nodes {
            let _ = writeln!(s, "{} {} {}", fmt(n.xyz[0]), fmt(n.xyz[1]), fmt(n.xyz[2]));
        }
        let _ = writeln!(s, "$EndNodes");
        let mut blocks: BTreeMap<(u8, i32, i32), Vec<(&Element, Option<&'static [usize]>)>> =
            BTreeMap::new();
        for (d, tag, t, e, perm) in &elems {
            blocks.entry((*d, *tag, *t)).or_default().push((e, *perm));
        }
        let emin = elems.iter().map(|x| x.3.id).min().unwrap_or(0);
        let emax = elems.iter().map(|x| x.3.id).max().unwrap_or(0);
        let _ = writeln!(
            s,
            "$Elements\n{} {} {emin} {emax}",
            blocks.len(),
            elems.len()
        );
        for ((d, tag, t), es) in &blocks {
            let _ = writeln!(s, "{d} {tag} {t} {}", es.len());
            for (e, perm) in es {
                let _ = write!(s, "{}", e.id);
                for n in to_gmsh(e, *perm) {
                    let _ = write!(s, " {n}");
                }
                s.push('\n');
            }
        }
        let _ = writeln!(s, "$EndElements");
    } else {
        let _ = writeln!(s, "$Nodes\n{}", m.nodes.len());
        for n in &m.nodes {
            let _ = writeln!(
                s,
                "{} {} {} {}",
                n.id,
                fmt(n.xyz[0]),
                fmt(n.xyz[1]),
                fmt(n.xyz[2])
            );
        }
        let _ = writeln!(s, "$EndNodes\n$Elements\n{}", elems.len());
        for (_, tag, t, e, perm) in &elems {
            let _ = write!(s, "{} {t} 2 {tag} {tag}", e.id);
            for n in to_gmsh(e, *perm) {
                let _ = write!(s, " {n}");
            }
            s.push('\n');
        }
        let _ = writeln!(s, "$EndElements");
    }
    s
}

fn to_gmsh(e: &Element, perm: Option<&'static [usize]>) -> Vec<u64> {
    match perm {
        Some(p) if e.nodes.len() == p.len() => {
            let mut out = vec![0; p.len()];
            for (k, &src) in p.iter().enumerate() {
                out[src] = e.nodes[k];
            }
            out
        }
        _ => e.nodes.clone(),
    }
}
