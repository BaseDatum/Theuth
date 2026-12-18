//! ASF (WMA/WMV) header parser, metadata only: File Properties (duration, bitrate, packets, flags), Stream
//! Properties (WAVEFORMATEX / BITMAPINFOHEADER), Codec List, Content Description and Extended Content Description
//! (tags and `WM/Picture` cover art). The Data object is never read.

use std::io::Read;
use std::path::Path;

use formats::{Ctx, FmtError};

use crate::audio::{MAX_PICTURE_BYTES, snake, sniff_image_mime};
use crate::avi::{bitmapinfo, waveformatex};
use crate::model::{MediaInfo, Picture, Track};
use crate::sniff::{ASF_HEADER, Container};

/// Largest ASF header object read into memory.
const MAX_HEADER: u64 = 64 * 1024 * 1024;

/// Canonical text of an on-disk GUID (first three fields little-endian).
fn guid(b: &[u8]) -> String {
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        b[3],
        b[2],
        b[1],
        b[0],
        b[5],
        b[4],
        b[7],
        b[6],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

const FILE_PROPERTIES: &str = "8CABDCA1-A947-11CF-8EE4-00C00C205365";
const STREAM_PROPERTIES: &str = "B7DC0791-A9B7-11CF-8EE6-00C00C205365";
const CONTENT_DESCRIPTION: &str = "75B22633-668E-11CF-A6D9-00AA0062CE6C";
const EXT_CONTENT_DESCRIPTION: &str = "D2D0A440-E307-11D2-97F0-00A0C95EA850";
const CODEC_LIST: &str = "86D15240-311D-11D0-A3A4-00A0C90348F6";
const HEADER_EXTENSION: &str = "5FBF03B5-A92E-11CF-8EE3-00C00C205365";
const AUDIO_MEDIA: &str = "F8699E40-5B4D-11CF-A8FD-00805F5C442B";
const VIDEO_MEDIA: &str = "BC19EFC0-5B4D-11CF-A8FD-00805F5C442B";
const COMMAND_MEDIA: &str = "59DACFC0-59E6-11D0-A3AC-00A0C90348F6";
const JFIF_MEDIA: &str = "B61BE100-5B4E-11CF-A8FD-00805F5C442B";
const BINARY_MEDIA: &str = "3AFB65E2-47EF-40F2-AC2C-70A90D71D343";

fn u16le(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}
fn u32le(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn u64le(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8)
        .map(|s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

/// UTF-16LE bytes → String (stops at NUL).
fn utf16(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Probe an ASF file.
pub fn probe(path: &Path, ctx: &Ctx) -> Result<MediaInfo, FmtError> {
    let mut info = MediaInfo::new(Container::Asf);
    let mut f = std::fs::File::open(path)?;
    let file_len = f.metadata()?.len();
    let mut head = [0u8; 30];
    f.read_exact(&mut head)?;
    if head[0..16] != ASF_HEADER {
        return Err(FmtError::Parse("not an ASF file".into()));
    }
    let size = u64le(&head, 16).unwrap_or(0);
    if size < 30 || size > MAX_HEADER.min(file_len) {
        return Err(FmtError::Parse(format!(
            "ASF header object size {size} out of range"
        )));
    }
    let mut body = vec![0u8; (size - 30) as usize];
    f.read_exact(&mut body)?;
    let mut codecs: Vec<(u16, String, String)> = Vec::new();
    walk(&body, &mut info, &mut codecs, ctx, 0)?;
    // Codec List entries are in stream order per type; name tracks that lack one.
    for kind_code in [1u16, 2u16] {
        let kind = if kind_code == 1 { "video" } else { "audio" };
        let names: Vec<&(u16, String, String)> =
            codecs.iter().filter(|c| c.0 == kind_code).collect();
        for (t, c) in info.tracks.iter_mut().filter(|t| t.kind == kind).zip(names) {
            t.codec_name = Some(if c.2.is_empty() {
                c.1.clone()
            } else {
                format!("{} ({})", c.1, c.2)
            });
        }
    }
    if info.tracks.is_empty() {
        return Err(FmtError::Parse(
            "ASF header has no stream properties".into(),
        ));
    }
    Ok(info)
}

fn walk(
    b: &[u8],
    info: &mut MediaInfo,
    codecs: &mut Vec<(u16, String, String)>,
    ctx: &Ctx,
    depth: u32,
) -> Result<(), FmtError> {
    // `b` is the header object's children (its 30-byte preamble already read), or a whole Header Extension object
    // whose children follow its 24-byte object header, 16-byte reserved GUID, u16 and u32 data size.
    let mut pos = if depth == 0 { 0 } else { 46 };
    while pos + 24 <= b.len() {
        ctx.check_deadline()?;
        let id = guid(&b[pos..pos + 16]);
        let size = u64le(b, pos + 16).unwrap_or(0) as usize;
        if size < 24 || pos + size > b.len() {
            info.notes.push(format!("truncated ASF object {id}"));
            break;
        }
        let o = &b[pos + 24..pos + size];
        match id.as_str() {
            FILE_PROPERTIES => file_properties(o, info),
            STREAM_PROPERTIES => {
                if let Some(t) = stream_properties(o) {
                    info.tracks.push(t);
                }
            }
            CONTENT_DESCRIPTION => content_description(o, info),
            EXT_CONTENT_DESCRIPTION => ext_content_description(o, info),
            CODEC_LIST => codec_list(o, codecs),
            HEADER_EXTENSION if depth == 0 => {
                walk(&b[pos..pos + size], info, codecs, ctx, depth + 1)?
            }
            _ => {}
        }
        pos += size;
    }
    Ok(())
}

fn file_properties(o: &[u8], info: &mut MediaInfo) {
    // file id 16, file size 8, creation 8, packets 8, play duration 8, send duration 8, preroll 8, flags 4,
    // min packet 4, max packet 4, max bitrate 4.
    let play = u64le(o, 40).unwrap_or(0);
    let preroll_ms = u64le(o, 56).unwrap_or(0);
    let flags = u32le(o, 64).unwrap_or(0);
    let broadcast = flags & 1 != 0;
    if !broadcast && play > 0 {
        info.duration_s = Some((play as f64 / 1e7 - preroll_ms as f64 / 1e3).max(0.0));
    }
    info.bitrate_kbps = u32le(o, 76)
        .filter(|&b| b > 0)
        .map(|b| f64::from(b) / 1000.0);
    info.extra
        .insert("data_packets".into(), u64le(o, 32).unwrap_or(0).into());
    info.extra.insert("broadcast".into(), broadcast.into());
    info.extra
        .insert("seekable".into(), (flags & 2 != 0).into());
    info.extra.insert("preroll_ms".into(), preroll_ms.into());
}

fn stream_properties(o: &[u8]) -> Option<Track> {
    let kind = guid(o.get(0..16)?);
    let ts_len = u32le(o, 40)? as usize;
    let flags = u16le(o, 48)?;
    let ts = o.get(54..54 + ts_len)?;
    let mut t = Track {
        id: Some(u64::from(flags & 0x7F)),
        ..Track::default()
    };
    match kind.as_str() {
        AUDIO_MEDIA => waveformatex(ts, &mut t),
        VIDEO_MEDIA => {
            // encoded width 4, height 4, reserved 1, format data size 2, then BITMAPINFOHEADER.
            bitmapinfo(ts.get(11..)?, &mut t);
        }
        COMMAND_MEDIA => {
            t.kind = "command".into();
            t.codec = "script commands".into();
        }
        JFIF_MEDIA => {
            t.kind = "image".into();
            t.codec = "JPEG".into();
        }
        BINARY_MEDIA => {
            t.kind = "data".into();
            t.codec = "binary".into();
        }
        other => {
            t.kind = "data".into();
            t.codec = other.into();
        }
    }
    if flags & 0x8000 != 0 {
        t.name = Some("encrypted".into());
    }
    Some(t)
}

fn content_description(o: &[u8], info: &mut MediaInfo) {
    let lens: Vec<usize> = (0..5)
        .filter_map(|i| u16le(o, i * 2).map(usize::from))
        .collect();
    if lens.len() < 5 {
        return;
    }
    let mut pos = 10;
    for (key, len) in ["title", "author", "copyright", "description", "rating"]
        .iter()
        .zip(lens)
    {
        if let Some(s) = o.get(pos..pos + len) {
            info.tag(*key, utf16(s));
        }
        pos += len;
    }
}

fn ext_content_description(o: &[u8], info: &mut MediaInfo) {
    let n = u16le(o, 0).unwrap_or(0);
    let mut pos = 2;
    for _ in 0..n {
        let Some(nl) = u16le(o, pos).map(usize::from) else {
            return;
        };
        let Some(name) = o.get(pos + 2..pos + 2 + nl).map(utf16) else {
            return;
        };
        pos += 2 + nl;
        let (Some(vt), Some(vl)) = (u16le(o, pos), u16le(o, pos + 2).map(usize::from)) else {
            return;
        };
        let Some(v) = o.get(pos + 4..pos + 4 + vl) else {
            return;
        };
        pos += 4 + vl;
        if name == "WM/Picture" && vt == 1 {
            if let Some(p) = wm_picture(v) {
                info.pictures.push(p);
            }
            continue;
        }
        let value = match vt {
            0 => utf16(v),
            1 => format!("<{} bytes binary>", v.len()),
            2 => (u32le(v, 0).unwrap_or(0) != 0).to_string(),
            3 => u32le(v, 0).unwrap_or(0).to_string(),
            4 => u64le(v, 0).unwrap_or(0).to_string(),
            5 => u16le(v, 0).unwrap_or(0).to_string(),
            _ => continue,
        };
        let key = name
            .strip_prefix("WM/")
            .map(snake)
            .unwrap_or_else(|| name.to_ascii_lowercase());
        info.tag(key, value);
    }
}

/// `WM/Picture`: type u8, data length u32, MIME UTF-16 NUL, description UTF-16 NUL, data.
fn wm_picture(v: &[u8]) -> Option<Picture> {
    let ptype = *v.first()?;
    let len = u32le(v, 1)? as usize;
    let mut pos = 5;
    let read_wstr = |pos: &mut usize| -> Option<String> {
        let start = *pos;
        while v.get(*pos..*pos + 2)? != [0, 0] {
            *pos += 2;
        }
        let s = utf16(&v[start..*pos]);
        *pos += 2;
        Some(s)
    };
    let mime = read_wstr(&mut pos)?;
    let desc = read_wstr(&mut pos)?;
    let data = v.get(pos..pos + len)?;
    Some(Picture {
        role: if ptype == 3 {
            "front_cover".into()
        } else {
            format!("type_{ptype}")
        },
        mime: if mime.is_empty() {
            sniff_image_mime(data).into()
        } else {
            mime
        },
        description: Some(desc).filter(|d| !d.is_empty()),
        name: None,
        bytes: len as u64,
        data: (len <= MAX_PICTURE_BYTES).then(|| data.to_vec()),
        at: None,
    })
}

fn codec_list(o: &[u8], out: &mut Vec<(u16, String, String)>) {
    let n = u32le(o, 16).unwrap_or(0).min(256);
    let mut pos = 20;
    for _ in 0..n {
        let Some(kind) = u16le(o, pos) else { return };
        let Some(nl) = u16le(o, pos + 2).map(|l| usize::from(l) * 2) else {
            return;
        };
        let Some(name) = o.get(pos + 4..pos + 4 + nl).map(utf16) else {
            return;
        };
        pos += 4 + nl;
        let Some(dl) = u16le(o, pos).map(|l| usize::from(l) * 2) else {
            return;
        };
        let Some(desc) = o.get(pos + 2..pos + 2 + dl).map(utf16) else {
            return;
        };
        pos += 2 + dl;
        let Some(il) = u16le(o, pos).map(usize::from) else {
            return;
        };
        pos += 2 + il;
        out.push((kind, name.trim().to_string(), desc.trim().to_string()));
    }
}
