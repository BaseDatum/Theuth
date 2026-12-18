//! Text point lists: XYZ (`x y z [intensity] [r g b] [nx ny nz]`, space/comma/semicolon/tab separated) and
//! Leica PTS (a point-count line before each scan, then `x y z intensity r g b`). Streamed line by line;
//! the column layout is read from the first data line.

use std::io::{BufRead, BufReader};
use std::path::Path;

use formats::{Ctx, FmtError};
use serde_json::json;

use crate::model::{CHUNK, Cloud, Kind, P, Schema};

/// Where the attributes sit in a data line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Layout {
    pub cols: usize,
    pub intensity: Option<usize>,
    pub rgb: Option<usize>,
    pub normals: Option<usize>,
}

impl Layout {
    fn names(&self) -> Vec<&'static str> {
        let mut v = vec![""; self.cols];
        v[0] = "x";
        v[1] = "y";
        v[2] = "z";
        if let Some(i) = self.intensity {
            v[i] = "intensity";
        }
        if let Some(i) = self.rgb {
            v[i..i + 3].copy_from_slice(&["red", "green", "blue"]);
        }
        if let Some(i) = self.normals {
            v[i..i + 3].copy_from_slice(&["nx", "ny", "nz"]);
        }
        v.into_iter()
            .map(|s| if s.is_empty() { "ignored" } else { s })
            .collect()
    }
}

fn fields(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|s| !s.is_empty())
}

fn numbers(line: &str) -> Option<Vec<f64>> {
    fields(line).map(|s| s.parse::<f64>().ok()).collect()
}

fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.is_empty() || t.starts_with('#') || t.starts_with("//") || t.starts_with('%')
}

/// A PTS scan header: one non-negative integer alone on its line.
fn is_count_line(line: &str) -> bool {
    let mut f = fields(line);
    matches!((f.next(), f.next()), (Some(n), None) if n.bytes().all(|b| b.is_ascii_digit()))
}

/// Three channel values that look like 8-bit colour.
fn byte_triplet(v: &[f64]) -> bool {
    v.len() == 3
        && v.iter()
            .all(|x| x.fract() == 0.0 && (0.0..=255.0).contains(x))
}

/// The layout of a data line of `kind`.
pub fn layout(kind: Kind, v: &[f64]) -> Layout {
    let n = v.len();
    let mut l = Layout {
        cols: n,
        ..Layout::default()
    };
    match (kind, n) {
        (_, 0..=3) => {}
        (Kind::Pts, 4..=6) => l.intensity = Some(3),
        (Kind::Pts, _) => {
            l.intensity = Some(3);
            l.rgb = Some(4);
        }
        (_, 4 | 5) => l.intensity = Some(3),
        (_, 6) => {
            if byte_triplet(&v[3..6]) {
                l.rgb = Some(3);
            } else {
                l.normals = Some(3);
            }
        }
        (_, 7 | 8) => {
            l.intensity = Some(3);
            l.rgb = Some(4);
        }
        (_, _) => {
            // 9+: rgb then normals, or normals then rgb (CloudCompare), told apart by the byte test.
            if byte_triplet(&v[3..6]) {
                l.rgb = Some(3);
                l.normals = Some(6);
            } else if byte_triplet(&v[6..9]) {
                l.normals = Some(3);
                l.rgb = Some(6);
            } else {
                l.normals = Some(3);
            }
        }
    }
    l
}

/// Content score for `kind` from the first 8 KiB (0 when it is not a point list of that kind).
pub fn sniff(kind: Kind, head: &[u8]) -> u8 {
    let h = &head[..head.len().min(4096)];
    // A multi-byte char cut by the window is fine; any other invalid byte means binary.
    let text = match std::str::from_utf8(h) {
        Ok(t) => t,
        Err(e) if e.error_len().is_none() => {
            std::str::from_utf8(&h[..e.valid_up_to()]).unwrap_or("")
        }
        Err(_) => return 0,
    };
    // The last line may be cut by the 4 KiB window.
    let mut lines: Vec<&str> = text.lines().filter(|l| !is_comment(l)).take(24).collect();
    if lines.len() > 1 && !text.ends_with('\n') {
        lines.pop();
    }
    let (count_line, data) = match lines.split_first() {
        Some((first, rest)) if is_count_line(first) => (true, rest),
        _ => (false, &lines[..]),
    };
    if data.is_empty() {
        return 0;
    }
    let rows: Option<Vec<Vec<f64>>> = data
        .iter()
        .filter(|l| !is_count_line(l))
        .map(|l| numbers(l))
        .collect();
    let Some(rows) = rows else { return 0 };
    let Some(n) = rows.first().map(Vec::len) else {
        return 0;
    };
    if !(3..=16).contains(&n) || rows.iter().any(|r| r.len() != n) {
        return 0;
    }
    match kind {
        Kind::Pts if count_line && matches!(n, 4 | 7) => 70,
        Kind::Pts => 0,
        Kind::Xyz if count_line => 30,
        Kind::Xyz => 50,
        _ => 0,
    }
}

/// Count data lines and read the layout of the first one (a fast pass over the file).
pub fn open(kind: Kind, path: &Path) -> Result<Cloud, FmtError> {
    let mut r = BufReader::with_capacity(1 << 20, std::fs::File::open(path)?);
    let mut line = String::new();
    let mut first: Option<Vec<f64>> = None;
    let mut comments = Vec::new();
    let mut scans = 0u64;
    let mut declared = 0u64;
    let mut count = 0u64;
    // Read lines until the first data line; then count the remaining newlines by bytes.
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            break;
        }
        if is_comment(&line) {
            if comments.len() < 20 && !line.trim().is_empty() {
                comments.push(line.trim().chars().take(200).collect::<String>());
            }
            continue;
        }
        if is_count_line(&line) {
            scans += 1;
            declared += line.trim().parse::<u64>().unwrap_or(0);
            continue;
        }
        let v = numbers(&line).ok_or_else(|| {
            FmtError::Parse(format!("not a numeric point line: {:?}", line.trim()))
        })?;
        if v.len() < 3 {
            return Err(FmtError::Parse(format!(
                "point line with {} values (need x y z)",
                v.len()
            )));
        }
        first = Some(v);
        count = 1;
        break;
    }
    let first = first.ok_or_else(|| FmtError::Parse("no point lines".into()))?;
    // Remaining lines: count non-empty lines that are not PTS count lines (cheap byte scan per line).
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if r.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let s = String::from_utf8_lossy(&buf);
        if is_comment(&s) {
            continue;
        }
        if is_count_line(&s) {
            scans += 1;
            declared += s.trim().parse::<u64>().unwrap_or(0);
        } else {
            count += 1;
        }
    }
    let l = layout(kind, &first);
    let schema = Schema {
        intensity: l.intensity.is_some(),
        rgb: l.rgb.is_some(),
        ..Schema::default()
    };
    let mut info = json!({
        "columns": l.names(),
        "values_per_line": l.cols,
        "has_normals": l.normals.is_some(),
        "comments": comments,
    });
    if kind == Kind::Pts {
        info["scans"] = json!(scans);
        info["declared_points"] = json!(declared);
    }
    Ok(Cloud {
        kind,
        path: path.to_path_buf(),
        count,
        schema,
        header_bounds: None,
        info,
        crs: serde_json::Value::Null,
    })
}

/// Stream every point line in chunks; malformed lines are skipped.
pub fn scan(
    cloud: &Cloud,
    ctx: &Ctx,
    f: &mut dyn FnMut(&[P]) -> Result<bool, FmtError>,
) -> Result<(), FmtError> {
    let r = BufReader::with_capacity(1 << 20, std::fs::File::open(&cloud.path)?);
    let mut l: Option<Layout> = None;
    let mut buf = Vec::with_capacity(CHUNK);
    for line in r.lines() {
        let line = line.map_err(|e| FmtError::Parse(format!("point list: {e}")))?;
        if is_comment(&line) || is_count_line(&line) {
            continue;
        }
        let Some(v) = numbers(&line) else { continue };
        if v.len() < 3 {
            continue;
        }
        let lay = *l.get_or_insert_with(|| layout(cloud.kind, &v));
        if v.len() < lay.cols {
            continue;
        }
        let mut p = P {
            x: v[0],
            y: v[1],
            z: v[2],
            ..P::default()
        };
        if let Some(i) = lay.intensity {
            p.intensity = v[i] as f32;
        }
        if let Some(i) = lay.rgb {
            // 8-bit channels scaled to 16 bits; values above 255 are taken as 16-bit already.
            let max = v[i..i + 3].iter().cloned().fold(0.0, f64::max);
            let k = if max <= 255.0 { 257.0 } else { 1.0 };
            p.rgb = [0, 1, 2].map(|c| (v[i + c] * k).clamp(0.0, 65535.0) as u16);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        assert_eq!(
            layout(Kind::Xyz, &[0.0, 1.0, 2.0, 255.0, 0.0, 10.0]).rgb,
            Some(3)
        );
        assert_eq!(
            layout(Kind::Xyz, &[0.0, 1.0, 2.0, 0.5, 0.5, 0.7]).normals,
            Some(3)
        );
        let l = layout(Kind::Pts, &[0.0, 1.0, 2.0, -300.0, 1.0, 2.0, 3.0]);
        assert_eq!((l.intensity, l.rgb), (Some(3), Some(4)));
    }

    #[test]
    fn sniffs() {
        assert_eq!(sniff(Kind::Xyz, b"1 2 3\n4 5 6\n"), 50);
        assert_eq!(
            sniff(Kind::Pts, b"2\n1 2 3 -100 1 2 3\n4 5 6 20 4 5 6\n"),
            70
        );
        assert_eq!(sniff(Kind::Pts, b"1 2 3\n4 5 6\n"), 0);
        // Chemistry XYZ (atom count, comment, element symbols) is not a point list.
        assert_eq!(
            sniff(Kind::Xyz, b"3\nwater\nO 0 0 0\nH 1 0 0\nH 0 1 0\n"),
            0
        );
        assert_eq!(sniff(Kind::Xyz, b"a,b,c\n"), 0);
    }
}
