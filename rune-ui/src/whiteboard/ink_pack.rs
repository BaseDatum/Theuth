//! Delta-quantized binary/base64 ink stroke packer matching React Yjs ink format (`ink/pack.ts`).
//!
//! Format (§2.6): 6 bytes per point, little-endian:
//! - `int16 dx` (1/8 px delta from previous absolute quantised x relative to origin `o`)
//! - `int16 dy` (1/8 px delta from previous absolute quantised y relative to origin `o`)
//! - `uint8 pressure` (0..=255 mapped to 0.0..=1.0)
//! - `uint8 dt` (4 ms units, 0 on first point, clamped 0..=255)
//!
//! Also provides iterative Ramer-Douglas-Peucker simplification (`rdp`, `rdp3`), the 4,000-point
//! split (`split_points`), bounding boxes (`bbox_of`, `bbox_of3`), and base64 framing for both
//! Yjs raw buffers and self-contained `pack_points`/`unpack_points` strings.
//!
//! Owned by lane `whiteboard-ink-send`.

#![allow(dead_code)]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

/// A point in the stroke's space: `[x, y, pressure (0..=1), t_ms from first point]`.
pub type Pt4 = [f64; 4];

/// Maximum number of points per packed Yjs stroke before splitting (`pack.ts::MAX_POINTS`).
pub const MAX_POINTS: usize = 4_000;

/// Maximum signed 16-bit delta step before inserting interpolated intermediate points.
const STEP: i64 = 32_767;

/// Ramer-Douglas-Peucker epsilon in screen px at capture zoom (`pack.ts::RDP_SCREEN_PX`).
pub const RDP_SCREEN_PX: f64 = 0.35;

/// Self-contained wire magic header for `pack_points`/`unpack_points` (4 bytes + 16-byte LE origin).
const SELF_CONTAINED_MAGIC: &[u8; 4] = b"WBI1";

/// Round half away from zero, matching JS `Math.sign(v) * Math.round(Math.abs(v))`.
#[inline]
fn round_away(v: f64) -> i64 {
    if !v.is_finite() {
        return 0;
    }
    v.round() as i64
}

/// Quantise `pts` relative to `origin` into React's exact §2.6 6-byte-per-point little-endian buffer.
///
/// Inserts linearly interpolated points whenever a step between consecutive quantised coordinates
/// exceeds `i16::MAX` (32,767 eighth-pixels = ~4,095.875 world px).
pub fn pack_bytes(origin: [f64; 2], pts: &[Pt4]) -> Vec<u8> {
    if pts.is_empty() {
        return Vec::new();
    }

    #[derive(Clone, Copy)]
    struct Quant {
        x: i64,
        y: i64,
        p: f64,
        t: f64,
    }

    let mut q: Vec<Quant> = Vec::with_capacity(pts.len());
    for &[x, y, p, t] in pts {
        let cur = Quant {
            x: round_away((x - origin[0]) * 8.0),
            y: round_away((y - origin[1]) * 8.0),
            p,
            t,
        };
        if let Some(prev) = q.last().copied() {
            let max_delta = (cur.x - prev.x).abs().max((cur.y - prev.y).abs());
            if max_delta > STEP {
                let k = ((max_delta as f64) / (STEP as f64)).ceil() as i64;
                for j in 1..k {
                    let f = (j as f64) / (k as f64);
                    q.push(Quant {
                        x: prev.x + (((cur.x - prev.x) as f64) * f).round() as i64,
                        y: prev.y + (((cur.y - prev.y) as f64) * f).round() as i64,
                        p: prev.p + (cur.p - prev.p) * f,
                        t: prev.t + (cur.t - prev.t) * f,
                    });
                }
            }
        }
        q.push(cur);
    }

    let mut out = Vec::with_capacity(q.len() * 6);
    let mut px: i64 = 0;
    let mut py: i64 = 0;
    let mut pt: f64 = q[0].t;
    for (i, c) in q.iter().enumerate() {
        let dx = (c.x - px).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        let dy = (c.y - py).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        let pressure = (c.p.clamp(0.0, 1.0) * 255.0).round() as u8;
        let dt = if i == 0 {
            0u8
        } else {
            (((c.t - pt) / 4.0).round().clamp(0.0, 255.0)) as u8
        };
        out.extend_from_slice(&dx.to_le_bytes());
        out.extend_from_slice(&dy.to_le_bytes());
        out.push(pressure);
        out.push(dt);
        px = c.x;
        py = c.y;
        pt = c.t;
    }
    out
}

/// Unpack a §2.6 6-byte-per-point little-endian buffer relative to `origin`.
pub fn unpack_bytes(origin: [f64; 2], bytes: &[u8]) -> Vec<Pt4> {
    let n = bytes.len() / 6;
    let mut out = Vec::with_capacity(n);
    let mut qx: i64 = 0;
    let mut qy: i64 = 0;
    let mut t: f64 = 0.0;
    for i in 0..n {
        let base = i * 6;
        let dx = i16::from_le_bytes([bytes[base], bytes[base + 1]]) as i64;
        let dy = i16::from_le_bytes([bytes[base + 2], bytes[base + 3]]) as i64;
        let p = (bytes[base + 4] as f64) / 255.0;
        let dt = (bytes[base + 5] as f64) * 4.0;
        qx += dx;
        qy += dy;
        t += dt;
        out.push([
            origin[0] + (qx as f64) / 8.0,
            origin[1] + (qy as f64) / 8.0,
            p,
            t,
        ]);
    }
    out
}

/// Base64-encode a raw §2.6 packed point buffer relative to `origin`.
pub fn pack_base64(origin: [f64; 2], pts: &[Pt4]) -> String {
    B64.encode(pack_bytes(origin, pts))
}

/// Decode a base64-encoded raw §2.6 packed point buffer relative to `origin`.
pub fn unpack_base64(origin: [f64; 2], encoded: &str) -> Vec<Pt4> {
    let Ok(bytes) = B64.decode(encoded.trim()) else {
        return Vec::new();
    };
    unpack_bytes(origin, &bytes)
}

/// Frozen seam: pack `[x, y, pressure]` points into a self-contained delta-quantized base64 string.
///
/// Stores the 4-byte `"WBI1"` magic, the 16-byte little-endian `[f64; 2]` origin (first point),
/// and the exact §2.6 6-byte-per-point delta-quantized payload.
pub fn pack_points(pts: &[[f64; 3]]) -> String {
    if pts.is_empty() {
        return String::new();
    }
    let origin = [pts[0][0], pts[0][1]];
    let pts4: Vec<Pt4> = pts
        .iter()
        .enumerate()
        .map(|(i, &[x, y, p])| [x, y, p, (i as f64) * 4.0])
        .collect();
    let delta_bytes = pack_bytes(origin, &pts4);
    let mut raw = Vec::with_capacity(4 + 16 + delta_bytes.len());
    raw.extend_from_slice(SELF_CONTAINED_MAGIC);
    raw.extend_from_slice(&origin[0].to_le_bytes());
    raw.extend_from_slice(&origin[1].to_le_bytes());
    raw.extend_from_slice(&delta_bytes);
    B64.encode(raw)
}

/// Frozen seam: unpack a base64 string produced by [`pack_points`] (or a raw §2.6 buffer at origin
/// `[0.0, 0.0]`) back into `[x, y, pressure]` points.
pub fn unpack_points(encoded: &str) -> Vec<[f64; 3]> {
    let trimmed = encoded.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(raw) = B64.decode(trimmed) else {
        return Vec::new();
    };
    let (origin, payload) = if raw.len() >= 20 && &raw[..4] == SELF_CONTAINED_MAGIC {
        let ox = f64::from_le_bytes([
            raw[4], raw[5], raw[6], raw[7], raw[8], raw[9], raw[10], raw[11],
        ]);
        let oy = f64::from_le_bytes([
            raw[12], raw[13], raw[14], raw[15], raw[16], raw[17], raw[18], raw[19],
        ]);
        ([ox, oy], &raw[20..])
    } else {
        ([0.0, 0.0], raw.as_slice())
    };
    unpack_bytes(origin, payload)
        .into_iter()
        .map(|[x, y, p, _t]| [x, y, p])
        .collect()
}

/// Iterative Ramer-Douglas-Peucker simplification on `x`/`y`, preserving pressure and time of kept
/// points (matching `pack.ts::rdp`, avoiding deep recursion on 4,000-point strokes).
pub fn rdp(pts: &[Pt4], eps: f64) -> Vec<Pt4> {
    if pts.len() < 3 || eps <= 0.0 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack: Vec<(usize, usize)> = vec![(0, pts.len() - 1)];

    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let ax = pts[a][0];
        let ay = pts[a][1];
        let bx = pts[b][0];
        let by = pts[b][1];
        let dx = bx - ax;
        let dy = by - ay;
        let len = dx.hypot(dy);
        let mut best: Option<usize> = None;
        let mut far: f64 = 0.0;
        for (i, pt) in pts.iter().enumerate().take(b).skip(a + 1) {
            let x = pt[0];
            let y = pt[1];
            let d = if len == 0.0 {
                (x - ax).hypot(y - ay)
            } else {
                (dy * x - dx * y + bx * ay - by * ax).abs() / len
            };
            if d > far {
                far = d;
                best = Some(i);
            }
        }
        if let Some(idx) = best
            && far > eps
        {
            keep[idx] = true;
            stack.push((a, idx));
            stack.push((idx, b));
        }
    }

    pts.iter()
        .enumerate()
        .filter_map(|(i, &p)| keep[i].then_some(p))
        .collect()
}

/// Iterative Ramer-Douglas-Peucker simplification on `[x, y, pressure]` points.
pub fn rdp3(pts: &[[f64; 3]], eps: f64) -> Vec<[f64; 3]> {
    if pts.len() < 3 || eps <= 0.0 {
        return pts.to_vec();
    }
    let pts4: Vec<Pt4> = pts.iter().map(|&[x, y, p]| [x, y, p, 0.0]).collect();
    rdp(&pts4, eps)
        .into_iter()
        .map(|[x, y, p, _]| [x, y, p])
        .collect()
}

/// Splits `pts` at `max` points (`MAX_POINTS = 4000` by default); each subsequent part begins on
/// the previous part's last point with timestamps rebased to 0 (`pack.ts::split`).
pub fn split_points(pts: &[Pt4], max: usize) -> Vec<Vec<Pt4>> {
    let cap = max.max(2);
    if pts.len() <= cap {
        return vec![pts.to_vec()];
    }
    let mut parts: Vec<Vec<Pt4>> = Vec::new();
    let mut start = 0usize;
    while start < pts.len() - 1 {
        let end = pts.len().min(start + cap);
        let t0 = pts[start][3];
        let part: Vec<Pt4> = pts[start..end]
            .iter()
            .map(|&[x, y, p, t]| [x, y, p, t - t0])
            .collect();
        parts.push(part);
        if end == pts.len() {
            break;
        }
        start = end - 1;
    }
    parts
}

/// Bounding box `[x, y, w, h]` of a 4-tuple stroke polyline padded on all sides by `pad` (`pack.ts::bboxOf`).
pub fn bbox_of(pts: &[Pt4], pad: f64) -> [f64; 4] {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for &[x, y, _, _] in pts {
        if x < x0 {
            x0 = x;
        }
        if y < y0 {
            y0 = y;
        }
        if x > x1 {
            x1 = x;
        }
        if y > y1 {
            y1 = y;
        }
    }
    if !x0.is_finite() {
        return [0.0, 0.0, 0.0, 0.0];
    }
    [x0 - pad, y0 - pad, (x1 - x0) + 2.0 * pad, (y1 - y0) + 2.0 * pad]
}

/// Bounding box `[x, y, w, h]` of a 3-tuple stroke polyline padded on all sides by `pad`.
pub fn bbox_of3(pts: &[[f64; 3]], pad: f64) -> [f64; 4] {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for &[x, y, _] in pts {
        if x < x0 {
            x0 = x;
        }
        if y < y0 {
            y0 = y;
        }
        if x > x1 {
            x1 = x;
        }
        if y > y1 {
            y1 = y;
        }
    }
    if !x0.is_finite() {
        return [0.0, 0.0, 0.0, 0.0];
    }
    [x0 - pad, y0 - pad, (x1 - x0) + 2.0 * pad, (y1 - y0) + 2.0 * pad]
}

/// Crockford Base32 ULID generator (26 chars, sortable by ms timestamp) matching `canvas/ids.ts::ulid`.
pub fn generate_ulid(ms: u64) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    static SEQ: AtomicU64 = AtomicU64::new(1);

    let mut out = [b'0'; 26];
    let mut t = ms;
    for i in (0..10).rev() {
        out[i] = ALPHABET[(t & 31) as usize];
        t >>= 5;
    }
    // 80 bits of monotonic + mixed entropy across the trailing 16 Crockford chars.
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut lo = seq
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(ms.rotate_left(17) ^ 0xA076_1D64_78BD_642F);
    let mut hi = (seq.rotate_left(29) ^ ms.wrapping_mul(0xBF58_476D_1CE4_E5B9)) & 0xFFFF;
    for i in (10..26).rev() {
        let idx = (lo & 31) as usize;
        out[i] = ALPHABET[idx];
        lo = (lo >> 5) | ((hi & 31) << 59);
        hi >>= 5;
    }
    String::from_utf8_lossy(&out).into_owned()
}
