//! OFF (Geomview Object File Format, ASCII): `[ST][C][N][4][n]OFF` header, `nv nf ne`, vertex lines, then
//! polygon lines `n i0 .. in-1 [colour]`. Polygons are fan-triangulated; vertex or face colours are averaged
//! into the part colour. Binary OFF is refused.

use std::path::Path;

use formats::{Ctx, FmtError};
use serde_json::{Map, Value, json};

use crate::import::{fan, num, read_maybe_gz};
use crate::model::{Part, Scene};

/// The header keyword's prefix letters (`C`, `N`, `ST`, `4`, `n`) when `word` is an OFF keyword.
fn keyword(word: &str) -> Option<&str> {
    let pre = word.strip_suffix("OFF")?;
    pre.chars()
        .all(|c| matches!(c, 'S' | 'T' | 'C' | 'N' | '4' | 'n'))
        .then_some(pre)
}

pub fn sniff(head: &[u8]) -> u8 {
    let t = String::from_utf8_lossy(&head[..head.len().min(512)]);
    let first = t
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'));
    match first
        .and_then(|l| l.split_whitespace().next())
        .and_then(keyword)
    {
        Some(_) => 90,
        None => 0,
    }
}

/// A colour from 3 or 4 numbers: integers above 1 are 0..255.
fn colour(v: &[f64]) -> Option<[f32; 3]> {
    if v.len() < 3 {
        return None;
    }
    let k = if v[..3].iter().any(|&x| x > 1.0) {
        255.0
    } else {
        1.0
    };
    Some([(v[0] / k) as f32, (v[1] / k) as f32, (v[2] / k) as f32])
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    let bytes = read_maybe_gz(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text
        .lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty());
    let first = lines
        .next()
        .ok_or_else(|| FmtError::Parse("OFF: empty file".into()))?;
    let mut words = first.split_whitespace();
    let kw = words.next().unwrap_or("");
    let prefix = keyword(kw)
        .ok_or_else(|| FmtError::Parse(format!("OFF: header keyword {kw:?}")))?
        .to_string();
    let rest: Vec<&str> = words.collect();
    if rest.first() == Some(&"BINARY") {
        return Err(FmtError::Unsupported(
            "binary OFF; only ASCII OFF is read".into(),
        ));
    }
    if prefix.contains('n') {
        return Err(FmtError::Unsupported(
            "nOFF (n-dimensional vertices)".into(),
        ));
    }
    // Counts follow the keyword on its own line or on the next line.
    let counts: Vec<usize> = if rest.len() >= 2 {
        rest.iter().filter_map(|s| s.parse().ok()).collect()
    } else {
        lines
            .next()
            .unwrap_or("")
            .split_whitespace()
            .filter_map(|s| s.parse().ok())
            .collect()
    };
    let (nv, nf) = match counts[..] {
        [nv, nf, ..] => (nv, nf),
        _ => return Err(FmtError::Parse("OFF: missing vertex/face counts".into())),
    };
    // Bound allocations by what the file can hold (every vertex line has at least 6 bytes).
    if nv > bytes.len() / 6 + 1 || nf > bytes.len() / 6 + 1 {
        return Err(FmtError::Parse(format!(
            "OFF: counts {nv} vertices / {nf} faces exceed the file size"
        )));
    }
    let colour_at =
        3 + if prefix.contains('N') { 3 } else { 0 } + if prefix.contains('4') { 1 } else { 0 };
    let mut positions = Vec::with_capacity(nv);
    let mut vcols = Vec::new();
    for i in 0..nv {
        if i.is_multiple_of(65536) {
            ctx.check_deadline()?;
        }
        let l = lines
            .next()
            .ok_or_else(|| FmtError::Parse(format!("OFF: file ends at vertex {i} of {nv}")))?;
        let v: Vec<f64> = l.split_whitespace().filter_map(num).collect();
        if v.len() < 3 {
            return Err(FmtError::Parse(format!(
                "OFF: vertex {i} has fewer than 3 coordinates"
            )));
        }
        positions.push([v[0], v[1], v[2]]);
        if prefix.contains('C')
            && let Some(c) = v.get(colour_at..).and_then(colour)
        {
            vcols.push(c);
        }
    }
    let mut triangles = Vec::with_capacity(nf);
    let mut fcols = Vec::new();
    let mut polygons = 0usize;
    let mut read_faces = 0usize;
    for i in 0..nf {
        if i.is_multiple_of(65536) {
            ctx.check_deadline()?;
        }
        let Some(l) = lines.next() else { break };
        read_faces += 1;
        let w: Vec<&str> = l.split_whitespace().collect();
        let Some(k) = w.first().and_then(|s| s.parse::<usize>().ok()) else {
            continue;
        };
        if w.len() < 1 + k {
            continue;
        }
        let idx: Vec<u32> = w[1..=k]
            .iter()
            .map(|s| s.parse::<u32>().unwrap_or(u32::MAX))
            .collect();
        if k > 3 {
            polygons += 1;
        }
        fan(&idx, positions.len(), &mut triangles);
        let extra: Vec<f64> = w[1 + k..].iter().filter_map(|s| num(s)).collect();
        if let Some(c) = colour(&extra) {
            fcols.push(c);
        }
    }
    let cols = if fcols.is_empty() { &vcols } else { &fcols };
    let color = (!cols.is_empty()).then(|| {
        let k = cols.len() as f32;
        let s = cols
            .iter()
            .fold([0.0f32; 3], |a, c| [a[0] + c[0], a[1] + c[1], a[2] + c[2]]);
        [s[0] / k, s[1] / k, s[2] / k, 1.0]
    });
    let mut meta = Map::new();
    meta.insert("header".into(), json!(kw));
    meta.insert("declared".into(), json!({"vertices": nv, "faces": nf}));
    if read_faces < nf {
        meta.insert(
            "warning".into(),
            json!(format!("file ends after {read_faces} of {nf} faces")),
        );
    }
    meta.insert("polygons_triangulated".into(), json!(polygons));
    meta.insert(
        "colors".into(),
        json!(if !fcols.is_empty() {
            "face"
        } else if !vcols.is_empty() {
            "vertex"
        } else {
            "none"
        }),
    );
    meta.insert(
        "up_axis".into(),
        json!("as stored (OFF has no axis convention; read as Z-up)"),
    );
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("off")
        .to_string();
    Ok((
        Scene {
            parts: vec![Part {
                name,
                positions,
                triangles,
                color,
                material: None,
            }],
            units: "unitless",
        },
        meta,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords() {
        assert_eq!(sniff(b"OFF\n8 6 0\n"), 90);
        assert_eq!(sniff(b"# c\nCOFF 8 6 0\n"), 90);
        assert_eq!(sniff(b"OFFSET 1\n"), 0);
        assert_eq!(sniff(b"ply\n"), 0);
    }
}
