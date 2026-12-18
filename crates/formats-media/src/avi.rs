//! AVI header parser (metadata only): `hdrl` → `avih` + per-stream `strh`/`strf`/`strn`, `odml/dmlh` for OpenDML
//! frame totals, `INFO` tags. `movi` and `idx1` are skipped by seeking; no frame is decoded.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use formats::{Ctx, FmtError};

use crate::model::{MediaInfo, Track};
use crate::sniff::Container;

fn u16le(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}
fn u32le(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn fourcc(b: &[u8], o: usize) -> String {
    b.get(o..o + 4)
        .map(|s| {
            s.iter()
                .map(|&c| {
                    if c.is_ascii_graphic() || c == b' ' {
                        c as char
                    } else {
                        '.'
                    }
                })
                .collect::<String>()
        })
        .unwrap_or_default()
        .trim_end()
        .to_string()
}

/// Readable names for common VfW FourCCs.
pub fn video_fourcc_name(cc: &str) -> Option<&'static str> {
    Some(match cc.to_ascii_uppercase().as_str() {
        "H264" | "X264" | "AVC1" => "H.264 / AVC",
        "HEVC" | "H265" | "HVC1" => "H.265 / HEVC",
        "XVID" => "Xvid (MPEG-4 Part 2)",
        "DIVX" | "DX50" | "FMP4" | "MP4V" => "MPEG-4 Part 2",
        "MJPG" => "Motion JPEG",
        "MP42" | "MP43" | "DIV3" => "Microsoft MPEG-4 v2/v3",
        "WMV1" => "Windows Media Video 7",
        "WMV2" => "Windows Media Video 8",
        "WMV3" => "Windows Media Video 9",
        "WVC1" | "WMVA" => "VC-1",
        "MPG2" | "MPEG" => "MPEG-2 Video",
        "DVSD" | "DV25" => "DV",
        "CVID" => "Cinepak",
        "IV50" | "IV41" | "IV32" => "Intel Indeo",
        "VP80" => "VP8",
        "VP90" => "VP9",
        "AV01" => "AV1",
        "UYVY" | "YUY2" | "I420" | "YV12" => "uncompressed YUV",
        "" => "uncompressed RGB",
        _ => return None,
    })
}

/// Readable names for WAVE format tags (shared with ASF).
pub fn wave_format_name(tag: u16) -> &'static str {
    match tag {
        0x0001 => "PCM",
        0x0002 => "Microsoft ADPCM",
        0x0003 => "PCM float",
        0x0006 => "A-law",
        0x0007 => "µ-law",
        0x0011 => "IMA ADPCM",
        0x0055 => "MP3",
        0x0050 => "MPEG Layer I/II",
        0x00FF | 0x1600 | 0x1601 | 0x1602 | 0x706D => "AAC",
        0x0160 => "Windows Media Audio v1",
        0x0161 => "Windows Media Audio v2",
        0x0162 => "Windows Media Audio Professional",
        0x0163 => "Windows Media Audio Lossless",
        0x000A => "Windows Media Audio Voice",
        0x2000 => "AC-3",
        0x2001 => "DTS",
        0x674F..=0x6751 => "Vorbis",
        0xF1AC => "FLAC",
        0x704F => "Opus",
        0xFFFE => "WAVE_FORMAT_EXTENSIBLE",
        _ => "unknown",
    }
}

/// Parse a `WAVEFORMATEX` into an audio track.
pub fn waveformatex(b: &[u8], tr: &mut Track) {
    let tag = u16le(b, 0).unwrap_or(0);
    tr.kind = "audio".into();
    tr.codec = format!("0x{tag:04X}");
    tr.codec_name = Some(wave_format_name(tag).into());
    tr.channels = u16le(b, 2).map(u32::from);
    tr.sample_rate = u32le(b, 4);
    tr.bitrate_kbps = u32le(b, 8)
        .filter(|&x| x > 0)
        .map(|x| f64::from(x) * 8.0 / 1000.0);
    tr.bits_per_sample = u16le(b, 14).filter(|&x| x > 0).map(u32::from);
}

/// Parse a `BITMAPINFOHEADER` into a video track.
pub fn bitmapinfo(b: &[u8], tr: &mut Track) {
    tr.kind = "video".into();
    tr.width = u32le(b, 4);
    tr.height = u32le(b, 8).map(|h| (h as i32).unsigned_abs());
    let cc = if u32le(b, 16) == Some(0) {
        String::new()
    } else {
        fourcc(b, 16)
    };
    tr.codec_name = video_fourcc_name(&cc).map(str::to_string);
    tr.codec = if cc.is_empty() { "RGB".into() } else { cc };
}

const MAX_HEADER_CHUNK: u32 = 4 * 1024 * 1024;

/// Probe an AVI file.
pub fn probe(path: &Path, ctx: &Ctx) -> Result<MediaInfo, FmtError> {
    let mut info = MediaInfo::new(Container::Avi);
    let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
    let len = f.get_ref().metadata()?.len();
    let mut hdr = [0u8; 12];
    f.read_exact(&mut hdr)?;
    if &hdr[0..4] != b"RIFF" || &hdr[8..12] != b"AVI " {
        return Err(FmtError::Parse("not an AVI RIFF file".into()));
    }
    let riff_end = (u64::from(u32le(&hdr, 4).unwrap_or(0)) + 8).min(len);
    let mut usec_per_frame = 0u32;
    let mut total_frames = 0u32;
    let mut cur: Option<Track> = None;
    let mut stream_scale_rate: Vec<(u32, u32, u32)> = Vec::new();
    let mut movi_bytes = 0u64;
    // A stack of LIST end offsets lets us descend into hdrl/strl/INFO/odml and skip everything else.
    let mut ends: Vec<(u64, [u8; 4])> = vec![(riff_end, *b"AVI ")];
    let mut steps = 0u32;
    loop {
        steps += 1;
        if steps > 100_000 {
            info.notes
                .push("chunk walk stopped after 100000 chunks".into());
            break;
        }
        if steps.is_multiple_of(256) {
            ctx.check_deadline()?;
        }
        let pos = f.stream_position()?;
        while ends.last().is_some_and(|&(e, _)| pos + 8 > e) {
            if ends.pop().is_some_and(|(_, k)| &k == b"strl")
                && let Some(t) = cur.take()
            {
                info.tracks.push(t);
            }
        }
        if ends.is_empty() {
            break;
        }
        let mut ch = [0u8; 8];
        if f.read_exact(&mut ch).is_err() {
            break;
        }
        let id = &ch[0..4];
        let size = u32le(&ch, 4).unwrap_or(0);
        let body = pos + 8;
        let next = body + u64::from(size) + u64::from(size & 1);
        if id == b"LIST" {
            let mut kind = [0u8; 4];
            f.read_exact(&mut kind)?;
            match &kind {
                b"hdrl" | b"INFO" | b"odml" => ends.push((next, kind)),
                b"strl" => {
                    if let Some(t) = cur.take() {
                        info.tracks.push(t);
                    }
                    cur = Some(Track::default());
                    ends.push((next, kind));
                }
                b"movi" => {
                    movi_bytes += u64::from(size);
                    f.seek(SeekFrom::Start(next))?;
                }
                _ => {
                    f.seek(SeekFrom::Start(next))?;
                }
            }
            continue;
        }
        if size > MAX_HEADER_CHUNK
            || id == b"idx1"
            || id == b"JUNK"
            || id == b"indx"
            || id.starts_with(b"ix")
        {
            f.seek(SeekFrom::Start(next))?;
            continue;
        }
        let mut b = vec![0u8; size as usize];
        f.read_exact(&mut b)?;
        match id {
            b"avih" => {
                usec_per_frame = u32le(&b, 0).unwrap_or(0);
                total_frames = u32le(&b, 16).unwrap_or(0);
                info.extra
                    .insert("max_bytes_per_sec".into(), u32le(&b, 4).unwrap_or(0).into());
                info.extra
                    .insert("streams".into(), u32le(&b, 24).unwrap_or(0).into());
                info.extra
                    .insert("width".into(), u32le(&b, 32).unwrap_or(0).into());
                info.extra
                    .insert("height".into(), u32le(&b, 36).unwrap_or(0).into());
                let flags = u32le(&b, 12).unwrap_or(0);
                info.extra
                    .insert("has_index".into(), (flags & 0x10 != 0).into());
                info.extra
                    .insert("interleaved".into(), (flags & 0x100 != 0).into());
            }
            b"dmlh" => {
                if let Some(n) = u32le(&b, 0).filter(|&n| n > total_frames) {
                    total_frames = n;
                    info.extra.insert("opendml".into(), true.into());
                }
            }
            b"strh" => {
                if let Some(t) = cur.as_mut() {
                    t.kind = match &b.get(0..4) {
                        Some(b"vids") => "video",
                        Some(b"auds") => "audio",
                        Some(b"txts") => "subtitle",
                        Some(b"mids") => "midi",
                        _ => "data",
                    }
                    .into();
                    if t.kind == "video" {
                        t.codec = fourcc(&b, 4);
                    }
                    let scale = u32le(&b, 20).unwrap_or(0);
                    let rate = u32le(&b, 24).unwrap_or(0);
                    let length = u32le(&b, 32).unwrap_or(0);
                    t.language = u16le(&b, 14)
                        .filter(|&l| l != 0)
                        .map(|l| format!("0x{l:04X}"));
                    if scale > 0 && rate > 0 {
                        t.duration_s = Some(f64::from(length) * f64::from(scale) / f64::from(rate));
                        if t.kind == "video" {
                            t.fps = Some(f64::from(rate) / f64::from(scale));
                            t.frames = Some(u64::from(length));
                        }
                    }
                    t.id = Some(stream_scale_rate.len() as u64);
                    stream_scale_rate.push((scale, rate, length));
                }
            }
            b"strf" => {
                if let Some(t) = cur.as_mut() {
                    match t.kind.as_str() {
                        "video" => {
                            let handler = std::mem::take(&mut t.codec);
                            bitmapinfo(&b, t);
                            if t.codec == "RGB" && !handler.is_empty() {
                                t.codec = handler;
                            }
                        }
                        "audio" => waveformatex(&b, t),
                        _ => {}
                    }
                }
            }
            b"strn" => {
                if let Some(t) = cur.as_mut() {
                    t.name = Some(
                        String::from_utf8_lossy(&b)
                            .trim_end_matches('\0')
                            .to_string(),
                    );
                }
            }
            _ if ends.last().is_some_and(|(_, k)| k == b"INFO") => {
                let v = String::from_utf8_lossy(&b)
                    .trim_end_matches('\0')
                    .to_string();
                info.tag(info_key(id), v);
            }
            _ => {}
        }
        f.seek(SeekFrom::Start(next))?;
    }
    if let Some(t) = cur.take() {
        info.tracks.push(t);
    }
    if usec_per_frame > 0 && total_frames > 0 {
        info.duration_s = Some(f64::from(total_frames) * f64::from(usec_per_frame) / 1e6);
    }
    if info.duration_s.is_none() {
        info.duration_s = info
            .tracks
            .iter()
            .filter_map(|t| t.duration_s)
            .reduce(f64::max);
    }
    if let Some(d) = info.duration_s.filter(|&d| d > 0.0) {
        info.bitrate_kbps = Some(len as f64 * 8.0 / d / 1000.0);
    }
    info.extra.insert("movi_bytes".into(), movi_bytes.into());
    if info.tracks.is_empty() {
        return Err(FmtError::Parse("AVI without stream headers".into()));
    }
    Ok(info)
}

fn info_key(id: &[u8]) -> String {
    match id {
        b"INAM" => "title".into(),
        b"IART" => "artist".into(),
        b"ICMT" => "comment".into(),
        b"ICOP" => "copyright".into(),
        b"ICRD" => "date".into(),
        b"IGNR" => "genre".into(),
        b"ISFT" => "encoder".into(),
        b"IPRD" => "album".into(),
        b"ITRK" | b"IPRT" => "track".into(),
        b"ISBJ" => "subject".into(),
        b"IENG" => "engineer".into(),
        b"ILNG" => "language".into(),
        _ => String::from_utf8_lossy(id).into_owned(),
    }
}
