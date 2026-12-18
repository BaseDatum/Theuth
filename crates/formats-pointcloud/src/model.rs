//! A uniform, streamed view of every supported point-cloud format.
//!
//! Each reader yields chunks of [`P`] so the ops never hold a whole cloud; the [`Schema`] says which
//! attributes are meaningful for the source.

use formats::{Ctx, FmtError};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Points per streamed chunk.
pub const CHUNK: usize = 65_536;
/// PLY payloads are parsed whole by `ply-rs-bw`; above this vertex count we refuse instead of exhausting memory.
pub const PLY_MAX_POINTS: usize = 40_000_000;

/// One point with every attribute the supported formats carry. Absent attributes stay at their default.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct P {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    /// Native intensity value (LAS: u16 counts; E57: normalised 0..1; PLY/PCD: as stored).
    pub intensity: f32,
    /// 16-bit colour channels (8-bit sources are scaled by 257).
    pub rgb: [u16; 3],
    pub class: u8,
    pub ret: u8,
    pub nret: u8,
    pub gps: f64,
    /// LAS point source id, or the E57 scan index.
    pub src: u16,
    pub user: u8,
    pub angle: f32,
    /// LAS flag bits ([`flag`]): synthetic, key-point, withheld, overlap, edge, scan direction.
    pub flags: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Las,
    Copc,
    E57,
    Ply,
    Pcd,
    Xyz,
    Pts,
}

impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Kind::Las => "las",
            Kind::Copc => "copc",
            Kind::E57 => "e57",
            Kind::Ply => "ply",
            Kind::Pcd => "pcd",
            Kind::Xyz => "xyz",
            Kind::Pts => "pts",
        }
    }
}

/// Which attributes of [`P`] the source actually carries.
#[derive(Clone, Debug, Default)]
pub struct Schema {
    pub intensity: bool,
    pub rgb: bool,
    pub classification: bool,
    pub returns: bool,
    pub gps_time: bool,
    /// Name of the `src` attribute when present: "point_source_id" (LAS) or "scan_index" (E57).
    pub src: Option<&'static str>,
    pub user_data: bool,
    pub scan_angle: bool,
    /// Intensity is normalised to 0..1 (E57 simple reader).
    pub intensity_normalized: bool,
}

/// Attribute names in output order.
pub const ALL_ATTRS: &[&str] = &[
    "intensity",
    "red",
    "green",
    "blue",
    "classification",
    "return_number",
    "number_of_returns",
    "gps_time",
    "point_source_id",
    "scan_index",
    "user_data",
    "scan_angle",
];

impl Schema {
    pub fn has(&self, name: &str) -> bool {
        match name {
            "x" | "y" | "z" => true,
            "intensity" => self.intensity,
            "red" | "green" | "blue" => self.rgb,
            "classification" => self.classification,
            "return_number" | "number_of_returns" => self.returns,
            "gps_time" => self.gps_time,
            "point_source_id" | "scan_index" => self.src == Some(name),
            "user_data" => self.user_data,
            "scan_angle" => self.scan_angle,
            _ => false,
        }
    }

    /// Present non-coordinate attributes.
    pub fn attrs(&self) -> Vec<&'static str> {
        ALL_ATTRS.iter().copied().filter(|a| self.has(a)).collect()
    }

    /// "x","y","z" followed by the present attributes.
    pub fn columns(&self) -> Vec<&'static str> {
        let mut c = vec!["x", "y", "z"];
        c.extend(self.attrs());
        c
    }
}

/// The value of a named attribute.
pub fn attr(p: &P, name: &str) -> f64 {
    match name {
        "x" => p.x,
        "y" => p.y,
        "z" => p.z,
        "intensity" => p.intensity as f64,
        "red" => p.rgb[0] as f64,
        "green" => p.rgb[1] as f64,
        "blue" => p.rgb[2] as f64,
        "classification" => p.class as f64,
        "return_number" => p.ret as f64,
        "number_of_returns" => p.nret as f64,
        "gps_time" => p.gps,
        "point_source_id" | "scan_index" => p.src as f64,
        "user_data" => p.user as f64,
        "scan_angle" => p.angle as f64,
        _ => f64::NAN,
    }
}

/// An opened cloud: header-level facts, no points.
pub struct Cloud {
    pub kind: Kind,
    pub path: PathBuf,
    /// Points the source declares (E57: sum over scans; may include invalid points that are skipped).
    pub count: u64,
    pub schema: Schema,
    /// Bounds from the header, when the format stores them.
    pub header_bounds: Option<([f64; 3], [f64; 3])>,
    /// Format-specific header facts for `inspect`.
    pub info: Value,
    /// CRS facts, when the format stores any.
    pub crs: Value,
}

fn perr<E: std::fmt::Display>(e: E) -> FmtError {
    FmtError::Parse(e.to_string())
}

pub fn open(kind: Kind, path: &Path) -> Result<Cloud, FmtError> {
    match kind {
        Kind::Las => open_las(path),
        Kind::Copc => crate::copc::open(path),
        Kind::E57 => open_e57(path),
        Kind::Ply => open_ply(path),
        Kind::Pcd => open_pcd(path),
        Kind::Xyz | Kind::Pts => crate::text::open(kind, path),
    }
}

/// Stream every point in chunks. `f` returns `false` to stop early.
pub fn scan(
    cloud: &Cloud,
    ctx: &Ctx,
    f: &mut dyn FnMut(&[P]) -> Result<bool, FmtError>,
) -> Result<(), FmtError> {
    match cloud.kind {
        Kind::Las => scan_las(&cloud.path, ctx, &mut |pts, _| f(pts)),
        Kind::Copc => crate::copc::scan(&cloud.path, ctx, None, None, f).map(|_| ()),
        Kind::E57 => scan_e57(&cloud.path, ctx, f),
        Kind::Ply => scan_ply(&cloud.path, ctx, f),
        Kind::Pcd => scan_pcd(cloud, ctx, f),
        Kind::Xyz | Kind::Pts => crate::text::scan(cloud, ctx, f),
    }
}

// ---------------------------------------------------------------- LAS / LAZ

pub fn las_point(p: &las::Point) -> P {
    let mut flags = 0u8;
    for (on, bit) in [
        (p.is_synthetic, flag::SYNTHETIC),
        (p.is_key_point, flag::KEY_POINT),
        (p.is_withheld, flag::WITHHELD),
        (p.is_overlap, flag::OVERLAP),
        (p.is_edge_of_flight_line, flag::EDGE),
        (
            p.scan_direction == las::point::ScanDirection::LeftToRight,
            flag::LEFT_TO_RIGHT,
        ),
    ] {
        if on {
            flags |= bit;
        }
    }
    P {
        x: p.x,
        y: p.y,
        z: p.z,
        intensity: p.intensity as f32,
        rgb: p
            .color
            .map(|c| [c.red, c.green, c.blue])
            .unwrap_or_default(),
        class: u8::from(p.classification),
        ret: p.return_number,
        nret: p.number_of_returns,
        gps: p.gps_time.unwrap_or(0.0),
        src: p.point_source_id,
        user: p.user_data,
        angle: p.scan_angle,
        flags,
    }
}

/// Bits of [`P::flags`].
pub mod flag {
    pub const SYNTHETIC: u8 = 1;
    pub const KEY_POINT: u8 = 2;
    pub const WITHHELD: u8 = 4;
    pub const OVERLAP: u8 = 8;
    pub const EDGE: u8 = 16;
    pub const LEFT_TO_RIGHT: u8 = 32;
}

/// Chunk callback for [`scan_las`]: converted points plus the original records; `false` stops.
pub type LasChunkFn<'a> = dyn FnMut(&[P], &[las::Point]) -> Result<bool, FmtError> + 'a;

/// Stream LAS/LAZ points; the callback also gets the original `las::Point`s (for lossless copies).
pub fn scan_las(path: &Path, ctx: &Ctx, f: &mut LasChunkFn<'_>) -> Result<(), FmtError> {
    let mut reader = las::Reader::from_path(path).map_err(perr)?;
    let mut pd = las::PointDataBuilder::new()
        .for_header(reader.header())
        .build();
    let mut buf = Vec::with_capacity(CHUNK);
    let mut raw = Vec::with_capacity(CHUNK);
    loop {
        ctx.check_deadline()?;
        let n = reader.fill_points(CHUNK as u64, &mut pd).map_err(perr)?;
        if n == 0 {
            return Ok(());
        }
        buf.clear();
        raw.clear();
        for p in pd.points() {
            let p = p.map_err(perr)?;
            buf.push(las_point(&p));
            raw.push(p);
        }
        if !f(&buf, &raw)? {
            return Ok(());
        }
    }
}

fn las_crs(h: &las::Header) -> Value {
    let mut crs = serde_json::Map::new();
    if let Some(bytes) = h.get_wkt_crs_bytes() {
        let wkt = String::from_utf8_lossy(bytes)
            .trim_end_matches('\0')
            .trim()
            .to_string();
        if let Some(code) = wkt_epsg(&wkt) {
            crs.insert("epsg".into(), json!(code));
        }
        if let Some(name) = wkt_name(&wkt) {
            crs.insert("name".into(), json!(name));
        }
        crs.insert("wkt".into(), json!(wkt));
    }
    if let Ok(Some(gt)) = h.get_geotiff_crs() {
        let mut g = serde_json::Map::new();
        if let Some(v) = gt.get_projected_crs_geo_key_value() {
            g.insert("projected_epsg".into(), json!(v));
        }
        if let Some(v) = gt.get_geodetic_crs_geo_key_value() {
            g.insert("geodetic_epsg".into(), json!(v));
        }
        if let Some(v) = gt.get_vertical_crs_geo_key_value() {
            g.insert("vertical_epsg".into(), json!(v));
        }
        if let Some(v) = gt.get_gt_model_type_geo_key_value() {
            g.insert(
                "model_type".into(),
                json!(match v {
                    1 => "projected",
                    2 => "geographic",
                    3 => "geocentric",
                    _ => "other",
                }),
            );
        }
        g.insert("keys".into(), json!(gt.entries.len()));
        if !crs.contains_key("epsg") {
            let code = g
                .get("projected_epsg")
                .or_else(|| g.get("geodetic_epsg"))
                .cloned();
            if let Some(code) =
                code.filter(|c| c.as_u64().is_some_and(|c| (1024..32767).contains(&c)))
            {
                crs.insert("epsg".into(), code);
            }
        }
        crs.insert("geotiff".into(), Value::Object(g));
    }
    if crs.is_empty() {
        Value::Null
    } else {
        Value::Object(crs)
    }
}

/// The last `AUTHORITY["EPSG","n"]` / `ID["EPSG",n]` of a WKT: the CRS itself, not a component.
fn wkt_epsg(wkt: &str) -> Option<u32> {
    let mut best = None;
    for key in ["AUTHORITY[\"EPSG\",", "ID[\"EPSG\","] {
        if let Some(i) = wkt.rfind(key) {
            let rest = wkt[i + key.len()..].trim_start_matches(['"', ' ']);
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u32>()
                && best.is_none_or(|(pos, _)| i > pos)
            {
                best = Some((i, n));
            }
        }
    }
    best.map(|(_, n)| n)
}

fn wkt_name(wkt: &str) -> Option<String> {
    let start = wkt.find("[\"")? + 2;
    let end = wkt[start..].find('"')? + start;
    Some(wkt[start..end].to_string())
}

pub fn open_las(path: &Path) -> Result<Cloud, FmtError> {
    let reader = las::Reader::from_path(path).map_err(perr)?;
    let h = reader.header();
    let pf = h.point_format();
    let t = h.transforms();
    let b = h.bounds();
    let v = h.version();
    let max_ret = if pf.is_extended { 15 } else { 5 };
    let by_return: Vec<u64> = (1..=max_ret)
        .map(|n| h.number_of_points_by_return(n).unwrap_or(0))
        .collect();
    let vlrs = |list: &[las::Vlr]| -> Vec<Value> {
        list.iter()
            .map(|v| {
                json!({"user_id": v.user_id, "record_id": v.record_id, "description": v.description, "bytes": v.data.len()})
            })
            .collect()
    };
    let info = json!({
        "version": format!("{}.{}", v.major, v.minor),
        "point_format": pf.to_u8().ok(),
        "compressed": pf.is_compressed,
        "point_record_bytes": pf.len(),
        "extra_bytes_per_point": pf.extra_bytes,
        "system_identifier": h.system_identifier(),
        "generating_software": h.generating_software(),
        "creation_date": h.date().map(|d| d.to_string()),
        "file_source_id": h.file_source_id(),
        "guid": h.guid().to_string(),
        "gps_time_type": format!("{:?}", h.gps_time_type()),
        "scale": [t.x.scale, t.y.scale, t.z.scale],
        "offset": [t.x.offset, t.y.offset, t.z.offset],
        "points_by_return": by_return,
        "vlrs": vlrs(h.vlrs()),
        "evlrs": vlrs(h.evlrs()),
    });
    let schema = Schema {
        intensity: true,
        rgb: pf.has_color,
        classification: true,
        returns: true,
        gps_time: pf.has_gps_time,
        src: Some("point_source_id"),
        user_data: true,
        scan_angle: true,
        intensity_normalized: false,
    };
    Ok(Cloud {
        kind: Kind::Las,
        path: path.to_path_buf(),
        count: h.number_of_points(),
        schema,
        header_bounds: Some(([b.min.x, b.min.y, b.min.z], [b.max.x, b.max.y, b.max.z])),
        crs: las_crs(h),
        info,
    })
}

// ---------------------------------------------------------------- E57

fn open_e57(path: &Path) -> Result<Cloud, FmtError> {
    let reader = e57::E57Reader::from_file(path).map_err(perr)?;
    let pcs = reader.pointclouds();
    let images = reader.images();
    let mut schema = Schema {
        src: Some("scan_index"),
        intensity_normalized: true,
        ..Schema::default()
    };
    let mut count = 0u64;
    let mut bmin = [f64::INFINITY; 3];
    let mut bmax = [f64::NEG_INFINITY; 3];
    let mut all_bounds = !pcs.is_empty();
    let mut scans = Vec::new();
    for (i, pc) in pcs.iter().enumerate() {
        count += pc.records;
        schema.intensity |= pc.has_intensity();
        schema.rgb |= pc.has_color();
        let fields: Vec<String> = pc
            .prototype
            .iter()
            .map(|r| format!("{:?}", r.name))
            .collect();
        let cb = pc.cartesian_bounds.as_ref();
        // Header bounds are in the scan's own frame; only usable when there is no pose.
        match cb {
            Some(b) if pc.transform.is_none() => {
                let lo = [b.x_min, b.y_min, b.z_min];
                let hi = [b.x_max, b.y_max, b.z_max];
                for k in 0..3 {
                    match (lo[k], hi[k]) {
                        (Some(l), Some(h)) => {
                            bmin[k] = bmin[k].min(l);
                            bmax[k] = bmax[k].max(h);
                        }
                        _ => all_bounds = false,
                    }
                }
            }
            _ => all_bounds = false,
        }
        scans.push(json!({
            "index": i,
            "name": pc.name,
            "guid": pc.guid,
            "description": pc.description,
            "records": pc.records,
            "fields": fields,
            "has_cartesian": pc.has_cartesian(),
            "has_spherical": pc.has_spherical(),
            "has_color": pc.has_color(),
            "has_intensity": pc.has_intensity(),
            "has_row_column": pc.has_row_column(),
            "has_return": pc.has_return(),
            "has_timestamp": pc.has_timestamp(),
            "cartesian_bounds": cb.map(|b| json!({"min": [b.x_min, b.y_min, b.z_min], "max": [b.x_max, b.y_max, b.z_max]})),
            "pose": pc.transform.as_ref().map(|t| json!({
                "rotation_wxyz": [t.rotation.w, t.rotation.x, t.rotation.y, t.rotation.z],
                "translation": [t.translation.x, t.translation.y, t.translation.z],
            })),
            "sensor": {
                "vendor": pc.sensor_vendor, "model": pc.sensor_model, "serial": pc.sensor_serial,
                "sw_version": pc.sensor_sw_version, "hw_version": pc.sensor_hw_version, "fw_version": pc.sensor_fw_version,
            },
            "acquisition_start_gps": pc.acquisition_start.as_ref().map(|d| d.gps_time),
            "temperature": pc.temperature,
            "humidity": pc.humidity,
            "atmospheric_pressure": pc.atmospheric_pressure,
        }));
    }
    let imgs: Vec<Value> = images
        .iter()
        .enumerate()
        .map(|(i, im)| e57_image_json(i, im))
        .collect();
    let coord = reader.coordinate_metadata().map(str::to_string);
    let crs = match &coord {
        Some(c) if !c.trim().is_empty() => {
            let mut m = json!({"coordinate_metadata": c});
            if let Some(code) = wkt_epsg(c) {
                m["epsg"] = json!(code);
            }
            m
        }
        _ => Value::Null,
    };
    let info = json!({
        "format_name": reader.format_name(),
        "guid": reader.guid(),
        "library_version": reader.library_version(),
        "creation_gps_time": reader.creation().map(|d| d.gps_time),
        "extensions": reader.extensions().iter().map(|e| json!({"namespace": e.namespace, "url": e.url})).collect::<Vec<_>>(),
        "scan_count": pcs.len(),
        "image_count": images.len(),
        "scans": scans,
        "images": imgs,
    });
    Ok(Cloud {
        kind: Kind::E57,
        path: path.to_path_buf(),
        count,
        schema,
        header_bounds: (all_bounds && count > 0).then_some((bmin, bmax)),
        info,
        crs,
    })
}

fn e57_image_json(i: usize, im: &e57::Image) -> Value {
    use e57::Projection;
    let (proj, w, h, fmt) = match &im.projection {
        Some(Projection::Pinhole(p)) => (
            "pinhole",
            Some(p.properties.width),
            Some(p.properties.height),
            Some(&p.blob.format),
        ),
        Some(Projection::Spherical(p)) => (
            "spherical",
            Some(p.properties.width),
            Some(p.properties.height),
            Some(&p.blob.format),
        ),
        Some(Projection::Cylindrical(p)) => (
            "cylindrical",
            Some(p.properties.width),
            Some(p.properties.height),
            Some(&p.blob.format),
        ),
        None => match &im.visual_reference {
            Some(v) => (
                "visual_reference",
                Some(v.properties.width),
                Some(v.properties.height),
                Some(&v.blob.format),
            ),
            None => ("none", None, None, None),
        },
    };
    json!({
        "index": i,
        "name": im.name,
        "guid": im.guid,
        "description": im.description,
        "pointcloud_guid": im.pointcloud_guid,
        "projection": proj,
        "width": w,
        "height": h,
        "encoding": fmt.map(|f| format!("{f:?}").to_lowercase()),
        "has_visual_reference": im.visual_reference.is_some(),
        "sensor": {"vendor": im.sensor_vendor, "model": im.sensor_model, "serial": im.sensor_serial},
    })
}

/// Write every E57 image blob (projected image, else visual reference) to `ctx.out_dir`.
pub fn e57_extract_images(path: &Path, ctx: &Ctx) -> Result<Vec<PathBuf>, FmtError> {
    use e57::{ImageFormat, Projection};
    let mut reader = e57::E57Reader::from_file(path).map_err(perr)?;
    let mut out = Vec::new();
    for (i, im) in reader.images().iter().enumerate() {
        ctx.check_deadline()?;
        let blob = match &im.projection {
            Some(Projection::Pinhole(p)) => Some(&p.blob),
            Some(Projection::Spherical(p)) => Some(&p.blob),
            Some(Projection::Cylindrical(p)) => Some(&p.blob),
            None => im.visual_reference.as_ref().map(|v| &v.blob),
        };
        let Some(blob) = blob else { continue };
        let ext = match blob.format {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
        };
        let stem: String = im
            .name
            .clone()
            .unwrap_or_else(|| format!("image-{i}"))
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let p = ctx.out_path(&stem, ext);
        let mut f = std::io::BufWriter::new(std::fs::File::create(&p)?);
        reader.blob(&blob.data, &mut f).map_err(perr)?;
        out.push(p);
    }
    Ok(out)
}

fn scan_e57(
    path: &Path,
    ctx: &Ctx,
    f: &mut dyn FnMut(&[P]) -> Result<bool, FmtError>,
) -> Result<(), FmtError> {
    use e57::CartesianCoordinate;
    let mut reader = e57::E57Reader::from_file(path).map_err(perr)?;
    let pcs = reader.pointclouds();
    let mut buf = Vec::with_capacity(CHUNK);
    for (i, pc) in pcs.iter().enumerate() {
        let iter = reader.pointcloud_simple(pc).map_err(perr)?;
        for p in iter {
            let p = p.map_err(perr)?;
            let CartesianCoordinate::Valid { x, y, z } = p.cartesian else {
                continue;
            };
            let rgb = p
                .color
                .map(|c| {
                    [c.red, c.green, c.blue].map(|v| (v.clamp(0.0, 1.0) * 65535.0).round() as u16)
                })
                .unwrap_or_default();
            buf.push(P {
                x,
                y,
                z,
                intensity: p.intensity.unwrap_or(0.0),
                rgb,
                src: i as u16,
                ..P::default()
            });
            if buf.len() == CHUNK {
                ctx.check_deadline()?;
                if !f(&buf)? {
                    return Ok(());
                }
                buf.clear();
            }
        }
    }
    if !buf.is_empty() {
        f(&buf)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- PLY

struct PlyVertex(P);
struct PlySkip;

impl ply_rs_bw::ply::PropertyAccess for PlySkip {
    fn new() -> Self {
        PlySkip
    }
}

fn prop_f64(p: &ply_rs_bw::ply::Property) -> Option<f64> {
    use ply_rs_bw::ply::Property as Pr;
    Some(match p {
        Pr::Char(v) => *v as f64,
        Pr::UChar(v) => *v as f64,
        Pr::Short(v) => *v as f64,
        Pr::UShort(v) => *v as f64,
        Pr::Int(v) => *v as f64,
        Pr::UInt(v) => *v as f64,
        Pr::Float(v) => *v as f64,
        Pr::Double(v) => *v,
        _ => return None,
    })
}

/// A colour channel scaled to 16 bits from its PLY storage type.
fn prop_color16(p: &ply_rs_bw::ply::Property) -> Option<u16> {
    use ply_rs_bw::ply::Property as Pr;
    Some(match p {
        Pr::UChar(v) => *v as u16 * 257,
        Pr::Char(v) => (*v).max(0) as u16 * 257,
        Pr::UShort(v) => *v,
        Pr::Float(v) => (v.clamp(0.0, 1.0) * 65535.0).round() as u16,
        Pr::Double(v) => (v.clamp(0.0, 1.0) * 65535.0).round() as u16,
        other => prop_f64(other)?.clamp(0.0, 255.0) as u16 * 257,
    })
}

fn ply_channel(name: &str) -> Option<usize> {
    match name {
        "red" | "r" | "diffuse_red" => Some(0),
        "green" | "g" | "diffuse_green" => Some(1),
        "blue" | "b" | "diffuse_blue" => Some(2),
        _ => None,
    }
}

impl ply_rs_bw::ply::PropertyAccess for PlyVertex {
    fn new() -> Self {
        PlyVertex(P::default())
    }
    fn set_property(
        &mut self,
        name: &str,
        prop: ply_rs_bw::ply::Property,
    ) -> ply_rs_bw::ply::PropertyAccessResult {
        use ply_rs_bw::ply::PropertyAccessResult as R;
        let p = &mut self.0;
        if let Some(ch) = ply_channel(name) {
            if let Some(c) = prop_color16(&prop) {
                p.rgb[ch] = c;
                return R::Set;
            }
            return R::Ignored;
        }
        let Some(v) = prop_f64(&prop) else {
            return R::Ignored;
        };
        match name {
            "x" => p.x = v,
            "y" => p.y = v,
            "z" => p.z = v,
            "intensity" | "scalar_intensity" | "scalar_Intensity" => p.intensity = v as f32,
            "classification" | "class" | "scalar_classification" | "scalar_Classification" => {
                p.class = v as u8
            }
            "gps_time" | "scalar_gps_time" | "scalar_GpsTime" => p.gps = v,
            "return_number" | "scalar_return_number" => p.ret = v as u8,
            "number_of_returns" | "scalar_number_of_returns" => p.nret = v as u8,
            _ => return R::Ignored,
        }
        R::Set
    }
}

fn ply_header(path: &Path) -> Result<ply_rs_bw::ply::Header, FmtError> {
    let f = std::fs::File::open(path)?;
    let mut r = ply_rs_bw::parser::Reader::new(std::io::BufReader::new(f));
    ply_rs_bw::parser::Parser::<PlySkip>::new()
        .read_header(&mut r)
        .map_err(perr)
}

fn open_ply(path: &Path) -> Result<Cloud, FmtError> {
    let h = ply_header(path)?;
    let vertex = h
        .elements
        .get("vertex")
        .ok_or_else(|| FmtError::Parse("PLY has no `vertex` element".into()))?;
    let names: Vec<&str> = vertex.properties.keys().map(String::as_str).collect();
    let has = |opts: &[&str]| names.iter().any(|n| opts.contains(n));
    for c in ["x", "y", "z"] {
        if !names.contains(&c) {
            return Err(FmtError::Parse(format!("PLY vertex element lacks `{c}`")));
        }
    }
    let schema = Schema {
        intensity: has(&["intensity", "scalar_intensity", "scalar_Intensity"]),
        rgb: names.iter().any(|n| ply_channel(n).is_some()),
        classification: has(&[
            "classification",
            "class",
            "scalar_classification",
            "scalar_Classification",
        ]),
        returns: has(&["return_number", "scalar_return_number"]),
        gps_time: has(&["gps_time", "scalar_gps_time", "scalar_GpsTime"]),
        ..Schema::default()
    };
    let elements: Vec<Value> = h
        .elements
        .values()
        .map(|e| {
            json!({
                "name": e.name,
                "count": e.count,
                "properties": e.properties.values().map(|p| json!({"name": p.name, "type": format!("{:?}", p.data_type)})).collect::<Vec<_>>(),
            })
        })
        .collect();
    let info = json!({
        "encoding": format!("{:?}", h.encoding),
        "version": format!("{}.{}", h.version.major, h.version.minor),
        "comments": h.comments,
        "obj_info": h.obj_infos,
        "elements": elements,
        "faces": h.elements.get("face").map(|e| e.count).unwrap_or(0),
    });
    Ok(Cloud {
        kind: Kind::Ply,
        path: path.to_path_buf(),
        count: vertex.count as u64,
        schema,
        header_bounds: None,
        info,
        crs: Value::Null,
    })
}

fn scan_ply(
    path: &Path,
    ctx: &Ctx,
    f: &mut dyn FnMut(&[P]) -> Result<bool, FmtError>,
) -> Result<(), FmtError> {
    use ply_rs_bw::parser::{Parser, Reader};
    let file = std::fs::File::open(path)?;
    let mut r = Reader::new(std::io::BufReader::new(file));
    let header = Parser::<PlySkip>::new().read_header(&mut r).map_err(perr)?;
    for el in header.elements.values() {
        if el.name != "vertex" {
            Parser::<PlySkip>::new()
                .read_payload_for_element(&mut r, el, &header)
                .map_err(perr)?;
            continue;
        }
        if el.count > PLY_MAX_POINTS {
            return Err(FmtError::TooLarge(format!(
                "PLY vertex count {} exceeds {PLY_MAX_POINTS} (the PLY parser holds the payload in memory)",
                el.count
            )));
        }
        let verts = Parser::<PlyVertex>::new()
            .read_payload_for_element(&mut r, el, &header)
            .map_err(perr)?;
        let pts: Vec<P> = verts.into_iter().map(|v| v.0).collect();
        for chunk in pts.chunks(CHUNK) {
            ctx.check_deadline()?;
            if !f(chunk)? {
                break;
            }
        }
        return Ok(());
    }
    Ok(())
}

// ---------------------------------------------------------------- PCD

fn pcd_kind(k: pcd_rs::ValueKind) -> &'static str {
    use pcd_rs::ValueKind as K;
    match k {
        K::U8 => "u8",
        K::U16 => "u16",
        K::U32 => "u32",
        K::U64 => "u64",
        K::I8 => "i8",
        K::I16 => "i16",
        K::I32 => "i32",
        K::I64 => "i64",
        K::F32 => "f32",
        K::F64 => "f64",
    }
}

fn field_f64(f: &pcd_rs::Field) -> f64 {
    use pcd_rs::Field as F;
    let v = match f {
        F::I8(v) => v.first().map(|x| *x as f64),
        F::I16(v) => v.first().map(|x| *x as f64),
        F::I32(v) => v.first().map(|x| *x as f64),
        F::I64(v) => v.first().map(|x| *x as f64),
        F::U8(v) => v.first().map(|x| *x as f64),
        F::U16(v) => v.first().map(|x| *x as f64),
        F::U32(v) => v.first().map(|x| *x as f64),
        F::U64(v) => v.first().map(|x| *x as f64),
        F::F32(v) => v.first().map(|x| *x as f64),
        F::F64(v) => v.first().copied(),
    };
    v.unwrap_or(f64::NAN)
}

/// PCL packs rgb/rgba as 0x00RRGGBB in a float's (or u32's) bits.
fn field_packed_rgb(f: &pcd_rs::Field) -> Option<[u16; 3]> {
    use pcd_rs::Field as F;
    let bits = match f {
        F::F32(v) => v.first()?.to_bits(),
        F::U32(v) => *v.first()?,
        F::I32(v) => *v.first()? as u32,
        _ => return None,
    };
    Some([(bits >> 16) & 255, (bits >> 8) & 255, bits & 255].map(|c| c as u16 * 257))
}

#[derive(Default)]
struct PcdCols {
    x: Option<usize>,
    y: Option<usize>,
    z: Option<usize>,
    rgb: Option<usize>,
    intensity: Option<usize>,
    label: Option<usize>,
    gps: Option<usize>,
}

fn pcd_cols(meta: &pcd_rs::PcdMeta) -> PcdCols {
    let mut c = PcdCols::default();
    for (i, f) in meta.field_defs.fields.iter().enumerate() {
        match f.name.to_ascii_lowercase().as_str() {
            "x" => c.x = Some(i),
            "y" => c.y = Some(i),
            "z" => c.z = Some(i),
            "rgb" | "rgba" => c.rgb = Some(i),
            "intensity" | "i" => c.intensity = Some(i),
            "label" | "classification" | "class" => c.label = Some(i),
            "t" | "timestamp" | "time" | "gps_time" => c.gps = Some(i),
            _ => {}
        }
    }
    c
}

fn open_pcd(path: &Path) -> Result<Cloud, FmtError> {
    let meta = pcd_rs::PcdMeta::from_path(path).map_err(perr)?;
    let c = pcd_cols(&meta);
    if c.x.is_none() || c.y.is_none() || c.z.is_none() {
        return Err(FmtError::Parse("PCD has no x/y/z fields".into()));
    }
    let schema = Schema {
        intensity: c.intensity.is_some(),
        rgb: c.rgb.is_some(),
        classification: c.label.is_some(),
        gps_time: c.gps.is_some(),
        ..Schema::default()
    };
    let vp = &meta.viewpoint;
    let info = json!({
        "version": meta.version,
        "data": format!("{:?}", meta.data).to_lowercase(),
        "width": meta.width,
        "height": meta.height,
        "organized": meta.height > 1,
        "viewpoint": {"translation": [vp.tx, vp.ty, vp.tz], "rotation_wxyz": [vp.qw, vp.qx, vp.qy, vp.qz]},
        "fields": meta.field_defs.fields.iter().map(|f| json!({"name": f.name, "type": pcd_kind(f.kind), "count": f.count})).collect::<Vec<_>>(),
    });
    Ok(Cloud {
        kind: Kind::Pcd,
        path: path.to_path_buf(),
        count: meta.num_points,
        schema,
        header_bounds: None,
        info,
        crs: Value::Null,
    })
}

fn scan_pcd(
    cloud: &Cloud,
    ctx: &Ctx,
    f: &mut dyn FnMut(&[P]) -> Result<bool, FmtError>,
) -> Result<(), FmtError> {
    let reader = pcd_rs::DynReader::open(&cloud.path).map_err(perr)?;
    let c = pcd_cols(reader.meta());
    let (xi, yi, zi) = (c.x.unwrap_or(0), c.y.unwrap_or(1), c.z.unwrap_or(2));
    let mut buf = Vec::with_capacity(CHUNK);
    for rec in reader {
        let rec = rec.map_err(perr)?;
        let fs = &rec.0;
        let get = |i: usize| fs.get(i).map(field_f64).unwrap_or(f64::NAN);
        let (x, y, z) = (get(xi), get(yi), get(zi));
        // PCL marks missing points (organised clouds) with NaN coordinates.
        if !(x.is_finite() && y.is_finite() && z.is_finite()) {
            continue;
        }
        let mut p = P {
            x,
            y,
            z,
            ..P::default()
        };
        if let Some(i) = c.rgb {
            p.rgb = fs.get(i).and_then(field_packed_rgb).unwrap_or_default();
        }
        if let Some(i) = c.intensity {
            p.intensity = get(i) as f32;
        }
        if let Some(i) = c.label {
            p.class = get(i).clamp(0.0, 255.0) as u8;
        }
        if let Some(i) = c.gps {
            p.gps = get(i);
        }
        buf.push(p);
        if buf.len() == CHUNK {
            ctx.check_deadline()?;
            if !f(&buf)? {
                return Ok(());
            }
            buf.clear();
        }
    }
    if !buf.is_empty() {
        f(&buf)?;
    }
    Ok(())
}
