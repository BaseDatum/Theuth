//! Shared helpers for the imported scene formats (PLY mesh, OFF, 3DS, AMF, COLLADA, FBX, USD, VRML, X3D):
//! bounded reads (gzip and zip members inflate under absolute and ratio caps), axis and unit conversion to the
//! Z-up [`Scene`], 4×4 transforms and polygon triangulation.

use std::io::Read;
use std::path::Path;

use formats::FmtError;

use crate::meshio::MAX_MESH_FILE;
use crate::model::Scene;

/// Inflated payloads (gzip streams, zip members) stop here.
pub const MAX_INFLATED: u64 = 1 << 30;
/// An inflated payload may be at most this many times its compressed size (plus 1 MiB of slack).
pub const MAX_RATIO: u64 = 200;

/// The whole file, gunzipped when it starts with the gzip magic; refuses files above [`MAX_MESH_FILE`] and
/// inflated payloads above [`MAX_INFLATED`] or [`MAX_RATIO`]× the compressed size.
pub fn read_maybe_gz(path: &Path) -> Result<Vec<u8>, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_MESH_FILE {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; mesh files above {MAX_MESH_FILE} bytes are not loaded"
        )));
    }
    let raw = std::fs::read(path)?;
    if raw.starts_with(&[0x1f, 0x8b]) {
        return inflate_capped(
            flate2::read::MultiGzDecoder::new(&raw[..]),
            raw.len() as u64,
            "gzip",
        );
    }
    Ok(raw)
}

/// Read `r` to the end, refusing more than the absolute and ratio caps allow for `compressed` input bytes.
pub fn inflate_capped(r: impl Read, compressed: u64, what: &str) -> Result<Vec<u8>, FmtError> {
    let cap = MAX_INFLATED.min(compressed.saturating_mul(MAX_RATIO).saturating_add(1 << 20));
    let mut out = Vec::new();
    r.take(cap + 1)
        .read_to_end(&mut out)
        .map_err(|e| FmtError::Parse(format!("{what}: {e}")))?;
    if out.len() as u64 > cap {
        return Err(FmtError::TooLarge(format!(
            "{what} inflates beyond {cap} bytes (bomb guard)"
        )));
    }
    Ok(out)
}

/// Up to `max` bytes of a gzip stream's start, decoded from a (possibly truncated) head; empty when not gzip.
pub fn gunzip_head(head: &[u8], max: usize) -> Vec<u8> {
    if !head.starts_with(&[0x1f, 0x8b]) {
        return Vec::new();
    }
    let mut out = vec![0u8; max];
    let mut d = flate2::read::GzDecoder::new(head);
    let mut n = 0;
    while n < max {
        match d.read(&mut out[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    out.truncate(n);
    out
}

/// `head`, or its gunzipped start when it is gzip.
pub fn text_head(head: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if head.starts_with(&[0x1f, 0x8b]) {
        std::borrow::Cow::Owned(gunzip_head(head, 4096))
    } else {
        std::borrow::Cow::Borrowed(head)
    }
}

/// The source's up axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Up {
    X,
    Y,
    Z,
}

impl Up {
    pub fn label(self) -> &'static str {
        match self {
            Up::X => "X",
            Up::Y => "Y",
            Up::Z => "Z",
        }
    }

    /// The point in the Z-up frame, by a proper rotation (handedness kept): Y-up (x,y,z) → (x,-z,y); X-up
    /// (COLLADA `X_UP`) is the cyclic permutation (x,y,z) → (y,z,x).
    pub fn to_z_up(self, p: [f64; 3]) -> [f64; 3] {
        match self {
            Up::Z => p,
            Up::Y => [p[0], -p[2], p[1]],
            Up::X => [p[1], p[2], p[0]],
        }
    }
}

/// Map a length unit in metres to the scene unit: exact mm / m / inch stay as they are; anything else (cm, feet,
/// arbitrary scales) is converted to metres. Returns the scene unit and the factor to multiply coordinates by.
pub fn scene_unit(metres_per_unit: f64) -> (&'static str, f64) {
    let near = |a: f64, b: f64| (a - b).abs() <= 1e-9 * b.abs().max(1e-12);
    if !metres_per_unit.is_finite() || metres_per_unit <= 0.0 {
        ("unitless", 1.0)
    } else if near(metres_per_unit, 0.001) {
        ("mm", 1.0)
    } else if near(metres_per_unit, 1.0) {
        ("m", 1.0)
    } else if near(metres_per_unit, 0.0254) {
        ("inch", 1.0)
    } else {
        ("m", metres_per_unit)
    }
}

/// Scale every coordinate of `scene` by `k` (no-op for 1).
pub fn scale_scene(scene: &mut Scene, k: f64) {
    if k != 1.0 {
        for p in &mut scene.parts {
            for q in &mut p.positions {
                *q = q.map(|v| v * k);
            }
        }
    }
}

/// Column-major 4×4 matrix: `m[col][row]`.
pub type Mat4 = [[f64; 4]; 4];

pub const IDENTITY: Mat4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

/// `a · b` (apply `b` first).
pub fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [[0.0; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] = (0..4).map(|k| a[k][r] * b[c][k]).sum();
        }
    }
    out
}

pub fn apply(m: &Mat4, p: [f64; 3]) -> [f64; 3] {
    let mut o = [0.0; 3];
    for (r, v) in o.iter_mut().enumerate() {
        *v = m[0][r] * p[0] + m[1][r] * p[1] + m[2][r] * p[2] + m[3][r];
    }
    o
}

/// Determinant of the upper 3×3 (negative = mirroring: flip the winding).
pub fn det3(m: &Mat4) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[2][1] * m[1][2])
        - m[1][0] * (m[0][1] * m[2][2] - m[2][1] * m[0][2])
        + m[2][0] * (m[0][1] * m[1][2] - m[1][1] * m[0][2])
}

pub fn translate(t: [f64; 3]) -> Mat4 {
    let mut m = IDENTITY;
    m[3][0] = t[0];
    m[3][1] = t[1];
    m[3][2] = t[2];
    m
}

pub fn scale(s: [f64; 3]) -> Mat4 {
    let mut m = IDENTITY;
    m[0][0] = s[0];
    m[1][1] = s[1];
    m[2][2] = s[2];
    m
}

/// Rotation of `angle` radians about `axis` (normalised here; a zero axis gives identity).
pub fn rotate(axis: [f64; 3], angle: f64) -> Mat4 {
    let l = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    if l < 1e-12 || !l.is_finite() || !angle.is_finite() {
        return IDENTITY;
    }
    let [x, y, z] = axis.map(|v| v / l);
    let (s, c) = angle.sin_cos();
    let t = 1.0 - c;
    [
        [t * x * x + c, t * x * y + s * z, t * x * z - s * y, 0.0],
        [t * x * y - s * z, t * y * y + c, t * y * z + s * x, 0.0],
        [t * x * z + s * y, t * y * z - s * x, t * z * z + c, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// Fan-triangulate one polygon of vertex indices (fine for the convex faces exporters write), skipping
/// out-of-range indices and degenerate (repeated-index) triangles.
pub fn fan(face: &[u32], nverts: usize, out: &mut Vec<[u32; 3]>) {
    if face.len() < 3 || face.iter().any(|&i| i as usize >= nverts) {
        return;
    }
    for k in 1..face.len() - 1 {
        let t = [face[0], face[k], face[k + 1]];
        if t[0] != t[1] && t[1] != t[2] && t[0] != t[2] {
            out.push(t);
        }
    }
}

/// Parse an `f64`, accepting a leading `+` and the trailing `f` some exporters write.
pub fn num(s: &str) -> Option<f64> {
    let s = s.strip_prefix('+').unwrap_or(s);
    s.parse::<f64>()
        .ok()
        .or_else(|| s.strip_suffix(['f', 'F']).and_then(|t| t.parse().ok()))
        .filter(|v: &f64| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_and_axes() {
        assert_eq!(scene_unit(0.001), ("mm", 1.0));
        assert_eq!(scene_unit(0.01), ("m", 0.01));
        assert_eq!(scene_unit(0.0254), ("inch", 1.0));
        assert_eq!(Up::Y.to_z_up([1.0, 2.0, 3.0]), [1.0, -3.0, 2.0]);
        let r = rotate([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2);
        let p = apply(&r, [1.0, 0.0, 0.0]);
        assert!((p[0]).abs() < 1e-12 && (p[1] - 1.0).abs() < 1e-12);
        let m = mul(&translate([1.0, 0.0, 0.0]), &scale([2.0, 2.0, 2.0]));
        assert_eq!(apply(&m, [1.0, 1.0, 1.0]), [3.0, 2.0, 2.0]);
        let mut t = Vec::new();
        fan(&[0, 1, 2, 3], 4, &mut t);
        assert_eq!(t, vec![[0, 1, 2], [0, 2, 3]]);
    }

    #[test]
    fn gzip_bomb_guard() {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        e.write_all(&vec![b'a'; 4 << 20]).unwrap();
        let gz = e.finish().unwrap();
        assert!(gz.len() < 20_000);
        let err = inflate_capped(flate2::read::GzDecoder::new(&gz[..]), 1000, "gzip").unwrap_err();
        assert!(matches!(err, FmtError::TooLarge(_)), "{err}");
        assert_eq!(&gunzip_head(&gz, 10)[..], b"aaaaaaaaaa");
    }
}
