//! MP4/M4B chapters, which symphonia does not surface: Nero `moov/udta/chpl` and QuickTime chapter text tracks
//! (`tref/chap` → a `text` track whose samples are the titles); and subtitle cues of `tx3g`/`text`/`wvtt` tracks.
//! Reads `moov` only (seeking past `mdat`) plus the chapter or cue samples themselves.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use formats::{Ctx, FmtError, TextUnit};

use crate::model::Chapter;
use crate::subtitle::{fmt_ts, plain};

/// Largest `moov` read.
const MAX_MOOV: u64 = 64 * 1024 * 1024;
/// Samples read per track (chapter titles, subtitle cues).
const MAX_SAMPLES: usize = 10_000;
/// Largest subtitle sample read.
const MAX_CUE_BYTES: u32 = 64 * 1024;

fn be32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}
fn be64(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8)
        .map(|s| u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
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
    boxes(b)
        .into_iter()
        .find(|(k, _)| k == kind)
        .map(|(_, v)| v)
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
        let (Some(start), Some(&len)) = (be64(b, pos), b.get(pos + 8)) else {
            break;
        };
        let Some(t) = b.get(pos + 9..pos + 9 + usize::from(len)) else {
            break;
        };
        out.push(Chapter {
            start_s: start as f64 / 1e7,
            end_s: None,
            title: String::from_utf8_lossy(t).into_owned(),
        });
        pos += 9 + usize::from(len);
    }
    out
}

struct Trak<'a> {
    id: u32,
    chap_ref: Vec<u32>,
    timescale: u32,
    stbl: Option<&'a [u8]>,
    /// Type of the first sample entry in `stsd` (`tx3g`, `wvtt`, `mp4a`, …).
    entry: Option<[u8; 4]>,
}

fn trak(b: &[u8]) -> Option<Trak<'_>> {
    let tkhd = child(b, b"tkhd")?;
    let id = if tkhd.first() == Some(&1) {
        be32(tkhd, 20)?
    } else {
        be32(tkhd, 12)?
    };
    let chap_ref = child(b, b"tref")
        .and_then(|t| child(t, b"chap"))
        .map(|c| {
            c.as_chunks::<4>()
                .0
                .iter()
                .map(|&x| u32::from_be_bytes(x))
                .collect()
        })
        .unwrap_or_default();
    let mdia = child(b, b"mdia")?;
    let mdhd = child(mdia, b"mdhd")?;
    let timescale = if mdhd.first() == Some(&1) {
        be32(mdhd, 20)?
    } else {
        be32(mdhd, 12)?
    };
    let stbl = child(mdia, b"minf").and_then(|m| child(m, b"stbl"));
    // stsd: version/flags, entry count, then the sample entry boxes.
    let entry = stbl
        .and_then(|s| child(s, b"stsd"))
        .and_then(|d| d.get(8..))
        .and_then(|e| boxes(e).first().map(|(k, _)| *k));
    Some(Trak {
        id,
        chap_ref,
        timescale,
        stbl,
        entry,
    })
}

/// Sample `(offset, size, start ticks, duration ticks)` of a track, capped.
fn samples(stbl: &[u8]) -> Option<Vec<(u64, u32, u64, u64)>> {
    let stts = child(stbl, b"stts")?;
    let stsz = child(stbl, b"stsz")?;
    let stsc = child(stbl, b"stsc")?;
    let offsets: Vec<u64> = if let Some(co) = child(stbl, b"stco") {
        (0..be32(co, 4)? as usize)
            .map_while(|i| be32(co, 8 + i * 4).map(u64::from))
            .take(MAX_SAMPLES)
            .collect()
    } else {
        let co = child(stbl, b"co64")?;
        (0..be32(co, 4)? as usize)
            .map_while(|i| be64(co, 8 + i * 8))
            .take(MAX_SAMPLES)
            .collect()
    };
    let fixed = be32(stsz, 4)?;
    let count = (be32(stsz, 8)? as usize).min(MAX_SAMPLES);
    let sizes: Vec<u32> = if fixed != 0 {
        vec![fixed; count]
    } else {
        (0..count).map_while(|i| be32(stsz, 12 + i * 4)).collect()
    };
    let mut durs = Vec::new();
    for i in 0..be32(stts, 4)? as usize {
        let (Some(n), Some(d)) = (be32(stts, 8 + i * 8), be32(stts, 12 + i * 8)) else {
            break;
        };
        for _ in 0..n {
            if durs.len() >= count {
                break;
            }
            durs.push(u64::from(d));
        }
    }
    // stsc: (first_chunk 1-based, samples_per_chunk) runs.
    let runs: Vec<(u32, u32)> = (0..be32(stsc, 4)? as usize)
        .map_while(|i| Some((be32(stsc, 8 + i * 12)?, be32(stsc, 12 + i * 12)?)))
        .collect();
    let mut out = Vec::new();
    let mut s = 0usize;
    let mut t = 0u64;
    for (ci, &off) in offsets.iter().enumerate() {
        let chunk = ci as u32 + 1;
        let per = runs
            .iter()
            .rev()
            .find(|r| r.0 <= chunk)
            .map(|r| r.1)
            .unwrap_or(1);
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
    let Some(moov) = read_moov(path) else {
        return Vec::new();
    };
    let traks: Vec<Trak> = boxes(&moov)
        .into_iter()
        .filter(|(k, _)| k == b"trak")
        .filter_map(|(_, b)| trak(b))
        .collect();
    let chap_ids: Vec<u32> = traks
        .iter()
        .flat_map(|t| t.chap_ref.iter().copied())
        .collect();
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
            let len = b
                .get(0..2)
                .map(|l| usize::from(u16::from_be_bytes([l[0], l[1]])))
                .unwrap_or(0);
            let title = b
                .get(2..2 + len)
                .map(|t| String::from_utf8_lossy(t).into_owned())
                .unwrap_or_default();
            out.push(Chapter {
                start_s: start as f64 / ts,
                end_s: Some((start + dur) as f64 / ts),
                title,
            });
        }
        if !out.is_empty() {
            return out;
        }
    }
    let mut out = child(&moov, b"udta")
        .and_then(|u| child(u, b"chpl"))
        .map(chpl)
        .unwrap_or_default();
    for i in 1..out.len() {
        out[i - 1].end_s = Some(out[i].start_s);
    }
    out
}

/// Text of one subtitle sample: `tx3g`/QuickTime `text` (u16 length + UTF-8 or BOM-marked UTF-16 + style boxes) or
/// `wvtt` (`vttc` cue boxes carrying `payl`; `vtte` is an empty gap).
fn sample_text(b: &[u8], wvtt: bool) -> String {
    let s = if wvtt {
        boxes(b)
            .into_iter()
            .filter(|(k, _)| k == b"vttc")
            .filter_map(|(_, c)| child(c, b"payl"))
            .map(String::from_utf8_lossy)
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        let len = b
            .get(0..2)
            .map(|l| usize::from(u16::from_be_bytes([l[0], l[1]])))
            .unwrap_or(0);
        let t = b.get(2..2 + len).unwrap_or_default();
        match t {
            [0xFE, 0xFF, rest @ ..] => String::from_utf16_lossy(
                &rest
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| u16::from_be_bytes(c))
                    .collect::<Vec<_>>(),
            ),
            [0xFF, 0xFE, rest @ ..] => String::from_utf16_lossy(
                &rest
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| u16::from_le_bytes(c))
                    .collect::<Vec<_>>(),
            ),
            _ => String::from_utf8_lossy(t).into_owned(),
        }
    };
    plain(&s.replace("\r\n", "\n").replace('\r', "\n"))
        .trim()
        .to_string()
}

/// Subtitle cues of `tx3g`, QuickTime `text` and `wvtt` tracks as `track N HH:MM:SS.mmm` units (N = `tkhd` track id),
/// track by track. Chapter text tracks (`tref/chap` targets) are not subtitles and are left out. Cues in movie
/// fragments (`moof`) are not reached. No subtitle tracks: empty.
pub fn text(path: &Path, ctx: &Ctx) -> Result<Vec<TextUnit>, FmtError> {
    let Some(moov) = read_moov(path) else {
        return Ok(Vec::new());
    };
    let traks: Vec<Trak> = boxes(&moov)
        .into_iter()
        .filter(|(k, _)| k == b"trak")
        .filter_map(|(_, b)| trak(b))
        .collect();
    let chap_ids: Vec<u32> = traks
        .iter()
        .flat_map(|t| t.chap_ref.iter().copied())
        .collect();
    let mut f = std::fs::File::open(path)?;
    let mut out = Vec::new();
    let mut total = 0usize;
    let mut readable = false;
    let mut encrypted = None;
    for t in traks.iter().filter(|t| !chap_ids.contains(&t.id)) {
        let wvtt = match t.entry.as_ref() {
            Some(b"tx3g" | b"text") => false,
            Some(b"wvtt") => true,
            Some(b"enct") => {
                encrypted.get_or_insert(t.id);
                continue;
            }
            _ => continue,
        };
        readable = true;
        let ts = f64::from(t.timescale.max(1));
        for (off, size, start, _) in t.stbl.and_then(samples).unwrap_or_default() {
            ctx.check_deadline()?;
            let mut b = vec![0u8; size.min(MAX_CUE_BYTES) as usize];
            if f.seek(SeekFrom::Start(off)).is_err() || f.read_exact(&mut b).is_err() {
                break;
            }
            let text = sample_text(&b, wvtt);
            if text.is_empty() {
                continue;
            }
            total += text.len();
            out.push(TextUnit::at(
                format!("track {} {}", t.id, fmt_ts(start as f64 / ts, true)),
                text,
            ));
            if total >= ctx.max_text {
                return Ok(out);
            }
        }
    }
    match encrypted {
        Some(id) if !readable => Err(FmtError::Encrypted(format!(
            "MP4 subtitle track {id} is encrypted"
        ))),
        _ => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&(8 + body.len() as u32).to_be_bytes()[..], kind, body].concat()
    }

    /// A full box (version 0, no flags).
    fn full(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        bx(kind, &[&[0u8; 4][..], body].concat())
    }

    fn be(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_be_bytes()).collect()
    }

    /// A track of `samples` (duration ticks, bytes) at 1000 ticks/s stored as one chunk at `offset`.
    fn trak(
        id: u32,
        entry: &[u8; 4],
        samples: &[(u32, Vec<u8>)],
        offset: u32,
        tref: &[u8],
    ) -> Vec<u8> {
        let n = samples.len() as u32;
        let stts: Vec<u32> = [n]
            .into_iter()
            .chain(samples.iter().flat_map(|(d, _)| [1, *d]))
            .collect();
        let stsz: Vec<u32> = [0, n]
            .into_iter()
            .chain(samples.iter().map(|(_, b)| b.len() as u32))
            .collect();
        let stbl = [
            full(b"stsd", &[be(&[1]), bx(entry, &[0u8; 8])].concat()),
            full(b"stts", &be(&stts)),
            full(b"stsc", &be(&[1, 1, n, 1])),
            full(b"stsz", &be(&stsz)),
            full(b"stco", &be(&[1, offset])),
        ]
        .concat();
        let mdia = [
            full(b"mdhd", &be(&[0, 0, 1000, 0, 0])),
            bx(b"minf", &bx(b"stbl", &stbl)),
        ]
        .concat();
        bx(
            b"trak",
            &[
                full(b"tkhd", &be(&[0, 0, id, 0, 0])),
                tref.to_vec(),
                bx(b"mdia", &mdia),
            ]
            .concat(),
        )
    }

    fn tx3g(s: &str) -> Vec<u8> {
        [&(s.len() as u16).to_be_bytes()[..], s.as_bytes()].concat()
    }

    #[test]
    fn tx3g_and_wvtt_cues_skip_chapter_track() {
        let t1 = vec![(62_500, tx3g("")), (1000, tx3g("A tx3g aardvark"))];
        let t2 = vec![
            (1000, bx(b"vtte", &[])),
            (
                1000,
                bx(
                    b"vttc",
                    &[
                        bx(b"sttg", b"align:start"),
                        bx(b"payl", b"<v Bob>Zebra here"),
                    ]
                    .concat(),
                ),
            ),
        ];
        let t3 = vec![(5000, tx3g("Chapter One"))];
        let ftyp = bx(b"ftyp", b"isom\0\0\0\0isom");
        let datas: Vec<Vec<u8>> = [&t1, &t2, &t3]
            .iter()
            .map(|s| s.iter().flat_map(|(_, b)| b.clone()).collect())
            .collect();
        let mut off = ftyp.len() as u32 + 8;
        let mut offs = Vec::new();
        for d in &datas {
            offs.push(off);
            off += d.len() as u32;
        }
        let moov = bx(
            b"moov",
            &[
                trak(
                    1,
                    b"tx3g",
                    &t1,
                    offs[0],
                    &bx(b"tref", &bx(b"chap", &be(&[3]))),
                ),
                trak(2, b"wvtt", &t2, offs[1], &[]),
                trak(3, b"text", &t3, offs[2], &[]),
            ]
            .concat(),
        );
        let file = [ftyp, bx(b"mdat", &datas.concat()), moov].concat();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("subs.mp4");
        std::fs::write(&path, file).unwrap();
        let ctx = Ctx::new(dir.path().join("out"), std::time::Duration::from_secs(60)).unwrap();
        assert_eq!(
            text(&path, &ctx).unwrap(),
            vec![
                TextUnit::at("track 1 00:01:02.500", "A tx3g aardvark"),
                TextUnit::at("track 2 00:00:01.000", "Zebra here")
            ]
        );
    }
}
