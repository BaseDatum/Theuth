//! COPC (Cloud Optimized Point Cloud): LAS 1.4 / LAZ whose chunks are the nodes of an octree.
//!
//! Reading uses `las::CopcReader` (hierarchy + per-node decompression), so render reads only the octree
//! levels its point budget needs and spatial queries read only intersecting nodes.
//! Writing builds the octree in bounded memory: a stats pass for bounds, then one streaming pass that
//! claims grid cells top-down for the upper levels and buckets the rest into level-K tiles (spilled to
//! temp files above `MEM_POINTS`), then each tile is refined to the leaves and written node by node.

use crate::model::{self, CHUNK, Cloud, Kind, P};
use crate::ops::{self, Filter};
use formats::{Ctx, FmtError};
use las::copc::{Entry, VoxelKey};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Cells per axis of a node's sampling grid (spacing = node size / 128, as PDAL/untwine).
const GRID: f64 = 128.0;
/// Target points per leaf node.
pub const LEAF_POINTS: u64 = 100_000;
/// Above this many points the level-K tiles are spilled to temp files.
pub const MEM_POINTS: u64 = 4_000_000;
/// Bytes of one spilled point.
const SPILL_BYTES: usize = 64;

fn perr<E: std::fmt::Display>(e: E) -> FmtError {
    FmtError::Parse(e.to_string())
}

/// True when `head` is a LAS file whose first VLR is the COPC info VLR.
pub fn is_copc(head: &[u8]) -> bool {
    head.len() >= 395
        && head.starts_with(b"LASF")
        && &head[377..381] == b"copc"
        && head[381] == 0
        && head[393..395] == [1, 0]
}

type Opened = (
    las::CopcReader<'static, BufReader<File>>,
    las::copc::CopcInfoVlr,
    Vec<Entry>,
);

fn entries(path: &Path) -> Result<Opened, FmtError> {
    let r = las::CopcReader::from_path(path).map_err(perr)?;
    let info = r
        .header()
        .copc_info_vlr()
        .ok_or_else(|| FmtError::Parse("COPC info VLR missing".into()))?;
    let e = r.hierarchy_entries().collect();
    Ok((r, info, e))
}

fn intersects(key: &VoxelKey, info: &las::copc::CopcInfoVlr, r: &[f64; 6]) -> bool {
    let b = key.bounds(info);
    b.max.x >= r[0]
        && b.max.y >= r[1]
        && b.max.z >= r[2]
        && b.min.x <= r[3]
        && b.min.y <= r[4]
        && b.min.z <= r[5]
}

pub fn open(path: &Path) -> Result<Cloud, FmtError> {
    let mut c = model::open_las(path)?;
    c.kind = Kind::Copc;
    let (_, info, es) = entries(path)?;
    let mut levels: BTreeMap<i32, (u64, u64)> = BTreeMap::new();
    for e in es.iter().filter(|e| e.point_count > 0) {
        let l = levels.entry(e.key.l).or_default();
        l.0 += 1;
        l.1 += e.point_count as u64;
    }
    let lv: Vec<Value> = levels
        .iter()
        .map(|(l, (n, p))| json!({"level": l, "nodes": n, "points": p, "spacing": ops::num(info.spacing / f64::powi(2.0, *l))}))
        .collect();
    c.info["copc"] = json!({
        "center": [ops::num(info.center_x), ops::num(info.center_y), ops::num(info.center_z)],
        "halfsize": ops::num(info.halfsize),
        "spacing": ops::num(info.spacing),
        "gps_time_range": [ops::num(info.gpstime_minimum), ops::num(info.gpstime_maximum)],
        "hierarchy_entries": es.len(),
        "nodes_with_points": levels.values().map(|v| v.0).sum::<u64>(),
        "depth": levels.keys().max().map(|l| l + 1).unwrap_or(0),
        "levels": lv,
    });
    Ok(c)
}

/// Stream the points of the nodes at levels `<= max_level` intersecting `region`, in file order.
/// Returns (nodes read, nodes with points).
pub fn scan(
    path: &Path,
    ctx: &Ctx,
    max_level: Option<i32>,
    region: Option<[f64; 6]>,
    f: &mut dyn FnMut(&[P]) -> Result<bool, FmtError>,
) -> Result<(u64, u64), FmtError> {
    let (mut r, info, mut es) = entries(path)?;
    es.retain(|e| e.point_count > 0);
    let total = es.len() as u64;
    es.retain(|e| {
        max_level.is_none_or(|m| e.key.l <= m)
            && region.is_none_or(|rg| intersects(&e.key, &info, &rg))
    });
    es.sort_by_key(|e| e.offset);
    let mut read = 0;
    for e in &es {
        ctx.check_deadline()?;
        let pd = r.read_entry(e).map_err(perr)?;
        let pts: Vec<P> = pd
            .points()
            .map(|p| p.map(|p| model::las_point(&p)))
            .collect::<Result<_, _>>()
            .map_err(perr)?;
        read += 1;
        for chunk in pts.chunks(CHUNK) {
            if !f(chunk)? {
                return Ok((read, total));
            }
        }
    }
    Ok((read, total))
}

pub struct LodPlan {
    pub max_level: i32,
    pub points: u64,
    pub depth: i32,
    pub nodes: u64,
}

impl LodPlan {
    pub fn json(&self) -> Value {
        json!({"max_level": self.max_level, "depth": self.depth, "points_read": self.points, "nodes_read": self.nodes})
    }
}

/// The deepest level whose cumulative points (within `region`) fit `budget` (at least level 0).
pub fn plan_lod(path: &Path, region: Option<[f64; 6]>, budget: u64) -> Result<LodPlan, FmtError> {
    let (_, info, es) = entries(path)?;
    let mut per: BTreeMap<i32, (u64, u64)> = BTreeMap::new();
    for e in es
        .iter()
        .filter(|e| e.point_count > 0 && region.is_none_or(|rg| intersects(&e.key, &info, &rg)))
    {
        let l = per.entry(e.key.l).or_default();
        l.0 += e.point_count as u64;
        l.1 += 1;
    }
    let depth = per.keys().max().map(|l| l + 1).unwrap_or(0);
    let (mut level, mut points, mut nodes) = (0, 0, 0);
    let (mut cum, mut cum_nodes) = (0u64, 0u64);
    for (l, (p, n)) in &per {
        cum += p;
        cum_nodes += n;
        if cum > budget && *l > 0 {
            break;
        }
        (level, points, nodes) = (*l, cum, cum_nodes);
    }
    Ok(LodPlan {
        max_level: level,
        points,
        depth,
        nodes,
    })
}

// ---------------------------------------------------------------- writer

/// Octree geometry: cube origin and edge, cell lookup and key packing.
struct Cube {
    min: [f64; 3],
    size: f64,
}

impl Cube {
    fn cell(&self, p: &P, level: u32) -> [u32; 3] {
        let r = (GRID as u32) << level;
        [p.x, p.y, p.z]
            .iter()
            .zip(self.min)
            .map(|(v, m)| (((v - m) / self.size * r as f64).floor().max(0.0) as u32).min(r - 1))
            .collect::<Vec<_>>()
            .try_into()
            .unwrap_or([0; 3])
    }
    fn node(cell: [u32; 3], level: u32) -> VoxelKey {
        VoxelKey {
            l: level as i32,
            x: (cell[0] >> 7) as i32,
            y: (cell[1] >> 7) as i32,
            z: (cell[2] >> 7) as i32,
        }
    }
    fn pack(cell: [u32; 3], level: u32) -> u64 {
        ((level as u64) << 60)
            | ((cell[0] as u64) << 40)
            | ((cell[1] as u64) << 20)
            | cell[2] as u64
    }
}

fn encode(p: &P, out: &mut Vec<u8>) {
    out.extend_from_slice(&p.x.to_le_bytes());
    out.extend_from_slice(&p.y.to_le_bytes());
    out.extend_from_slice(&p.z.to_le_bytes());
    out.extend_from_slice(&p.gps.to_le_bytes());
    out.extend_from_slice(&p.intensity.to_le_bytes());
    out.extend_from_slice(&p.angle.to_le_bytes());
    for c in p.rgb {
        out.extend_from_slice(&c.to_le_bytes());
    }
    out.extend_from_slice(&p.src.to_le_bytes());
    out.extend_from_slice(&[p.class, p.ret, p.nret, p.user, p.flags]);
    out.resize(out.len() + (SPILL_BYTES - 53), 0);
}

fn decode(b: &[u8]) -> P {
    let f64_at = |i: usize| f64::from_le_bytes(b[i..i + 8].try_into().unwrap_or_default());
    let f32_at = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap_or_default());
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    P {
        x: f64_at(0),
        y: f64_at(8),
        z: f64_at(16),
        gps: f64_at(24),
        intensity: f32_at(32),
        angle: f32_at(36),
        rgb: [u16_at(40), u16_at(42), u16_at(44)],
        src: u16_at(46),
        class: b[48],
        ret: b[49],
        nret: b[50],
        user: b[51],
        flags: b[52],
    }
}

enum Tile {
    Mem(Vec<P>),
    File(BufWriter<File>, PathBuf),
}

/// Removes the spill directory on every exit path.
struct SpillDir(PathBuf);
impl Drop for SpillDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct NodeWriter {
    comp: laz::LasZipCompressor<'static, BufWriter<File>>,
    fmt: las::point::Format,
    transforms: las::Vector<las::Transform>,
    iscale: f64,
    entries: Vec<Entry>,
    buf: Vec<u8>,
}

impl NodeWriter {
    fn write(&mut self, key: VoxelKey, pts: &[P]) -> Result<(), FmtError> {
        if pts.is_empty() {
            return Ok(());
        }
        self.buf.clear();
        for p in pts {
            let lp = ops::to_las_point(p, self.iscale, &self.fmt)?;
            lp.into_raw(&self.transforms)
                .map_err(perr)?
                .write_to(&mut self.buf, &self.fmt)
                .map_err(perr)?;
        }
        let start = self.comp.get_mut().stream_position()?;
        self.comp.compress_many(&self.buf)?;
        self.comp.finish_current_chunk()?;
        let end = self.comp.get_mut().stream_position()?;
        self.entries.push(Entry {
            key,
            offset: start,
            byte_size: (end - start) as i32,
            point_count: pts.len() as i32,
        });
        Ok(())
    }
}

fn raw_vlr(user: &str, record_id: u16, desc: &str, data: Vec<u8>, extended: bool) -> las::raw::Vlr {
    let mut u = [0u8; 16];
    u[..user.len()].copy_from_slice(user.as_bytes());
    let mut d = [0u8; 32];
    d[..desc.len().min(32)].copy_from_slice(&desc.as_bytes()[..desc.len().min(32)]);
    let record_length_after_header = if extended {
        las::raw::vlr::RecordLength::Evlr(data.len() as u64)
    } else {
        las::raw::vlr::RecordLength::Vlr(data.len() as u16)
    };
    las::raw::Vlr {
        reserved: 0,
        user_id: u,
        record_id,
        record_length_after_header,
        description: d,
        data,
    }
}

struct InfoVlr {
    center: [f64; 3],
    half: f64,
    spacing: f64,
    root_offset: u64,
    root_size: u64,
    gps: (f64, f64),
}

impl InfoVlr {
    fn bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(160);
        for x in [
            self.center[0],
            self.center[1],
            self.center[2],
            self.half,
            self.spacing,
        ] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.extend_from_slice(&self.root_offset.to_le_bytes());
        v.extend_from_slice(&self.root_size.to_le_bytes());
        v.extend_from_slice(&self.gps.0.to_le_bytes());
        v.extend_from_slice(&self.gps.1.to_le_bytes());
        v.resize(160, 0);
        v
    }
}

/// Write the filtered points of `cloud` as COPC at `out`. Returns a summary (points, depth, nodes).
/// `leaf_points` is the target per leaf node (sets the depth); above `mem_points` tiles spill to temp files.
pub fn write(
    cloud: &Cloud,
    ctx: &Ctx,
    filter: &Filter,
    out: &Path,
    leaf_points: u64,
    mem_points: u64,
) -> Result<Value, FmtError> {
    let (st, _) = ops::stats_pass(cloud, ctx, filter, u64::MAX)?;
    let n = st.n;
    let (lo, hi) = st
        .bounds()
        .ok_or_else(|| FmtError::Args("no points to write".into()))?;
    let center = [
        (lo[0] + hi[0]) / 2.0,
        (lo[1] + hi[1]) / 2.0,
        (lo[2] + hi[2]) / 2.0,
    ];
    let ext = (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f64::max);
    let half = if ext > 0.0 {
        ext / 2.0 * (1.0 + 1e-9) + 1e-9
    } else {
        1.0
    };
    let cube = Cube {
        min: center.map(|c| c - half),
        size: 2.0 * half,
    };
    let leaf = leaf_points.max(1) as f64;
    let depth = if (n as f64) <= leaf {
        0
    } else {
        ((n as f64 / leaf).ln() / 4f64.ln()).ceil() as u32
    }
    .min(12);
    let k = depth.min(2);

    // Header facts.
    let fmt_id = if cloud.schema.rgb { 7 } else { 6 };
    let fmt = las::point::Format::new(fmt_id).map_err(perr)?;
    let t = |i: usize| las::Transform {
        scale: ops::pick_scale(hi[i] - lo[i]),
        offset: lo[i].floor(),
    };
    let transforms = las::Vector {
        x: t(0),
        y: t(1),
        z: t(2),
    };
    let src_header = matches!(cloud.kind, Kind::Las | Kind::Copc)
        .then(|| {
            las::Reader::from_path(&cloud.path)
                .ok()
                .map(|r| r.header().clone())
        })
        .flatten();
    let wkt = src_header
        .as_ref()
        .and_then(|h| h.get_wkt_crs_bytes().map(<[u8]>::to_vec));
    let gps_standard = src_header
        .as_ref()
        .is_some_and(|h| h.gps_time_type() == las::GpsTimeType::Standard);
    let gps = st
        .acc("gps_time")
        .filter(|a| cloud.schema.gps_time && a.min.is_finite())
        .map(|a| (a.min, a.max))
        .unwrap_or((0.0, 0.0));
    let items = laz::LazItemRecordBuilder::default_for_point_format_id(fmt_id, 0).map_err(perr)?;
    let laz_vlr = laz::LazVlrBuilder::new(items)
        .with_variable_chunk_size()
        .build();
    let mut laz_bytes = Vec::new();
    laz_vlr.write_to(&mut laz_bytes)?;
    let mut info = InfoVlr {
        center,
        half,
        spacing: 2.0 * half / GRID,
        root_offset: 0,
        root_size: 0,
        gps,
    };
    let by_return = {
        let mut r = [0u64; 15];
        for ((ret, _), c) in &st.returns {
            if (1..=15).contains(ret) {
                r[*ret as usize - 1] += c;
            }
        }
        r
    };
    let head = |info: &InfoVlr, evlr_start: u64| -> Result<Vec<u8>, FmtError> {
        let mut vlrs = vec![
            raw_vlr("copc", 1, "copc info", info.bytes(), false),
            raw_vlr(
                "laszip encoded",
                22204,
                "laz variable chunks",
                laz_bytes.clone(),
                false,
            ),
        ];
        if let Some(w) = &wkt {
            vlrs.push(raw_vlr(
                "LASF_Projection",
                2112,
                "OGC WKT",
                w.clone(),
                false,
            ));
        }
        let mut b = las::Builder::from((1, 4));
        b.point_format = fmt;
        b.transforms = transforms;
        b.generating_software = "theuth formats-pointcloud".into();
        b.system_identifier = format!("COPC from {}", cloud.kind.id());
        let mut raw = b.into_header().map_err(perr)?.into_raw().map_err(perr)?;
        let vlr_bytes: usize = vlrs.iter().map(|v| 54 + v.data.len()).sum();
        raw.offset_to_point_data = (375 + vlr_bytes) as u32;
        raw.number_of_variable_length_records = vlrs.len() as u32;
        raw.point_data_record_format = fmt_id | 0x80;
        raw.number_of_point_records = 0;
        raw.number_of_points_by_return = [0; 5];
        raw.large_file = Some(las::raw::header::LargeFile {
            number_of_point_records: n,
            number_of_points_by_return: by_return,
        });
        (
            raw.min_x, raw.min_y, raw.min_z, raw.max_x, raw.max_y, raw.max_z,
        ) = (lo[0], lo[1], lo[2], hi[0], hi[1], hi[2]);
        raw.evlr = Some(las::raw::header::Evlr {
            start_of_first_evlr: evlr_start,
            number_of_evlrs: 1,
        });
        raw.global_encoding = 0x10 | u16::from(gps_standard);
        raw.padding.clear();
        let mut v = Vec::new();
        raw.write_to(&mut v).map_err(perr)?;
        for vlr in vlrs {
            vlr.write_to(&mut v).map_err(perr)?;
        }
        Ok(v)
    };

    let mut file = BufWriter::new(File::create(out)?);
    file.write_all(&head(&info, 0)?)?;
    let comp = laz::LasZipCompressor::new(file, laz_vlr.clone()).map_err(perr)?;
    let mut w = NodeWriter {
        comp,
        fmt,
        transforms,
        iscale: ops::intensity_scale(&cloud.schema, &st),
        entries: Vec::new(),
        buf: Vec::new(),
    };
    w.comp.reserve_offset_to_chunk_table()?;

    // Pass 2: upper levels claim grid cells; the rest is bucketed into level-k tiles.
    let spill = n > mem_points;
    let spill_dir = SpillDir(ctx.out_dir.join(format!(
        ".copc-spill-{}-{}",
        std::process::id(),
        out.file_name().and_then(|s| s.to_str()).unwrap_or("out")
    )));
    if spill {
        std::fs::create_dir_all(&spill_dir.0)?;
    }
    let mut occupied: HashSet<u64> = HashSet::new();
    let mut upper: HashMap<VoxelKey, Vec<P>> = HashMap::new();
    let mut tiles: BTreeMap<(i32, i32, i32), Tile> = BTreeMap::new();
    let mut enc = Vec::with_capacity(SPILL_BYTES);
    ops::scan_filtered(cloud, ctx, filter, &mut |pts| {
        'points: for p in pts.iter().filter(|p| filter.matches(p)) {
            for l in 0..k {
                let c = cube.cell(p, l);
                if occupied.insert(Cube::pack(c, l)) {
                    upper.entry(Cube::node(c, l)).or_default().push(*p);
                    continue 'points;
                }
            }
            let t = Cube::node(cube.cell(p, k), k);
            let key = (t.x, t.y, t.z);
            let tile = match tiles.entry(key) {
                std::collections::btree_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::btree_map::Entry::Vacant(v) => v.insert(if spill {
                    let path = spill_dir.0.join(format!("{}-{}-{}.bin", t.x, t.y, t.z));
                    Tile::File(BufWriter::new(File::create(&path)?), path)
                } else {
                    Tile::Mem(Vec::new())
                }),
            };
            match tile {
                Tile::Mem(v) => v.push(*p),
                Tile::File(f, _) => {
                    enc.clear();
                    encode(p, &mut enc);
                    f.write_all(&enc)?;
                }
            }
        }
        Ok(true)
    })?;
    drop(occupied);

    // Each tile: refine levels k..depth (cells within a tile never collide with other tiles).
    for (_, tile) in std::mem::take(&mut tiles) {
        ctx.check_deadline()?;
        let mut remaining = match tile {
            Tile::Mem(v) => v,
            Tile::File(f, path) => {
                drop(f.into_inner().map_err(|e| FmtError::Io(e.into_error()))?);
                let mut bytes = Vec::new();
                File::open(&path)?.read_to_end(&mut bytes)?;
                let _ = std::fs::remove_file(&path);
                bytes
                    .as_chunks::<SPILL_BYTES>()
                    .0
                    .iter()
                    .map(|b| decode(b))
                    .collect()
            }
        };
        let mut nodes: BTreeMap<(i32, i32, i32, i32), Vec<P>> = BTreeMap::new();
        let mut occ: HashSet<u64> = HashSet::new();
        for l in k..=depth {
            let mut next = Vec::new();
            for p in remaining {
                let c = cube.cell(&p, l);
                if l == depth || occ.insert(Cube::pack(c, l)) {
                    let key = Cube::node(c, l);
                    nodes
                        .entry((key.l, key.x, key.y, key.z))
                        .or_default()
                        .push(p);
                } else {
                    next.push(p);
                }
            }
            remaining = next;
        }
        for ((l, x, y, z), pts) in nodes {
            w.write(VoxelKey { l, x, y, z }, &pts)?;
        }
    }
    let mut upper: Vec<(VoxelKey, Vec<P>)> = upper.into_iter().collect();
    upper.sort_by_key(|(k, _)| (k.l, k.x, k.y, k.z));
    for (key, pts) in upper {
        w.write(key, &pts)?;
    }
    w.comp.done()?;
    let mut entries = w.entries;
    let mut file = w.comp.into_inner();

    // Hierarchy: every node with points plus its (possibly empty) ancestors, one root page.
    let mut have: HashSet<(i32, i32, i32, i32)> = entries
        .iter()
        .map(|e| (e.key.l, e.key.x, e.key.y, e.key.z))
        .collect();
    for i in 0..entries.len() {
        let mut key = entries[i].key;
        while key.l > 0 {
            key = key.parent();
            if have.insert((key.l, key.x, key.y, key.z)) {
                entries.push(Entry {
                    key,
                    offset: 0,
                    byte_size: 0,
                    point_count: 0,
                });
            }
        }
    }
    let written: u64 = entries.iter().map(|e| e.point_count.max(0) as u64).sum();
    let mut page = Vec::with_capacity(entries.len() * 32);
    for e in &entries {
        for v in [e.key.l, e.key.x, e.key.y, e.key.z] {
            page.extend_from_slice(&v.to_le_bytes());
        }
        page.extend_from_slice(&e.offset.to_le_bytes());
        page.extend_from_slice(&e.byte_size.to_le_bytes());
        page.extend_from_slice(&e.point_count.to_le_bytes());
    }
    let evlr_start = file.stream_position()?;
    info.root_offset = evlr_start + 60;
    info.root_size = page.len() as u64;
    raw_vlr("copc", 1000, "EPT hierarchy", page, true)
        .write_to(&mut file)
        .map_err(perr)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&head(&info, evlr_start)?)?;
    file.flush()?;
    drop(file);
    drop(spill_dir);

    if written != n {
        return Err(FmtError::Other(format!(
            "COPC writer wrote {written} of {n} points"
        )));
    }
    let levels = entries
        .iter()
        .filter(|e| e.point_count > 0)
        .map(|e| e.key.l)
        .max()
        .map(|l| l + 1)
        .unwrap_or(0);
    Ok(json!({
        "points": written,
        "depth": levels,
        "nodes": entries.iter().filter(|e| e.point_count > 0).count(),
        "hierarchy_entries": entries.len(),
        "spilled": spill,
        "point_format": fmt_id,
        "spacing": ops::num(2.0 * half / GRID),
    }))
}
