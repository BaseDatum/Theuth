//! MP4/M4B chapters, which symphonia does not surface: Nero `moov/udta/chpl` and QuickTime chapter text tracks
//! (`tref/chap` → a `text` track whose samples are the titles). Reads `moov` only (seeking past `mdat`) plus the
//! chapter samples themselves.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::model::Chapter;

/// Largest `moov` read.
const MAX_MOOV: u64 = 64 * 1024 * 1024;
/// Chapters read per file.
const MAX_CHAPTERS: usize = 10_000;

fn be32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}
fn be64(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8).map(|s| u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

/// Child boxes of `b`: `(type, body)`.
fn boxes(b: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 8 <= b.len() {
        let size = be32(b, pos).unwrap_or(0) as u64;
        let kind = [b[pos + 4], b[pos + 5], b[pos + 6], b[pos + 7]];
        let (hdr, size) = match size {
            1 => (16, be64(b, pos + 8).unwrap_or(0)),
            0 => (8, (b.len() - pos) as u64),
            s => (8, s),
        };
        if size < hdr as u64 || pos as u64 + size > b.len() as u64 {
            break;
        }
        out.push((kind, &b[pos + hdr..pos + size as usize]));
        pos += size as usize;
    }
    out
}

fn child<'a>(b: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(b).into_iter().find(|(k, _)| k == kind).map(|(_, v)| v)
}

fn read_moov(path: &Path) -> Option<Vec<u8>> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let mut size = u64::from(be32(&h, 0)?);
        let mut hdr = 8;
        if size == 1 {
            f.read_exact(&mut h[8..16]).ok()?;
            size = be64(&h, 8)?;
            hdr = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < hdr {
            return None;
        }
        if &h[4..8] == b"moov" {
            if size - hdr > MAX_MOOV {
                return None;
            }
            let mut b = vec![0u8; (size - hdr) as usize];
            f.read_exact(&mut b).ok()?;
            return Some(b);
        }
        pos += size;
    }
    None
}

/// Nero chapters: version u8, flags u24, (v1: u32), count u8, then per chapter start u64 (100 ns) + u8 len + title.
fn chpl(b: &[u8]) -> Vec<Chapter> {
    let mut pos = if b.first() == Some(&1) { 8 } else { 4 };
    let n = b.get(pos).copied().unwrap_or(0);
    pos += 1;
    let mut out = Vec::new();
    for _ in 0..n {
        let (Some(start), Some(&len)) = (be64(b, pos), b.get(pos + 8)) else { break };
        let Some(t) = b.get(pos + 9..pos + 9 + usize::from(len)) else { break };
        out.push(Chapter { start_s: start as f64 / 1e7, end_s: None, title: String::from_utf8_lossy(t).into_owned() });
        pos += 9 + usize::from(len);
    }
    out
}

struct Trak<'a> {
    id: u32,
    chap_ref: Vec<u32>,
    timescale: u32,
    stbl: Option<&'a [u8]>,
}

fn trak(b: &[u8]) -> Option<Trak<'_>> {
    let tkhd = child(b, b"tkhd")?;
    let id = if tkhd.first() == Some(&1) { be32(tkhd, 20)? } else { be32(tkhd, 12)? };
    let chap_ref = child(b, b"tref")
        .and_then(|t| child(t, b"chap"))
        .map(|c| c.chunks_exact(4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]])).collect())
        .unwrap_or_default();
    let mdia = child(b, b"mdia")?;
    let mdhd = child(mdia, b"mdhd")?;
    let timescale = if mdhd.first() == Some(&1) { be32(mdhd, 20)? } else { be32(mdhd, 12)? };
    let stbl = child(mdia, b"minf").and_then(|m| child(m, b"stbl"));
    Some(Trak { id, chap_ref, timescale, stbl })
}

/// Sample `(offset, size, start ticks, duration ticks)` of a track, capped.
fn samples(stbl: &[u8]) -> Option<Vec<(u64, u32, u64, u64)>> {
    let stts = child(stbl, b"stts")?;
    let stsz = child(stbl, b"stsz")?;
    let stsc = child(stbl, b"stsc")?;
    let offsets: Vec<u64> = if let Some(co) = child(stbl, b"stco") {
        (0..be32(co, 4)? as usize).map_while(|i| be32(co, 8 + i * 4).map(u64::from)).take(MAX_CHAPTERS).collect()
    } else {
        let co = child(stbl, b"co64")?;
        (0..be32(co, 4)? as usize).map_while(|i| be64(co, 8 + i * 8)).take(MAX_CHAPTERS).collect()
    };
    let fixed = be32(stsz, 4)?;
    let count = (be32(stsz, 8)? as usize).min(MAX_CHAPTERS);
    let sizes: Vec<u32> =
        if fixed != 0 { vec![fixed; count] } else { (0..count).map_while(|i| be32(stsz, 12 + i * 4)).collect() };
    let mut durs = Vec::new();
    for i in 0..be32(stts, 4)? as usize {
        let (Some(n), Some(d)) = (be32(stts, 8 + i * 8), be32(stts, 12 + i * 8)) else { break };
        for _ in 0..n {
            if durs.len() >= count {
                break;
            }
            durs.push(u64::from(d));
        }
    }
    // stsc: (first_chunk 1-based, samples_per_chunk) runs.
    let runs: Vec<(u32, u32)> =
        (0..be32(stsc, 4)? as usize).map_while(|i| Some((be32(stsc, 8 + i * 12)?, be32(stsc, 12 + i * 12)?))).collect();
    let mut out = Vec::new();
    let mut s = 0usize;
    let mut t = 0u64;
    for (ci, &off) in offsets.iter().enumerate() {
        let chunk = ci as u32 + 1;
        let per = runs.iter().rev().find(|r| r.0 <= chunk).map(|r| r.1).unwrap_or(1);
        let mut o = off;
        for _ in 0..per {
            if s >= sizes.len() {
                return Some(out);
            }
            let d = durs.get(s).copied().unwrap_or(0);
            out.push((o, sizes[s], t, d));
            o += u64::from(sizes[s]);
            t += d;
            s += 1;
        }
    }
    Some(out)
}

/// Chapters of an MP4-family file (QuickTime chapter track first, then Nero `chpl`).
pub fn chapters(path: &Path) -> Vec<Chapter> {
    let Some(moov) = read_moov(path) else { return Vec::new() };
    let traks: Vec<Trak> = boxes(&moov).into_iter().filter(|(k, _)| k == b"trak").filter_map(|(_, b)| trak(b)).collect();
    let chap_ids: Vec<u32> = traks.iter().flat_map(|t| t.chap_ref.iter().copied()).collect();
    if let Some(t) = traks.iter().find(|t| chap_ids.contains(&t.id))
        && let Some(list) = t.stbl.and_then(samples)
        && let Ok(mut f) = std::fs::File::open(path)
    {
        let ts = f64::from(t.timescale.max(1));
        let mut out = Vec::new();
        for (off, size, start, dur) in list {
            let mut b = vec![0u8; size.min(1024) as usize];
            if f.seek(SeekFrom::Start(off)).is_err() || f.read_exact(&mut b).is_err() {
                break;
            }
            let len = b.get(0..2).map(|l| usize::from(u16::from_be_bytes([l[0], l[1]]))).unwrap_or(0);
            let title = b.get(2..2 + len).map(|t| String::from_utf8_lossy(t).into_owned()).unwrap_or_default();
            out.push(Chapter { start_s: start as f64 / ts, end_s: Some((start + dur) as f64 / ts), title });
        }
        if !out.is_empty() {
            return out;
        }
    }
    let mut out = child(&moov, b"udta").and_then(|u| child(u, b"chpl")).map(chpl).unwrap_or_default();
    for i in 1..out.len() {
        out[i - 1].end_s = Some(out[i].start_s);
    }
    out
}
